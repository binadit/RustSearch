//! A local, typed search index. Store one independently selectable variant per document.
//! All changes in a bulk call become visible in a single reader generation.
use std::{collections::BTreeMap, path::Path, sync::Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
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

mod mapping;
mod metrics;
pub use metrics::{Metric, MetricKind};
mod search;
pub use mapping::{validate_mapping, visit_values};

#[derive(Debug, thiserror::Error)]
pub enum Error {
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
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    Text,
    Keyword,
    Long,
    Double,
    Boolean,
    Date,
}

/// A bounded, single level of Boolean composition. Filters never contribute score.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Boolean {
    pub must: Vec<Clause>,
    pub filter: Vec<Clause>,
    pub must_not: Vec<Clause>,
    pub should: Vec<Clause>,
    pub minimum_should_match: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Clause {
    All,
    Match(Vec<String>, String),
    Condition(String, Value),
    Phrase(String, String),
    Prefix(String, String),
    Wildcard(String, String),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Search {
    pub boolean: Option<Boolean>,
    pub q: String,
    pub fields: Vec<String>,
    pub filters: BTreeMap<String, Value>,
    pub facets: Vec<String>,
    pub metrics: BTreeMap<String, Metric>,
    /// Count a single group identifier per hit. Reject hits missing this identifier.
    pub distinct_by: Option<String>,
    /// Count each distinct keyword in the bucket, skipping absent values.
    pub cardinality: Option<String>,
    pub sort: Option<Sort>,
    pub from: usize,
    pub size: usize,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            boolean: None,
            q: String::new(),
            fields: Vec::new(),
            filters: BTreeMap::new(),
            facets: Vec::new(),
            metrics: BTreeMap::new(),
            distinct_by: None,
            cardinality: None,
            sort: None,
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

#[derive(Debug, Serialize)]
pub struct Hit {
    pub id: String,
    pub source: Value,
    pub score: f32,
}

pub type FacetCounts = BTreeMap<String, BTreeMap<String, u64>>;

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
}

pub struct Index {
    engine: tantivy::Index,
    reader: IndexReader,
    writer: Mutex<Option<IndexWriter>>,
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

impl Index {
    pub fn create(path: impl AsRef<Path>, types: BTreeMap<String, FieldType>) -> Result<Self> {
        mapping::validate_mapping(&types)?;
        let mut builder = Schema::builder();
        builder.add_text_field("_id", STRING | STORED | FAST);
        builder.add_bytes_field("_source", STORED);
        for (name, kind) in types {
            match kind {
                FieldType::Text => builder.add_text_field(&name, TEXT),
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
        std::fs::create_dir_all(&path)?;
        Self::attach(tantivy::Index::create_in_dir(path, builder.build())?)
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::attach(tantivy::Index::open_in_dir(path)?)
    }

    // Derive the mapping from Tantivy's committed schema, avoiding a second metadata file.
    fn attach(engine: tantivy::Index) -> Result<Self> {
        use tantivy::schema::FieldType as Kind;
        let schema = engine.schema();
        let id = schema.get_field("_id")?;
        let source = schema.get_field("_source")?;
        let mut types = BTreeMap::new();
        for (field, entry) in schema.fields() {
            if field == id || field == source {
                continue;
            }
            let kind = match entry.field_type() {
                Kind::Str(_) if entry.is_fast() => FieldType::Keyword,
                Kind::Str(_) => FieldType::Text,
                Kind::I64(_) => FieldType::Long,
                Kind::F64(_) => FieldType::Double,
                Kind::Bool(_) => FieldType::Boolean,
                Kind::Date(_) => FieldType::Date,
                _ => return Err(Error::Corrupt),
            };
            types.insert(entry.name().to_owned(), kind);
        }
        let writer = engine.writer_with_num_threads(1, 16_000_000)?;
        let reader = engine
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            engine,
            reader,
            writer: Mutex::new(Some(writer)),
            types,
            id,
            source,
        })
    }

    pub fn schema(&self) -> &BTreeMap<String, FieldType> {
        &self.types
    }

    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// Stream one committed snapshot, excluding deletions and superseded rows.
    pub fn visit_documents(&self, mut f: impl FnMut(String, Value) -> Result<()>) -> Result<()> {
        let searcher = self.reader.searcher();
        for (segment, reader) in searcher.segment_readers().iter().enumerate() {
            for id in reader.doc_ids_alive() {
                let address = tantivy::DocAddress::new(segment as u32, id);
                let hit = self.hit(&searcher, address, 0.0, None)?;
                f(hit.id, hit.source)?;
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
        let target = Self::create(path, schema)?;
        {
            let mut guard = target.writer.lock().map_err(|_| Error::WriterUnavailable)?;
            let writer = guard.as_mut().ok_or(Error::WriterUnavailable)?;
            self.visit_documents(|id, source| {
                writer.add_document(target.document(&id, source)?)?;
                Ok(())
            })?;
            writer.commit()?;
            target.reader.reload()?;
        }
        Ok(target)
    }

    fn field(&self, name: &str) -> Result<(Field, FieldType)> {
        let kind = self
            .types
            .get(name)
            .ok_or_else(|| Error::Invalid(format!("unknown field {name}")))?;
        Ok((self.engine.schema().get_field(name)?, *kind))
    }

    fn document(&self, id: &str, source: Value) -> Result<TantivyDocument> {
        let mut doc = TantivyDocument::default();
        doc.add_text(self.id, id);
        self.mapped_values(&source, |name, value, _| {
            let (field, kind) = self.field(name)?;
            let invalid = || Error::Invalid(format!("invalid {kind:?} value for {name}"));
            match kind {
                FieldType::Text => doc.add_text(field, value.as_str().ok_or_else(invalid)?),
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
        })?;
        doc.add_bytes(
            self.source,
            &serde_json::to_vec(&source).map_err(|_| Error::Corrupt)?,
        );
        Ok(doc)
    }

    /// Reject the whole batch if any item is invalid.
    pub fn bulk(&self, changes: Vec<(String, Option<Value>)>) -> Result<()> {
        let mut operations = Vec::with_capacity(changes.len() * 2);
        for (id, source) in changes {
            self.stage_change(&mut operations, &id, source)?;
        }
        self.commit_changes(operations)
    }

    /// Commit all accepted changes together. Each result corresponds to one input item.
    /// An infrastructure error fails the call and must never be treated as an item error.
    pub fn bulk_partial(
        &self,
        changes: Vec<(String, Option<Value>)>,
    ) -> Result<Vec<Option<String>>> {
        let mut operations = Vec::with_capacity(changes.len() * 2);
        let mut errors = Vec::with_capacity(changes.len());
        for (id, source) in changes {
            match self.stage_change(&mut operations, &id, source) {
                Ok(()) => errors.push(None),
                Err(Error::Invalid(_)) => errors.push(Some("invalid document or id".into())),
                Err(error) => return Err(error),
            }
        }
        self.commit_changes(operations)?;
        Ok(errors)
    }

    fn stage_change(
        &self,
        operations: &mut Vec<UserOperation>,
        id: &str,
        source: Option<Value>,
    ) -> Result<()> {
        validate_id(id)?;
        // Validate the replacement before queuing deletion of any existing document.
        let replacement = source.map(|value| self.document(id, value)).transpose()?;
        operations.push(UserOperation::Delete(Term::from_field_text(self.id, id)));
        if let Some(doc) = replacement {
            operations.push(UserOperation::Add(doc));
        }
        Ok(())
    }

    fn commit_changes(&self, operations: Vec<UserOperation>) -> Result<()> {
        if operations.is_empty() {
            return Ok(());
        }
        let mut guard = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
        let writer = guard.as_mut().ok_or(Error::WriterUnavailable)?;
        if let Err(error) = writer.run(operations).and_then(|_| writer.commit()) {
            if writer.rollback().is_err() {
                *guard = None;
            }
            return Err(error.into());
        }
        self.reader.reload()?;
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
        validate_id(id)?;
        let query = TermQuery::new(Term::from_field_text(self.id, id), IndexRecordOption::Basic);
        let searcher = self.reader.searcher();
        let docs = searcher.search(&query, &TopDocs::with_limit(1).order_by_score())?;
        docs.first()
            .map(|(_, addr)| self.hit(&searcher, *addr, 0.0, None).map(|h| h.source))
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
        Ok(Hit { id, source, score })
    }
}
