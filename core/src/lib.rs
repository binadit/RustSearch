//! A local, typed search index. Store one independently selectable variant per document.
//! All changes in a bulk call become visible in a single reader generation.
use std::{collections::BTreeMap, path::Path, sync::Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use tantivy::{
    IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term,
    collector::TopDocs,
    indexer::UserOperation,
    query::TermQuery,
    schema::{FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TEXT, Value as _},
};
use time::{
    Date, OffsetDateTime, format_description::well_known::Rfc3339, macros::format_description,
};

pub mod analyze;
mod autocomplete;
mod bm25;
pub use bm25::Bm25;
mod boost;
mod branch;
mod cancel;
mod collapse;
mod composite;
pub use composite::Composite;
mod cursor;
mod deletes;
mod dictionary;
mod fuzzy;
mod geo;
mod relations;
pub use geo::GeoDistance;
pub mod pit;
mod proximity;
mod regexp;
pub use fuzzy::Fuzzy;
mod mapping;
mod metrics;
mod minimum;
pub use minimum::minimum_should_match;
mod nested;
mod nested_aggregation;
pub use metrics::{BucketOrder, GroupAggregation, GroupBy, NumberRange, OrderBy};
pub use metrics::{DateInterval, DayZone, FilterAggregation, Metric, MetricKind};
pub use nested_aggregation::{NestedAggregation, NestedTerms};
mod search;
mod segments;
pub use segments::SegmentStats;
pub mod suggest;
mod term_vectors;
pub use term_vectors::{FieldStatistics, Place, TermEntry, TermVector, TermVectorOptions};
mod vectors;
pub mod verify;
pub use mapping::{validate_mapping, validate_name as validate_field_name, visit_values};
pub use vectors::Knn;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("search cancelled")]
    Cancelled,
    #[error("{0}")]
    Invalid(String),
    #[error("index error: {0}")]
    Index(#[from] tantivy::TantivyError),
    #[error("storage error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid stored document")]
    Corrupt,
    #[error("writer unavailable, reopen the index")]
    WriterUnavailable,
    #[error("commit outcome uncertain, reopen the index and verify revisions before retrying")]
    PublicationUncertain,
    #[error("delete history full, retry after entries expire")]
    DeleteCapacity,
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    Text,
    #[serde(rename = "rs_fold_v1")]
    FoldedText,
    #[serde(rename = "rs_nl_stem_v1")]
    DutchText,
    #[serde(rename = "rs_en_stem_v1")]
    EnglishText,
    Keyword,
    Long,
    Double,
    Boolean,
    Date,
    Nested,
    Vector(u16),
}

impl FieldType {
    pub fn is_text(self) -> bool {
        matches!(
            self,
            Self::Text | Self::FoldedText | Self::DutchText | Self::EnglishText
        )
    }
}

/// A bounded Boolean composition. Filters never contribute score. A
/// [`Clause::Bool`] nests another one, see [`Boolean::bounded`].
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Boolean {
    pub must: Vec<Clause>,
    pub filter: Vec<Clause>,
    pub must_not: Vec<Clause>,
    pub should: Vec<Clause>,
    pub minimum_should_match: Option<usize>,
}

impl Boolean {
    /// Levels of Boolean composition, the outermost one included.
    pub const MAX_DEPTH: usize = 5;
    /// Clauses in the whole tree, each nested Boolean included.
    pub const MAX_CLAUSES: usize = 32;

    fn groups(&self) -> impl Iterator<Item = &Clause> + Clone {
        self.must
            .iter()
            .chain(&self.filter)
            .chain(&self.should)
            .chain(&self.must_not)
    }

    /// Check the limits that hold for the whole tree. Per-query features
    /// such as patterns, fuzziness, joins and positive slop stay on the
    /// outermost level, where their own limits are counted.
    pub fn bounded(&self) -> Result<()> {
        self.counted(1).map(|_| ())
    }

    /// The number of clauses, when all of them may occur in an inner bool.
    /// That leaves out the ones that scan the whole index, whatever the
    /// outer query selects.
    pub(crate) fn inner_clauses(&self) -> Result<usize> {
        self.counted(2)
    }

    fn counted(&self, depth: usize) -> Result<usize> {
        fn walk(b: &Boolean, depth: usize, clauses: &mut usize, fields: &mut usize) -> Result<()> {
            if depth > Boolean::MAX_DEPTH {
                return Err(Error::Invalid("at most 5 levels of bool".into()));
            }
            for clause in b.groups() {
                *clauses += 1;
                let clause = match clause {
                    Clause::Boosted(inner, _) => match &**inner {
                        // Refuse here what the engine checks per group.
                        Clause::Match(names, _) if names.is_empty() => {
                            return Err(Error::Invalid("expected match fields".into()));
                        }
                        Clause::Match(..)
                        | Clause::MatchMinimum(..)
                        | Clause::MatchOperator { .. }
                        | Clause::All
                        | Clause::Exists(_)
                        | Clause::Condition(..)
                        | Clause::Phrase(..) => &**inner,
                        _ => {
                            return Err(Error::Invalid(
                                "boost requires match, multi_match, match_phrase, term, terms, range, ids, exists or match_all"
                                    .into(),
                            ));
                        }
                    },
                    clause => clause,
                };
                match clause {
                    Clause::Bool(inner) | Clause::ConstantScore { filter: inner, .. } => {
                        walk(inner, depth + 1, clauses, fields)?;
                    }
                    Clause::DisMax { queries, .. } => {
                        for query in queries {
                            walk(query, depth + 1, clauses, fields)?;
                        }
                    }
                    Clause::Match(names, _) => *fields += names.len(),
                    Clause::MatchMinimum(..) | Clause::MatchOperator { .. } => *fields += 1,
                    Clause::All
                    | Clause::None
                    | Clause::Exists(_)
                    | Clause::Condition(..)
                    | Clause::Phrase(..) => {}
                    _ if depth == 1 => {}
                    _ => {
                        return Err(Error::Invalid(
                            "a bool inside a bool accepts match, match_phrase, term, terms, range, ids, exists, match_all, match_none, constant_score, dis_max and bool"
                                .into(),
                        ));
                    }
                }
            }
            Ok(())
        }
        let (mut clauses, mut fields) = (0, 0);
        walk(self, depth, &mut clauses, &mut fields)?;
        // The outermost level counts its own match fields as before.
        if clauses > Self::MAX_CLAUSES || fields > 256 {
            return Err(Error::Invalid(
                "maximum 32 clauses and 256 match fields in all levels of bool".into(),
            ));
        }
        Ok(clauses)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Clause {
    /// Another Boolean inside this one. Only plain clauses may occur below
    /// the outermost level.
    Bool(Box<Boolean>),
    /// Every match of the filter gets the same score, 0 to 100. The filter
    /// counts as a level of its own, like a nested Boolean.
    ConstantScore {
        filter: Box<Boolean>,
        weight: f64,
    },
    /// Matches when one of 1 to 32 queries does. The score is that of the
    /// best one plus `tie_breaker`, 0 to 1, times each of the others.
    DisMax {
        queries: Vec<Boolean>,
        tie_breaker: f64,
    },
    /// The same matches with their score multiplied, by 0 to 100. Holds one
    /// clause that a nested Boolean accepts, other than these four forms.
    Boosted(Box<Clause>, f64),
    /// Matches no document.
    None,
    /// Documents that hold a value for a keyword, long, double, boolean
    /// or date field.
    Exists(String),
    GeoDistance(GeoDistance),
    Related {
        child_query: bool,
        field: String,
        value: String,
    },
    All,
    Nested {
        path: String,
        filter: Vec<Clause>,
    },
    Match(Vec<String>, String),
    MatchBoolPrefix {
        field: String,
        query: String,
        all: bool,
    },
    MatchMinimum(String, String, Value),
    /// Single-field match with explicit token semantics. Existing Match stays conjunctive.
    MatchOperator {
        field: String,
        query: String,
        all: bool,
        minimum: Option<Value>,
    },
    /// Optional per-query BM25 parameters for a single text field.
    MatchBm25 {
        field: String,
        query: String,
        all: bool,
        minimum: Option<Value>,
        params: Bm25,
    },
    Condition(String, Value),
    WeightedTerm {
        field: String,
        value: Value,
        weight: f64,
    },
    Phrase(String, String),
    Proximity(String, String, u8),
    Fuzzy(String, Fuzzy),
    Prefix(String, String),
    Wildcard(String, String),
    Regexp(String, String),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Search {
    pub boolean: Option<Boolean>,
    /// Limits the hits and their total, but not the aggregations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_filter: Option<Boolean>,
    pub q: String,
    pub fields: Vec<String>,
    pub filters: BTreeMap<String, Value>,
    pub facets: Vec<String>,
    pub metrics: BTreeMap<String, Metric>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub filter_aggregations: BTreeMap<String, FilterAggregation>,
    /// Buckets by keyword or numeric range, with metrics in each.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, GroupAggregation>,
    /// Count all children of matching parents within one explicit nested path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nested_aggregation: Option<NestedAggregation>,
    /// Optional standalone page of exact keyword buckets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub composite: Option<Composite>,
    /// Count a single group identifier per hit. Reject hits missing this identifier.
    pub distinct_by: Option<String>,
    /// Count each distinct keyword in the bucket, skipping absent values.
    pub cardinality: Option<String>,
    /// Also return the distinct keywords themselves, so that a caller can
    /// combine the counts of several indexes exactly.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub distinct_values: bool,
    /// Page keyword groups using a long sort and ascending ID tie-breaker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapse: Option<String>,
    /// Named group members in the outer sort order. No inner source reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inner_hits: Option<(String, usize)>,
    pub sort: Option<Sort>,
    /// Enable explicit long + ascending ID paging, starting at an optional exclusive key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
    pub from: usize,
    pub size: usize,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            boolean: None,
            post_filter: None,
            q: String::new(),
            fields: Vec::new(),
            filters: BTreeMap::new(),
            facets: Vec::new(),
            metrics: BTreeMap::new(),
            filter_aggregations: BTreeMap::new(),
            groups: BTreeMap::new(),
            nested_aggregation: None,
            composite: None,
            distinct_by: None,
            cardinality: None,
            distinct_values: false,
            sort: None,
            collapse: None,
            inner_hits: None,
            cursor: None,
            from: 0,
            size: 10,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sort {
    pub field: String,
    #[serde(default)]
    pub desc: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub after: Option<(i64, String)>,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub id: String,
    pub source: Value,
    pub score: f32,
    /// The version and, except on old documents, the revision of this hit.
    #[serde(skip)]
    pub stored: (u64, Option<Revision>),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<(i64, String)>,
    /// The value a keyword, double or date sort ordered this hit by. Null
    /// when the document has none. Dates are milliseconds since 1970.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapse_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub members: Option<GroupMembers>,
}

#[derive(Debug, Serialize)]
pub struct GroupMembers {
    pub total: usize,
    pub keys: Vec<(i64, String)>,
}

/// Tantivy's score tree for one live document, independent of pagination.
#[derive(Debug, Serialize)]
pub struct Explanation {
    pub matched: bool,
    pub explanation: tantivy::query::Explanation,
}

pub type FacetCounts = BTreeMap<String, BTreeMap<String, u64>>;
/// Distinct keywords by field and bucket.
pub type DistinctValues = BTreeMap<String, BTreeMap<String, std::collections::BTreeSet<String>>>;

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub total: usize,
    pub hits: Vec<Hit>,
    pub facets: FacetCounts,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub metrics: BTreeMap<String, Value>,
    /// Original variant counts when grouped facets were requested.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub variant_facets: FacetCounts,
    /// The keywords behind each distinct count, only when requested.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub distinct_values: DistinctValues,
}

/// Single-node optimistic concurrency token. Copy both fields without arithmetic.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Revision {
    pub seq_no: u64,
    pub primary_term: u64,
}

impl Revision {
    fn fresh() -> Result<Self> {
        // Keep the term representable exactly by JavaScript clients.
        let primary_term = (getrandom::u64().map_err(|_| Error::WriterUnavailable)? >> 12) + 1;
        Ok(Self {
            seq_no: 0,
            primary_term,
        })
    }

    fn version(doc: &TantivyDocument, source: Field) -> Result<u64> {
        let Some(raw) = doc.get_all(source).nth(1) else {
            return Ok(1);
        };
        let bytes = raw.as_bytes().ok_or(Error::Corrupt)?;
        match bytes.len() {
            16 => Ok(1),
            24 => Ok(u64::from_le_bytes(
                bytes[16..].try_into().map_err(|_| Error::Corrupt)?,
            )),
            _ => Err(Error::Corrupt),
        }
    }

    fn from_doc(doc: &TantivyDocument, source: Field) -> Result<Option<Self>> {
        // The first stored value remains unmodified JSON for legacy readers.
        let Some(raw) = doc.get_all(source).nth(1) else {
            return Ok(None);
        };
        let bytes = raw.as_bytes().ok_or(Error::Corrupt)?;
        let data: [u8; 16] = bytes
            .get(..16)
            .ok_or(Error::Corrupt)?
            .try_into()
            .map_err(|_| Error::Corrupt)?;
        Ok(Some(Self {
            seq_no: u64::from_le_bytes(data[..8].try_into().map_err(|_| Error::Corrupt)?),
            primary_term: u64::from_le_bytes(data[8..].try_into().map_err(|_| Error::Corrupt)?),
        }))
    }

    fn store(self, doc: &mut TantivyDocument, source: Field, version: u64) {
        let mut bytes = [0u8; 24];
        bytes[..8].copy_from_slice(&self.seq_no.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.primary_term.to_le_bytes());
        bytes[16..].copy_from_slice(&version.to_le_bytes());
        doc.add_bytes(source, &bytes);
    }
}

/// See `Index::freeze`.
pub struct Frozen {
    searcher: tantivy::Searcher,
    id: Field,
    source: Field,
    pub types: BTreeMap<String, FieldType>,
    /// Next unallocated sequence number and the term of every document.
    pub clock: Revision,
    /// Opaque deletion history for `Exact::finish`.
    pub history: Value,
}

impl Frozen {
    /// Visit each live document: ID, source JSON, version and sequence number.
    pub fn visit(&self, mut f: impl FnMut(&str, &[u8], u64, u64) -> Result<()>) -> Result<()> {
        for (segment, reader) in self.searcher.segment_readers().iter().enumerate() {
            for doc in reader.doc_ids_alive() {
                let address = tantivy::DocAddress::new(segment as u32, doc);
                let doc: TantivyDocument = self.searcher.doc(address)?;
                let id = doc
                    .get_first(self.id)
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Corrupt)?;
                let bytes = doc
                    .get_first(self.source)
                    .and_then(|v| v.as_bytes())
                    .ok_or(Error::Corrupt)?;
                // An exact copy needs the revision of every document.
                let revision = Revision::from_doc(&doc, self.source)?
                    .filter(|revision| {
                        revision.primary_term == self.clock.primary_term
                            && revision.seq_no < self.clock.seq_no
                    })
                    .ok_or(Error::Corrupt)?;
                f(
                    id,
                    bytes,
                    Revision::version(&doc, self.source)?,
                    revision.seq_no,
                )?;
            }
        }
        Ok(())
    }
}

/// See `Index::exact`.
pub struct Exact {
    index: Index,
    count: u64,
}

impl Exact {
    pub fn schema(&self) -> &BTreeMap<String, FieldType> {
        self.index.schema()
    }

    /// Add one live document under the revision it had in the frozen view.
    /// The caller supplies each ID at most once.
    pub fn add(&mut self, id: &str, source: Value, version: u64, seq_no: u64) -> Result<()> {
        validate_id(id)?;
        if version == 0
            || version > i64::MAX as u64
            || seq_no >= self.index.next.load(Ordering::Relaxed)
        {
            return Err(Error::Corrupt);
        }
        let mut doc = self.index.document(id, source)?;
        let revision = Revision {
            seq_no,
            primary_term: self.index.term,
        };
        revision.store(&mut doc, self.index.source, version);
        let guard = self
            .index
            .writer
            .lock()
            .map_err(|_| Error::WriterUnavailable)?;
        let writer = guard.as_ref().ok_or(Error::WriterUnavailable)?;
        writer.inner.add_document(doc)?;
        self.count += 1;
        Ok(())
    }

    /// Commit the documents, the deletion history and the clock.
    pub fn finish(self, history: Value) -> Result<Index> {
        let Self { index, count } = self;
        {
            let mut guard = index.writer.lock().map_err(|_| Error::WriterUnavailable)?;
            let writer = guard.as_mut().ok_or(Error::WriterUnavailable)?;
            let (history, payload) = deletes::restored(index.clock(), history, deletes::now_ms()?)?;
            Index::commit_clock(&mut writer.inner, &payload)?;
            writer.deleted = history;
            writer.can_restore = false;
        }
        index
            .reader
            .reload()
            .map_err(|_| Error::PublicationUncertain)?;
        let searcher = index.reader.searcher();
        let guard = index.writer.lock().map_err(|_| Error::WriterUnavailable)?;
        let writer = guard.as_ref().ok_or(Error::WriterUnavailable)?;
        let deleted = writer
            .deleted
            .keys()
            .map(|id| Term::from_field_text(index.id, id));
        let collisions = tantivy::query::TermSetQuery::new(deleted);
        // A deleted ID that is also live means the view was not consistent.
        if searcher.num_docs() != count
            || searcher.search(&collisions, &tantivy::collector::Count)? != 0
        {
            return Err(Error::Corrupt);
        }
        drop(guard);
        Ok(index)
    }
}

struct Writer {
    inner: IndexWriter,
    deleted: deletes::History,
    can_restore: bool,
}

pub struct Index {
    // Writers serialize increments. Rebuilds copy the counter with the snapshot.
    next: AtomicU64,
    term: u64,
    engine: tantivy::Index,
    reader: IndexReader,
    writer: Mutex<Option<Writer>>,
    nested: nested::Fields,
    vectors: vectors::Fields,
    types: BTreeMap<String, FieldType>,
    id: Field,
    source: Field,
}

pub fn validate_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 512 {
        return Err(Error::Invalid("expected an id of 1–512 bytes".into()));
    }
    Ok(())
}

fn date(value: &Value) -> Option<tantivy::DateTime> {
    let text = value.as_str()?;
    let timestamp = OffsetDateTime::parse(text, &Rfc3339).ok().or_else(|| {
        Date::parse(text, format_description!("[year]-[month]-[day]"))
            .ok()
            .map(|day| day.midnight().assume_utc())
    })?;
    Some(tantivy::DateTime::from_timestamp_nanos(
        timestamp.unix_timestamp_nanos().try_into().ok()?,
    ))
}

/// The caller only learns that a commit is uncertain. Tell the operator why.
/// Storage errors name files of the index, never documents.
fn uncertain(error: &dyn std::fmt::Display) -> Error {
    eprintln!("RustSearch could not confirm a commit: {error}");
    Error::PublicationUncertain
}

impl Index {
    pub fn create(path: impl AsRef<Path>, types: BTreeMap<String, FieldType>) -> Result<Self> {
        mapping::validate_mapping(&types)?;
        let mut builder = Schema::builder();
        builder.add_text_field("_id", STRING | STORED | FAST);
        builder.add_bytes_field("_source", STORED);
        nested::add_slots(&mut builder, &types)?;
        let enabled = analyze::PROFILES.map(|(kind, _, _)| types.values().any(|v| *v == kind));
        for (name, kind) in types {
            match kind {
                FieldType::Vector(n) => builder.add_bytes_field(&vectors::column(&name, n), FAST),
                FieldType::Nested => builder.add_bytes_field(&name, INDEXED),
                FieldType::Text => builder.add_text_field(&name, TEXT),
                FieldType::FoldedText => {
                    builder.add_text_field(&name, analyze::options(analyze::FOLD_NAME))
                }
                FieldType::DutchText => {
                    builder.add_text_field(&name, analyze::options(analyze::NL_NAME))
                }
                FieldType::EnglishText => {
                    builder.add_text_field(&name, analyze::options(analyze::EN_NAME))
                }
                FieldType::Keyword => builder.add_text_field(&name, STRING | FAST),
                FieldType::Long => builder.add_i64_field(&name, INDEXED | FAST),
                FieldType::Double => builder.add_f64_field(&name, INDEXED | FAST),
                FieldType::Boolean => builder.add_bool_field(&name, INDEXED | FAST),
                FieldType::Date => builder.add_date_field(
                    &name,
                    tantivy::schema::DateOptions::default()
                        .set_fast()
                        .set_precision(tantivy::schema::DateTimePrecision::Nanoseconds),
                ),
            };
        }
        for ((_, _, marker), present) in analyze::PROFILES.into_iter().zip(enabled) {
            if !present {
                continue;
            }
            // Old readers treat every non-fast string as ordinary text. They
            // reject this schema-only marker instead of mislabelling snapshots.
            builder.add_bytes_field(marker, tantivy::schema::BytesOptions::default());
        }
        std::fs::create_dir_all(&path)?;
        Self::attach(tantivy::Index::create_in_dir(path, builder.build())?, true)
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::attach(tantivy::Index::open_in_dir(path)?, false)
    }

    /// Create an empty index whose revision term the caller chose, and commit
    /// that clock at once. Every reopen and every copy created from the same
    /// term then reports identical revision tokens for identical writes.
    pub fn create_with_term(
        path: impl AsRef<Path>,
        types: BTreeMap<String, FieldType>,
        term: u64,
    ) -> Result<Self> {
        if !(1..=(1_u64 << 52)).contains(&term) {
            return Err(Error::Invalid("term out of range".into()));
        }
        let mut index = Self::create(path, types)?;
        index.term = term;
        {
            let mut guard = index.writer.lock().map_err(|_| Error::WriterUnavailable)?;
            let writer = guard.as_mut().ok_or(Error::WriterUnavailable)?;
            let payload = deletes::payload(index.clock(), &writer.deleted)?;
            Self::commit_clock(&mut writer.inner, &payload)?;
            writer.can_restore = false;
        }
        index
            .reader
            .reload()
            .map_err(|_| Error::PublicationUncertain)?;
        Ok(index)
    }

    /// Freeze every live document with its revision, the deletion history
    /// and the clock as one consistent view. Later writes do not change it.
    /// Sample only while the service holds no half-applied batch.
    pub fn freeze(&self) -> Result<Frozen> {
        let guard = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
        let writer = guard.as_ref().ok_or(Error::WriterUnavailable)?;
        let now = deletes::now_ms()?;
        let mut history = writer.deleted.clone();
        history.retain(|_, marker| marker.active(now));
        Ok(Frozen {
            searcher: self.reader.searcher(),
            id: self.id,
            source: self.source,
            types: self.types.clone(),
            clock: self.clock(),
            history: serde_json::to_value(history).map_err(|_| Error::Corrupt)?,
        })
    }

    /// Start an exact copy of a frozen view in an empty directory. Discard
    /// the directory unless `Exact::finish` succeeds.
    pub fn exact(
        path: impl AsRef<Path>,
        types: BTreeMap<String, FieldType>,
        clock: Revision,
    ) -> Result<Exact> {
        if !(1..=(1_u64 << 52)).contains(&clock.primary_term) || clock.seq_no > i64::MAX as u64 {
            return Err(Error::Invalid("clock out of range".into()));
        }
        let mut index = Self::create(path, types)?;
        index.term = clock.primary_term;
        index.next.store(clock.seq_no, Ordering::Relaxed);
        Ok(Exact { index, count: 0 })
    }

    // Derive the mapping from Tantivy's committed schema, avoiding a second metadata file.
    fn attach(engine: tantivy::Index, can_restore: bool) -> Result<Self> {
        use tantivy::schema::FieldType as Kind;
        let schema = engine.schema();
        let id = schema.get_field("_id")?;
        let source = schema.get_field("_source")?;
        let mut types = BTreeMap::new();
        let mut markers = [false; analyze::PROFILES.len()];
        for (field, entry) in schema.fields() {
            if field == id || field == source || entry.name().starts_with(nested::PREFIX) {
                continue;
            }
            let kind = match entry.field_type() {
                Kind::Str(_) if entry.is_fast() => FieldType::Keyword,
                Kind::Str(options) if options == &TEXT => FieldType::Text,
                Kind::Str(options) => analyze::PROFILES
                    .iter()
                    .find(|(_, name, _)| options == &analyze::options(name))
                    .map(|(kind, _, _)| *kind)
                    .ok_or(Error::Corrupt)?,
                Kind::Bytes(opts) if opts == &tantivy::schema::BytesOptions::default() => {
                    let i = analyze::PROFILES
                        .iter()
                        .position(|(_, _, marker)| entry.name() == *marker)
                        .ok_or(Error::Corrupt)?;
                    markers[i] = true;
                    continue;
                }
                Kind::I64(_) => FieldType::Long,
                Kind::F64(_) => FieldType::Double,
                Kind::Bool(_) => FieldType::Boolean,
                Kind::Bytes(_) if entry.is_indexed() && !entry.is_stored() => FieldType::Nested,
                Kind::Bytes(_) if entry.is_fast() && !entry.is_stored() => {
                    let (name, n) = vectors::parse_column(entry.name())?;
                    if types
                        .insert(name.to_owned(), FieldType::Vector(n))
                        .is_some()
                    {
                        return Err(Error::Corrupt);
                    }
                    continue;
                }
                Kind::Date(_) => FieldType::Date,
                _ => return Err(Error::Corrupt),
            };
            if types.insert(entry.name().to_owned(), kind).is_some() {
                return Err(Error::Corrupt);
            }
        }
        validate_mapping(&types)?;
        if markers != analyze::PROFILES.map(|(kind, _, _)| types.values().any(|v| *v == kind)) {
            return Err(Error::Corrupt);
        }
        let marker_count = markers.iter().filter(|v| **v).count();
        if marker_count > 0 {
            analyze::register(engine.tokenizers());
        }
        let nested = nested::slots(&schema, &types, 2 + marker_count)?;
        let writer = engine.writer_with_num_threads(1, 16_000_000)?;
        let (clock, deleted) = match engine.load_metas()?.payload {
            Some(data) => deletes::load(&data, deletes::now_ms()?)?,
            None => (Revision::fresh()?, BTreeMap::new()),
        };
        let reader = engine
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            next: AtomicU64::new(clock.seq_no),
            term: clock.primary_term,
            engine,
            reader,
            writer: Mutex::new(Some(Writer {
                inner: writer,
                can_restore,
                deleted,
            })),
            nested,
            vectors: vectors::fields(&schema, &types)?,
            types,
            id,
            source,
        })
    }

    /// Drain indexing and background merges before moving or reusing this directory.
    pub fn close(self) -> Result<()> {
        self.writer
            .into_inner()
            .map_err(|_| Error::WriterUnavailable)?
            .ok_or(Error::WriterUnavailable)?
            .inner
            .wait_merging_threads()?;
        Ok(())
    }

    pub fn schema(&self) -> &BTreeMap<String, FieldType> {
        &self.types
    }

    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// Live documents and physically retained deleted rows in one reader snapshot.
    pub fn doc_stats(&self) -> (u64, u64) {
        let searcher = self.reader.searcher();
        let deleted = searcher
            .segment_readers()
            .iter()
            .map(|segment| u64::from(segment.num_deleted_docs()))
            .sum();
        (searcher.num_docs(), deleted)
    }

    /// Segment bytes and maximum timestamp in Unix milliseconds for an append-only
    /// stream. Both are sampled from one reader, without retrieving document sources.
    pub fn stream_stats(&self, cancelled: &dyn Fn() -> bool) -> Result<(u64, i64)> {
        let searcher = self.reader.searcher();
        let cancel = cancel::Cancellation(Some(cancelled));
        cancel.check()?;
        let segments = searcher.segment_readers();
        if segments.len() > 128 {
            return Err(Error::Invalid(
                "stream statistics exceed 128 segments".into(),
            ));
        }
        if self.types.get("@timestamp") != Some(&FieldType::Date) {
            return Err(Error::Invalid(
                "stream statistics require a date field @timestamp".into(),
            ));
        }
        // OpenSearch initializes the maximum at zero, even for pre-epoch data.
        let (mut bytes, mut maximum) = (0u64, 0i64);
        for segment in segments {
            cancel.check()?;
            // Column maxima may include deleted values on mutable indexes.
            if segment.num_deleted_docs() != 0 {
                return Err(Error::Invalid(
                    "stream statistics require append-only segments".into(),
                ));
            }
            if segment.num_docs() > 0 {
                let timestamps = segment.fast_fields().date("@timestamp")?;
                if timestamps.get_cardinality() != tantivy::columnar::Cardinality::Full
                    || timestamps.num_docs() != segment.num_docs()
                {
                    return Err(Error::Corrupt);
                }
                maximum = maximum.max(timestamps.max_value().into_timestamp_millis());
            }
            bytes = bytes
                .checked_add(segment.space_usage()?.total().get_bytes())
                .ok_or(Error::Corrupt)?;
        }
        cancel.check()?;
        Ok((bytes, maximum))
    }

    /// Stream one committed snapshot, excluding deletions and superseded rows.
    pub fn visit_documents(&self, mut f: impl FnMut(String, Value) -> Result<()>) -> Result<()> {
        self.visit_revisions(self.reader.searcher(), |id, source, _, _| f(id, source))
    }

    /// Stream one committed snapshot and return its unexpired deletion markers.
    /// Keep a reader generation and its history together, but release the writer
    /// before the first callback. Restore with a new, independent primary term.
    pub fn visit_versioned(
        &self,
        mut f: impl FnMut(String, Value, u64) -> Result<()>,
    ) -> Result<Value> {
        let (searcher, mut history) = {
            let guard = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
            let writer = guard.as_ref().ok_or(Error::WriterUnavailable)?;
            (self.reader.searcher(), writer.deleted.clone())
        };
        self.visit_revisions(searcher, |id, source, _, version| {
            if version > i64::MAX as u64 {
                return Err(Error::Corrupt);
            }
            f(id, source, version)
        })?;
        let now = deletes::now_ms()?;
        history.retain(|_, marker| marker.active(now));
        serde_json::to_value(history).map_err(|_| Error::Corrupt)
    }

    /// Finalize a freshly created, unpublished staging index after importing
    /// each live ID once. Discard the staging directory on any restore error.
    pub fn restore_deletions(&self, history: Value) -> Result<()> {
        let mut guard = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
        let writer = guard.as_mut().ok_or(Error::WriterUnavailable)?;
        let clock = Revision {
            seq_no: self.next.load(Ordering::Relaxed),
            primary_term: self.term,
        };
        if !writer.can_restore || !writer.deleted.is_empty() || clock.seq_no != self.num_docs() {
            return Err(Error::Invalid(
                "restore requires a fresh staging index with unique IDs".into(),
            ));
        }
        let (history, payload) = deletes::restored(clock, history, deletes::now_ms()?)?;
        if !history.is_empty() {
            let terms = history.keys().map(|id| Term::from_field_text(self.id, id));
            let query = tantivy::query::TermSetQuery::new(terms);
            if self
                .reader
                .searcher()
                .search(&query, &tantivy::collector::Count)?
                != 0
            {
                return Err(Error::Corrupt);
            }
            if let Err(error) = Self::commit_clock(&mut writer.inner, &payload) {
                *guard = None;
                return Err(error);
            }
            writer.deleted = history;
        }
        writer.can_restore = false;
        Ok(())
    }

    fn visit_revisions(
        &self,
        searcher: tantivy::Searcher,
        mut f: impl FnMut(String, Value, Option<Revision>, u64) -> Result<()>,
    ) -> Result<()> {
        for (segment, reader) in searcher.segment_readers().iter().enumerate() {
            for id in reader.doc_ids_alive() {
                let address = tantivy::DocAddress::new(segment as u32, id);
                let doc: TantivyDocument = searcher.doc(address)?;
                let rev = Revision::from_doc(&doc, self.source)?;
                let hit = self.decode(&doc, 0.0, None)?;
                f(
                    hit.id,
                    hit.source,
                    rev,
                    Revision::version(&doc, self.source)?,
                )?;
            }
        }
        Ok(())
    }

    /// Copy the current snapshot into a new staging directory. The caller must
    /// serialize writes until publication and discard staging on failure.
    pub fn rebuild(&self, path: &Path, schema: BTreeMap<String, FieldType>) -> Result<Self> {
        if self
            .types
            .iter()
            .any(|(name, kind)| schema.get(name) != Some(kind))
        {
            return Err(Error::Invalid(
                "existing field types must be preserved".into(),
            ));
        }
        let mut target = Self::create(path, schema)?;
        target.term = self.term;
        target
            .next
            .store(self.next.load(Ordering::Relaxed), Ordering::Relaxed);
        {
            let mut guard = target.writer.lock().map_err(|_| Error::WriterUnavailable)?;
            let writer = guard.as_mut().ok_or(Error::WriterUnavailable)?;
            writer.can_restore = false;
            let original = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
            writer.deleted = original
                .as_ref()
                .ok_or(Error::WriterUnavailable)?
                .deleted
                .clone();
            drop(original);
            self.visit_revisions(self.reader.searcher(), |id, source, rev, version| {
                let mut doc = target.document(&id, source)?;
                if let Some(rev) = rev {
                    rev.store(&mut doc, target.source, version);
                }
                writer.inner.add_document(doc)?;
                Ok(())
            })?;
            let now = deletes::now_ms()?;
            writer.deleted.retain(|_, marker| marker.active(now));
            let payload = deletes::payload(
                Revision {
                    seq_no: target.next.load(Ordering::Relaxed),
                    primary_term: target.term,
                },
                &writer.deleted,
            )?;
            Self::commit_clock(&mut writer.inner, &payload)?;
            target.reader.reload()?;
        }
        Ok(target)
    }

    fn field(&self, name: &str) -> Result<(Field, FieldType)> {
        let kind = self
            .types
            .get(name)
            .ok_or_else(|| Error::Invalid(format!("unknown field {name}")))?;
        if matches!(kind, FieldType::Vector(_)) {
            return Err(Error::Invalid("vector field requires knn".into()));
        }
        if *kind == FieldType::Nested || self.nested.contains_key(name) {
            return Err(Error::Invalid("field requires a nested query".into()));
        }
        Ok((self.engine.schema().get_field(name)?, *kind))
    }

    fn add_value(
        doc: &mut TantivyDocument,
        field: Field,
        kind: FieldType,
        name: &str,
        value: &Value,
    ) -> Result<()> {
        let invalid = || Error::Invalid(format!("invalid {kind:?} value for {name}"));
        match kind {
            FieldType::Vector(_) | FieldType::Nested => return Err(invalid()),
            FieldType::Text
            | FieldType::FoldedText
            | FieldType::DutchText
            | FieldType::EnglishText => doc.add_text(field, value.as_str().ok_or_else(invalid)?),
            FieldType::Keyword => doc.add_text(
                field,
                value
                    .as_str()
                    .filter(|s| s.len() <= mapping::MAX_KEYWORD_BYTES)
                    .ok_or_else(invalid)?,
            ),
            FieldType::Long => doc.add_i64(field, value.as_i64().ok_or_else(invalid)?),
            FieldType::Double => doc.add_f64(field, value.as_f64().ok_or_else(invalid)?),
            FieldType::Boolean => doc.add_bool(field, value.as_bool().ok_or_else(invalid)?),
            FieldType::Date => doc.add_date(field, date(value).ok_or_else(invalid)?),
        }
        Ok(())
    }

    fn document(&self, id: &str, source: Value) -> Result<TantivyDocument> {
        let mut doc = TantivyDocument::default();
        doc.add_text(self.id, id);
        self.index_vectors(&mut doc, &source)?;
        self.index_nested(&mut doc, &source)?;
        self.mapped_values(&source, |name, value, _| {
            let (field, kind) = self.field(name)?;
            Self::add_value(&mut doc, field, kind, name, value)
        })?;
        doc.add_bytes(
            self.source,
            &serde_json::to_vec(&source).map_err(|_| Error::Corrupt)?,
        );
        Ok(doc)
    }

    /// Reject the whole batch if any item is invalid.
    pub fn bulk(&self, changes: Vec<(String, Option<Value>)>) -> Result<()> {
        self.write_changes(
            changes.into_iter().map(|(id, source)| (id, source, None)),
            false,
        )?;
        Ok(())
    }

    /// Commit all accepted changes together. Each result corresponds to one input item.
    /// An infrastructure error fails the call and must never be treated as an item error.
    pub fn bulk_partial(
        &self,
        changes: Vec<(String, Option<Value>)>,
    ) -> Result<Vec<Option<String>>> {
        self.write_changes(
            changes.into_iter().map(|(id, source)| (id, source, None)),
            true,
        )
    }

    /// Persist versions computed by the server under its per-index write lock.
    pub fn write_versioned(
        &self,
        changes: Vec<(String, Option<Value>, u64)>,
        partial: bool,
    ) -> Result<Vec<Option<String>>> {
        self.write_changes(
            changes
                .into_iter()
                .map(|(id, source, version)| (id, source, Some(version))),
            partial,
        )
    }

    /// Only for version checks under the same per-index write lock as write_versioned.
    /// A marker never makes a document visible or satisfies a live revision guard.
    pub fn deleted_version(&self, id: &str) -> Result<Option<u64>> {
        validate_id(id)?;
        let guard = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
        let writer = guard.as_ref().ok_or(Error::WriterUnavailable)?;
        let now = deletes::now_ms()?;
        Ok(writer
            .deleted
            .get(id)
            .filter(|marker| marker.active(now))
            .map(|marker| marker.version))
    }

    fn commit_clock(writer: &mut IndexWriter, payload: &str) -> Result<()> {
        let mut prepared = writer.prepare_commit()?;
        prepared.set_payload(payload);
        // An error from the publication step need not imply the old metadata
        // is still current. Do not recover by replaying the old writer clock.
        prepared.commit().map_err(|error| uncertain(&error))?;
        // Tantivy 0.26 syncs the directory before replacing meta.json.
        // Confirm the replacement too, independently of optional file GC.
        use tantivy::Directory;
        writer
            .index()
            .directory()
            .sync_directory()
            .map_err(|error| uncertain(&error))
    }

    fn write_changes(
        &self,
        changes: impl ExactSizeIterator<Item = (String, Option<Value>, Option<u64>)>,
        partial: bool,
    ) -> Result<Vec<Option<String>>> {
        let mut staged = Vec::with_capacity(changes.len());
        let mut errors = Vec::with_capacity(changes.len());
        for (id, source, version) in changes {
            let doc = validate_id(&id).and_then(|_| {
                if version.is_some_and(|v| v > i64::MAX as u64) {
                    return Err(Error::Invalid("version out of range".into()));
                }
                source.map(|value| self.document(&id, value)).transpose()
            });
            match doc {
                Ok(doc) => {
                    staged.push((id, doc, version));
                    errors.push(None);
                }
                Err(Error::Invalid(_)) if partial => {
                    errors.push(Some("invalid document or id".into()))
                }
                Err(e) => return Err(e),
            }
        }
        if staged.is_empty() {
            return Ok(errors);
        }
        let mut guard = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
        let writer = guard.as_mut().ok_or(Error::WriterUnavailable)?;
        let now = deletes::now_ms()?;
        writer.deleted.retain(|_, marker| marker.active(now));
        // A normal insert or replacement borrows the history without copying it.
        let mut deleted = std::borrow::Cow::Borrowed(&writer.deleted);
        let mut next = self.next.load(Ordering::Relaxed);
        let mut operations = Vec::with_capacity(staged.len() * 2);
        // Only unversioned batches with deletes need to track earlier puts by ID.
        let track = staged
            .iter()
            .any(|(_, doc, v)| doc.is_none() && v.is_none());
        let mut pending = BTreeMap::new();
        for (id, doc, version) in staged {
            let rev = Revision {
                seq_no: next,
                primary_term: self.term,
            };
            next = next
                .checked_add(1)
                .filter(|n| *n <= i64::MAX as u64)
                .ok_or(Error::WriterUnavailable)?;
            let version = if let Some(version) = version {
                version
            } else {
                let prior = if let Some(marker) = deleted.get(&id) {
                    marker.version
                } else if let Some(v) = pending.get(&id) {
                    *v
                } else if doc.is_none() {
                    self.get_revision(&id)?.map_or(0, |row| row.2)
                } else {
                    0
                };
                prior
                    .checked_add(1)
                    .filter(|v| *v <= i64::MAX as u64)
                    .ok_or(Error::WriterUnavailable)?
            };
            operations.push(UserOperation::Delete(Term::from_field_text(self.id, &id)));
            if let Some(mut doc) = doc {
                if deleted.contains_key(&id) {
                    deleted.to_mut().remove(&id);
                }
                if track {
                    pending.insert(id, version);
                }
                rev.store(&mut doc, self.source, version);
                operations.push(UserOperation::Add(doc));
            } else {
                deleted
                    .to_mut()
                    .insert(id, deletes::Marker::new(version, now));
            }
        }
        let clock = Revision {
            seq_no: next,
            primary_term: self.term,
        };
        let payload = deletes::payload(clock, &deleted)?;
        if let Err(error) = writer
            .inner
            .run(operations)
            .map_err(Error::from)
            .and_then(|_| Self::commit_clock(&mut writer.inner, &payload))
        {
            // Only failures known to precede publication can be rolled back.
            if matches!(error, Error::PublicationUncertain) || writer.inner.rollback().is_err() {
                *guard = None;
            }
            return Err(error);
        }
        if self.reader.reload().is_err() {
            // Do not allow another conditional write based on a stale reader.
            *guard = None;
            return Err(Error::PublicationUncertain);
        }
        if let std::borrow::Cow::Owned(updated) = deleted {
            writer.deleted = updated;
        }
        self.next.store(next, Ordering::Relaxed);
        Ok(errors)
    }

    /// On Unix, synchronize the directory holding the committed segment metadata.
    /// No new commit, reader reload, merge drain or recovery is performed.
    pub fn flush_committed(&self) -> Result<()> {
        use tantivy::Directory;
        if !cfg!(unix) {
            return Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into());
        }
        let guard = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
        let writer = guard.as_ref().ok_or(Error::WriterUnavailable)?;
        writer.inner.index().directory().sync_directory()?;
        Ok(())
    }

    /// Reopen the current committed generation, including after a failed reload.
    pub fn refresh(&self) -> Result<()> {
        self.reader.reload()?;
        Ok(())
    }

    pub fn put(&self, id: &str, source: Value) -> Result<()> {
        self.bulk(vec![(id.into(), Some(source))])
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        self.bulk(vec![(id.into(), None)])
    }

    pub fn get(&self, id: &str) -> Result<Option<Value>> {
        Ok(self.get_revision(id)?.map(|(value, _, _)| value))
    }

    /// Next unallocated sequence number and the fixed term of the committed
    /// state. Sample only under the service's exclusive per-index write guard.
    pub fn clock(&self) -> Revision {
        Revision {
            seq_no: self.next.load(Ordering::Relaxed),
            primary_term: self.term,
        }
    }

    /// Last allocated token. Only sample after a successful single write while
    /// holding the service's exclusive per-index write guard.
    pub fn last_revision(&self) -> Option<Revision> {
        Some(Revision {
            seq_no: self.next.load(Ordering::Relaxed).checked_sub(1)?,
            primary_term: self.term,
        })
    }

    fn address(
        &self,
        searcher: &tantivy::Searcher,
        id: &str,
    ) -> Result<Option<tantivy::DocAddress>> {
        validate_id(id)?;
        let query = TermQuery::new(Term::from_field_text(self.id, id), IndexRecordOption::Basic);
        let docs = searcher.search(&query, &TopDocs::with_limit(1).order_by_score())?;
        Ok(docs.first().map(|(_, addr)| *addr))
    }

    pub fn get_revision(&self, id: &str) -> Result<Option<(Value, Option<Revision>, u64)>> {
        let searcher = self.reader.searcher();
        self.address(&searcher, id)?
            .map(|addr| {
                let doc: TantivyDocument = searcher.doc(addr)?;
                let rev = Revision::from_doc(&doc, self.source)?;
                Ok((
                    self.decode(&doc, 0.0, None)?.source,
                    rev,
                    Revision::version(&doc, self.source)?,
                ))
            })
            .transpose()
    }

    fn hit(
        &self,
        searcher: &tantivy::Searcher,
        addr: tantivy::DocAddress,
        score: f32,
        source_budget: Option<&mut usize>,
    ) -> Result<Hit> {
        let doc: TantivyDocument = searcher.doc(addr)?;
        self.decode(&doc, score, source_budget)
    }
    fn decode(
        &self,
        doc: &TantivyDocument,
        score: f32,
        source_budget: Option<&mut usize>,
    ) -> Result<Hit> {
        let id = doc
            .get_first(self.id)
            .and_then(|v| v.as_str())
            .ok_or(Error::Corrupt)?
            .to_owned();
        let bytes = doc
            .get_first(self.source)
            .and_then(|v| v.as_bytes())
            .ok_or(Error::Corrupt)?;
        if let Some(remaining) = source_budget {
            *remaining = remaining.checked_sub(bytes.len()).ok_or_else(|| {
                Error::Invalid("page sources exceed 16 MiB, request fewer hits".into())
            })?;
        }
        let source = serde_json::from_slice(bytes).map_err(|_| Error::Corrupt)?;
        Ok(Hit {
            id,
            source,
            score,
            stored: (
                Revision::version(doc, self.source)?,
                Revision::from_doc(doc, self.source)?,
            ),
            sort_value: None,
            collapse_key: None,
            members: None,
            sort: None,
        })
    }
}

#[cfg(test)]
mod durability;
