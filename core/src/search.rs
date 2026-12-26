use rustsearch_facets::DistinctCounts;
use serde_json::Value;
use std::{borrow::Cow, collections::BTreeMap, ops::Bound};
use tantivy::{
    DocAddress, DocSet, Order, Searcher, Term,
    collector::{Collector, Count, DocSetCollector, TopDocs},
    query::{
        AllQuery, BooleanQuery, BoostQuery, ConstScoreQuery, DisjunctionMaxQuery, EmptyQuery,
        EnableScoring, ExistsQuery, Occur, PhraseQuery, Query, RangeQuery, TermQuery,
    },
    schema::{Field, IndexRecordOption},
};

use tantivy::collector::sort_key::{SortBySimilarityScore, SortByStaticFastValue, SortByString};

use tantivy::query::Explanation as ScoreTree;

use super::{
    Boolean, Clause, DistinctValues, Error, Explanation, FacetCounts, FieldType, Index, Result,
    Search, SearchResult, cancel::Cancellation, date,
};

fn exact(field: Field, kind: FieldType, value: &Value) -> Result<Term> {
    let bad = || Error::Invalid(format!("invalid filter for {kind:?}"));
    Ok(match kind {
        FieldType::Keyword => Term::from_field_text(field, value.as_str().ok_or_else(bad)?),
        FieldType::Long => Term::from_field_i64(field, value.as_i64().ok_or_else(bad)?),
        FieldType::Double => Term::from_field_f64(field, value.as_f64().ok_or_else(bad)?),
        FieldType::Boolean => Term::from_field_bool(field, value.as_bool().ok_or_else(bad)?),
        FieldType::Date => Term::from_field_date(field, date(value).ok_or_else(bad)?),
        FieldType::Vector(_)
        | FieldType::Nested
        | FieldType::Text
        | FieldType::FoldedText
        | FieldType::DutchText
        | FieldType::EnglishText => {
            return Err(Error::Invalid(
                "exact filters require a keyword or scalar field".into(),
            ));
        }
    })
}

pub(super) fn filter(field: Field, kind: FieldType, value: &Value) -> Result<Box<dyn Query>> {
    if let Some(options) = value.as_array() {
        if options.is_empty() {
            return Ok(Box::new(EmptyQuery));
        }
        if options.len() > 4096 || matches!(kind, FieldType::Date) {
            return Err(Error::Invalid("expected up to 4096 non-date terms".into()));
        }
        let terms = options
            .iter()
            .map(|value| exact(field, kind, value))
            .collect::<Result<Vec<_>>>()?;
        return Ok(Box::new(tantivy::query::TermSetQuery::new(terms)));
    }
    if let Some(bounds) = value.as_object() {
        if bounds.is_empty()
            || !matches!(kind, FieldType::Long | FieldType::Double | FieldType::Date)
        {
            return Err(Error::Invalid("expected a numeric or date range".into()));
        }
        let mut lower = Bound::Unbounded;
        let mut upper = Bound::Unbounded;
        for (op, val) in bounds {
            let term = exact(field, kind, val)?;
            match op.as_str() {
                "gte" if matches!(lower, Bound::Unbounded) => lower = Bound::Included(term),
                "gt" if matches!(lower, Bound::Unbounded) => lower = Bound::Excluded(term),
                "lte" if matches!(upper, Bound::Unbounded) => upper = Bound::Included(term),
                "lt" if matches!(upper, Bound::Unbounded) => upper = Bound::Excluded(term),
                _ => {
                    return Err(Error::Invalid(format!(
                        "invalid or duplicate range bound {op}"
                    )));
                }
            }
        }
        return Ok(Box::new(RangeQuery::new(lower, upper)));
    }
    let term = exact(field, kind, value)?;
    if kind == FieldType::Date {
        return Ok(Box::new(RangeQuery::new(
            Bound::Included(term.clone()),
            Bound::Included(term),
        )));
    }
    Ok(Box::new(TermQuery::new(term, IndexRecordOption::Basic)))
}

impl Index {
    pub(super) fn text_query(
        &self,
        q: &str,
        fields: &[String],
        minimum: Option<&Value>,
        all: bool,
    ) -> Result<Box<dyn Query>> {
        self.text_with_weights(q, fields, minimum, all, None, None)
    }

    fn text_with_weights(
        &self,
        q: &str,
        fields: &[String],
        minimum: Option<&Value>,
        all: bool,
        weighted: Option<Vec<(&str, f32)>>,
        bm25: Option<super::Bm25>,
    ) -> Result<Box<dyn Query>> {
        let q = q.trim();
        if q.len() > 4096 || fields.len() > 256 {
            return Err(Error::Invalid("query too large".into()));
        }
        let mut options: Vec<Box<dyn Query>> = Vec::new();
        let mut text_fields = Vec::new();
        let mut analyzers = Vec::new();
        let selected = if let Some(weighted) = weighted {
            weighted
        } else if fields.is_empty() {
            self.types
                .iter()
                .filter_map(|(name, kind)| {
                    (!matches!(kind, FieldType::Vector(_) | FieldType::Nested)
                        && !self.nested.contains_key(name))
                    .then_some((name.as_str(), 1.0))
                })
                .collect::<Vec<_>>()
        } else {
            fields.iter().map(|name| (name.as_str(), 1.0)).collect()
        };
        for (name, weight) in selected {
            let (field, kind) = self.field(name)?;
            if minimum.is_some() && !kind.is_text() {
                return Err(Error::Invalid("match minimum requires a text field".into()));
            }
            match kind {
                FieldType::Keyword => options.push(crate::boost::term(
                    Term::from_field_text(field, q),
                    IndexRecordOption::Basic,
                    weight,
                )),
                FieldType::Text
                | FieldType::FoldedText
                | FieldType::DutchText
                | FieldType::EnglishText => {
                    let profile = match analyzers.iter().position(|(profile, _)| *profile == kind) {
                        Some(i) => i,
                        None => {
                            analyzers.push((kind, self.engine.tokenizer_for_field(field)?));
                            analyzers.len() - 1
                        }
                    };
                    text_fields.push((field, weight, profile));
                }
                _ if fields.is_empty() => (),
                _ => return Err(Error::Invalid(format!("cannot search {name} as text"))),
            }
        }
        if q.is_empty() {
            if minimum.is_some() {
                return Err(Error::Invalid("expected a non-empty query".into()));
            }
            return Ok(Box::new(AllQuery));
        }
        if !text_fields.is_empty() {
            // Analyze once per profile. All analyzers have identical token
            // boundaries and drop rules. Keep the original field/boost order.
            let mut streams = analyzers
                .iter_mut()
                .map(|(_, a)| a.token_stream(q))
                .collect::<Vec<_>>();
            let mut words = Vec::new();
            while streams[0].advance() {
                if words.len() >= 64 {
                    return Err(Error::Invalid("too many query terms".into()));
                }
                let position = streams[0].token().position;
                for extra in streams.iter_mut().skip(1) {
                    if !extra.advance() || extra.token().position != position {
                        return Err(Error::Corrupt);
                    }
                }
                let terms = text_fields
                    .iter()
                    .map(|&(field, weight, profile)| {
                        let term = Term::from_field_text(field, &streams[profile].token().text);
                        (
                            Occur::Should,
                            match bm25 {
                                Some(params) => params.term(term),
                                None => {
                                    crate::boost::term(term, IndexRecordOption::WithFreqs, weight)
                                }
                            },
                        )
                    })
                    .collect();
                words.push(Box::new(BooleanQuery::new(terms)) as Box<dyn Query>);
            }
            if streams.iter_mut().skip(1).any(|s| s.advance()) {
                return Err(Error::Corrupt);
            }
            if !all || minimum.is_some() {
                // A minimum only counts optional tokens. With AND there are
                // none, so a positive absolute minimum is unsatisfiable.
                let optional = if all { 0 } else { words.len() };
                let needed = minimum
                    .map(|rule| super::minimum_should_match(rule, optional))
                    .transpose()?
                    .unwrap_or(0);
                // OpenSearch rewrites one token to a term before applying a minimum.
                if words.len() == 1 {
                    return words.pop().ok_or(Error::Corrupt);
                }
                if words.is_empty() || needed > optional {
                    return Ok(Box::new(EmptyQuery));
                }
                if all {
                    return Ok(Box::new(BooleanQuery::intersection(words)));
                }
                let needed = needed.max(1);
                let clauses = words
                    .into_iter()
                    .map(|word| (Occur::Should, word))
                    .collect();
                return Ok(Box::new(BooleanQuery::with_minimum_required_clauses(
                    clauses, needed,
                )));
            }
            if !words.is_empty() {
                options.push(Box::new(BooleanQuery::intersection(words)));
            }
        }
        if options.is_empty() {
            return Ok(Box::new(EmptyQuery));
        }
        Ok(Box::new(BooleanQuery::union(options)))
    }

    fn clause(
        &self,
        clause: &Clause,
        searcher: &Searcher,
        cancel: Cancellation<'_>,
    ) -> Result<Box<dyn Query>> {
        match clause {
            Clause::Related {
                child_query,
                field,
                value,
            } => self.related(*child_query, field, value, searcher, cancel),
            Clause::GeoDistance(spec) => self.geo_distance(spec, searcher, cancel),
            Clause::Nested { path, filter } => self.nested_query(path, filter),
            Clause::Regexp(name, pattern) => self.regexp_query(name, pattern, searcher, cancel),
            Clause::Fuzzy(name, spec) => self.fuzzy_query(name, spec, searcher, cancel),
            Clause::All => Ok(Box::new(AllQuery)),
            Clause::None => Ok(Box::new(EmptyQuery)),
            Clause::Exists(name) => {
                let (field, kind) = self.field(name)?;
                // Presence is read from the column of a field. Text has none.
                if kind.is_text() {
                    return Err(Error::Invalid(
                        "exists requires a keyword, long, double, boolean or date field".into(),
                    ));
                }
                let column = self.engine.schema().get_field_name(field).to_owned();
                Ok(Box::new(ExistsQuery::new(column, false)))
            }
            Clause::Bool(inner) => Ok(Box::new(self.boolean(inner, searcher, cancel)?)),
            Clause::Boosted(inner, weight) => {
                if !(0.0..=100.0).contains(weight) {
                    return Err(Error::Invalid("expected a boost from 0 to 100".into()));
                }
                let inner = self.clause(inner, searcher, cancel)?;
                Ok(Box::new(BoostQuery::new(inner, *weight as f32)))
            }
            Clause::ConstantScore { filter, weight } => {
                if !(0.0..=100.0).contains(weight) {
                    return Err(Error::Invalid("expected a score from 0 to 100".into()));
                }
                Ok(Box::new(ConstScoreQuery::new(
                    Box::new(self.boolean(filter, searcher, cancel)?),
                    *weight as f32,
                )))
            }
            Clause::DisMax {
                queries,
                tie_breaker,
            } => {
                if !(1..=Boolean::MAX_CLAUSES).contains(&queries.len())
                    || !(0.0..=1.0).contains(tie_breaker)
                {
                    return Err(Error::Invalid(
                        "expected 1 to 32 queries and a tie_breaker from 0 to 1".into(),
                    ));
                }
                let queries = queries
                    .iter()
                    .map(|query| Ok(Box::new(self.boolean(query, searcher, cancel)?) as _))
                    .collect::<Result<_>>()?;
                Ok(Box::new(DisjunctionMaxQuery::with_tie_breaker(
                    queries,
                    *tie_breaker as f32,
                )))
            }
            Clause::MatchBoolPrefix { field, query, all } => {
                self.autocomplete_query(field, query, *all, searcher, cancel)
            }
            Clause::Match(fields, q) => {
                self.text_with_weights(q, fields, None, true, crate::boost::fields(fields)?, None)
            }
            Clause::MatchMinimum(field, q, minimum) => {
                self.text_query(q, std::slice::from_ref(field), Some(minimum), false)
            }
            Clause::MatchBm25 {
                field,
                query,
                all,
                minimum,
                params,
            } => {
                params.validate()?;
                if !self.field(field)?.1.is_text() || query.trim().is_empty() || query.len() > 4096
                {
                    return Err(Error::Invalid("rustsearch_bm25 requires a text field and a nonblank query through 4096 bytes".into()));
                }
                self.text_with_weights(
                    query,
                    std::slice::from_ref(field),
                    minimum.as_ref(),
                    *all,
                    None,
                    Some(*params),
                )
            }
            Clause::MatchOperator {
                field,
                query,
                all,
                minimum,
            } => {
                if query.trim().is_empty() || query.len() > 4096 {
                    return Err(Error::Invalid(
                        "expected a nonblank query through 4096 bytes".into(),
                    ));
                }
                if let Some(FieldType::Keyword) = self.types.get(field) {
                    // Raw keyword terms preserve whitespace and case. A single
                    // term still validates the rule but never applies a threshold.
                    if let Some(rule) = minimum {
                        super::minimum_should_match(rule, 1)?;
                    }
                    let (key, _) = self.field(field)?;
                    return Ok(Box::new(TermQuery::new(
                        Term::from_field_text(key, query),
                        IndexRecordOption::Basic,
                    )));
                }
                self.text_query(query, std::slice::from_ref(field), minimum.as_ref(), *all)
            }
            Clause::WeightedTerm {
                field,
                value,
                weight,
            } => {
                if !(0.001..=100.0).contains(weight)
                    || !(value.is_number() || value.is_boolean() || value.is_string())
                {
                    return Err(Error::Invalid(
                        "expected a scalar term and weight from 0.001 to 100".into(),
                    ));
                }
                Ok(Box::new(ConstScoreQuery::new(
                    self.condition(field, value)?,
                    *weight as f32,
                )))
            }
            Clause::Condition(name, value) => self.condition(name, value),
            Clause::Phrase(name, text) | Clause::Proximity(name, text, _) => {
                let (field, kind) = self.field(name)?;
                if text.is_empty()
                    || text.len() > 4096
                    || (!kind.is_text() && kind != FieldType::Keyword)
                {
                    return Err(Error::Invalid(
                        "phrase requires text or keyword and 1 to 4096 bytes".into(),
                    ));
                }
                let mut analyzer = self.engine.tokenizer_for_field(field)?;
                let mut stream = analyzer.token_stream(text);
                let mut terms = Vec::new();
                while stream.advance() {
                    if terms.len() >= 64 {
                        return Err(Error::Invalid("phrase exceeds 64 tokens".into()));
                    }
                    let token = stream.token();
                    terms.push((token.position, Term::from_field_text(field, &token.text)));
                }
                if let Clause::Proximity(_, _, slop) = clause {
                    return self.proximity_query(name, &terms, *slop, searcher, cancel);
                }
                match terms.as_slice() {
                    [] => Ok(Box::new(EmptyQuery)),
                    [(_, term)] => Ok(Box::new(TermQuery::new(
                        term.clone(),
                        IndexRecordOption::Basic,
                    ))),
                    _ => Ok(Box::new(PhraseQuery::new_with_offset(terms))),
                }
            }
            Clause::Prefix(name, pattern) | Clause::Wildcard(name, pattern) => {
                let (field, kind) = self.field(name)?;
                let wildcard = matches!(clause, Clause::Wildcard(..));
                if (!kind.is_text() && kind != FieldType::Keyword)
                    || pattern.is_empty()
                    || pattern.len() > 128
                {
                    return Err(Error::Invalid(
                        "prefix/wildcard requires text or keyword and 1 to 128 bytes".into(),
                    ));
                }
                if wildcard
                    && (pattern.starts_with(['*', '?'])
                        || pattern.contains('\\')
                        || pattern.matches(['*', '?']).count() > 3)
                {
                    return Err(Error::Invalid(
                        "expected a literal start, at most three wildcards and no escapes".into(),
                    ));
                }
                super::regexp::term_pattern(field, pattern, wildcard, searcher, cancel)
            }
        }
    }

    fn condition(&self, name: &str, value: &Value) -> Result<Box<dyn Query>> {
        // An exact child term in the root context cannot match a parent.
        // Validate the term without accidentally querying the private slots.
        if let Some(fields) = self.nested.get(name)
            && !value.is_array()
            && !value.is_object()
        {
            exact(fields[0], self.types[name], value)?;
            return Ok(Box::new(EmptyQuery));
        }
        let (field, kind) = if name == "_id" {
            (self.id, FieldType::Keyword)
        } else {
            self.field(name)?
        };
        filter(field, kind, value)
    }

    pub(super) fn boolean(
        &self,
        b: &Boolean,
        searcher: &Searcher,
        cancel: Cancellation<'_>,
    ) -> Result<BooleanQuery> {
        let all = b
            .must
            .iter()
            .chain(&b.filter)
            .chain(&b.should)
            .chain(&b.must_not);
        if all
            .clone()
            .filter(|c| matches!(c, Clause::Related { .. }))
            .count()
            > 1
        {
            return Err(Error::Invalid(
                "at most one relationship clause per query".into(),
            ));
        }
        if all
            .clone()
            .filter(|c| matches!(c, Clause::GeoDistance(_)))
            .count()
            > 1
        {
            return Err(Error::Invalid(
                "at most one geo_distance clause per query".into(),
            ));
        }
        if all
            .clone()
            .filter(|c| matches!(c, Clause::Proximity(..)))
            .count()
            > 1
        {
            return Err(Error::Invalid(
                "at most one positive slop clause per query".into(),
            ));
        }
        if all
            .clone()
            .filter(|c| matches!(c, Clause::Regexp(..)))
            .count()
            > 1
        {
            return Err(Error::Invalid("at most one regexp clause per query".into()));
        }
        if b.fuzzy_count() > 1 {
            return Err(Error::Invalid("at most one fuzzy clause per query".into()));
        }
        if b.autocomplete_count() > 1 {
            return Err(Error::Invalid(
                "at most one match_bool_prefix clause per query".into(),
            ));
        }
        if all.clone().count() > 32
            || all
                .clone()
                .filter(|c| {
                    matches!(
                        c,
                        Clause::Prefix(..)
                            | Clause::Wildcard(..)
                            | Clause::Regexp(..)
                            | Clause::MatchBoolPrefix { .. }
                    )
                })
                .count()
                > 4
        {
            return Err(Error::Invalid(
                "maximum 32 clauses including 4 patterns".into(),
            ));
        }
        let mut field_budget = 256;
        for clause in all {
            let count = match clause {
                Clause::Match(fields, _) => fields.len(),
                Clause::MatchMinimum(..)
                | Clause::MatchBoolPrefix { .. }
                | Clause::MatchOperator { .. }
                | Clause::MatchBm25 { .. } => 1,
                _ => continue,
            };
            if count == 0 || count > field_budget {
                return Err(Error::Invalid(
                    "expected 1 to 256 total match fields".into(),
                ));
            }
            field_budget -= count;
        }
        let required = b.must.is_empty() && b.filter.is_empty();
        let minimum = b
            .minimum_should_match
            .unwrap_or(0)
            .max(usize::from(required && !b.should.is_empty()));
        if required && b.should.is_empty() && b.must_not.is_empty() {
            return Ok(BooleanQuery::intersection(vec![Box::new(AllQuery)]));
        }
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if required && b.should.is_empty() {
            clauses.push((Occur::Must, Box::new(AllQuery)));
        }
        for item in &b.filter {
            clauses.push((
                Occur::Must,
                Box::new(ConstScoreQuery::new(
                    self.clause(item, searcher, cancel)?,
                    0.0,
                )),
            ));
        }
        for (occur, items) in [
            (Occur::Must, &b.must),
            (Occur::MustNot, &b.must_not),
            (Occur::Should, &b.should),
        ] {
            for item in items {
                clauses.push((occur, self.clause(item, searcher, cancel)?));
            }
        }
        // Validate every clause before rewriting an impossible disjunction.
        if minimum > b.should.len() {
            return Ok(BooleanQuery::intersection(vec![Box::new(EmptyQuery)]));
        }
        Ok(BooleanQuery::with_minimum_required_clauses(
            clauses, minimum,
        ))
    }

    fn compile_query(
        &self,
        request: &Search,
        searcher: &Searcher,
        cancel: Cancellation<'_>,
    ) -> Result<BooleanQuery> {
        if let Some(boolean) = &request.boolean {
            if !request.q.is_empty() || !request.fields.is_empty() || !request.filters.is_empty() {
                return Err(Error::Invalid(
                    "use either boolean or q/fields/filters".into(),
                ));
            }
            boolean.bounded()?;
            self.boolean(boolean, searcher, cancel)
        } else {
            let mut parts = vec![self.text_query(&request.q, &request.fields, None, true)?];
            for (name, value) in &request.filters {
                parts.push(Box::new(ConstScoreQuery::new(
                    self.condition(name, value)?,
                    0.0,
                )));
            }
            Ok(BooleanQuery::intersection(parts))
        }
    }

    /// Score one document using the query clauses only. The live ID lookup,
    /// document address, term statistics and score all belong to one snapshot.
    /// A zero score can be a valid match, for example for a filter-only query.
    pub fn explain(&self, id: &str, request: &Search) -> Result<Option<Explanation>> {
        let searcher = self.reader.searcher();
        let query = self.compile_query(request, &searcher, Cancellation::default())?;
        let Some(address) = self.address(&searcher, id)? else {
            return Ok(None);
        };
        let explanation = explain_match(&query, &searcher, address)?;
        Ok(Some(Explanation {
            matched: explanation.is_some(),
            explanation: explanation
                .unwrap_or_else(|| ScoreTree::new("Document does not match the query", 0.0)),
        }))
    }

    /// Compile the query clauses against the current snapshot and mapping
    /// without scoring or collecting a document.
    pub fn check_query(&self, request: &Search, cancelled: &dyn Fn() -> bool) -> Result<()> {
        let cancel = Cancellation(Some(cancelled));
        cancel.check()?;
        self.compile_query(request, &self.reader.searcher(), cancel)?;
        Ok(())
    }

    pub fn search(&self, request: &Search) -> Result<SearchResult> {
        self.run_search(request, Cancellation::default(), false)
    }

    /// Check for cancellation during scanning, hit loading and aggregation.
    /// No partial results are returned. Scorer setup, individual I/O and sort
    /// operations must complete before the next checkpoint can run.
    pub fn search_checked(
        &self,
        request: &Search,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<SearchResult> {
        self.run_search(request, Cancellation(Some(cancelled)), false)
    }

    /// HTTP-compatible long ordering, including single-key offset requests.
    /// Hit.sort retains the ID for internal tie-breaking. Existing embedded
    /// search methods preserve their original first-value offset sorting.
    pub fn search_with_long_keys(
        &self,
        request: &Search,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<SearchResult> {
        self.run_search(request, Cancellation(Some(cancelled)), true)
    }

    fn run_search(
        &self,
        request: &Search,
        cancel: Cancellation<'_>,
        long_keys: bool,
    ) -> Result<SearchResult> {
        cancel.check()?;
        if request.inner_hits.is_some() && request.collapse.is_none() {
            return Err(Error::Invalid("inner hits require collapse".into()));
        }
        if request.from.saturating_add(request.size) > 10_000
            || request.facets.len()
                + request.metrics.len()
                + request.filter_aggregations.len()
                + request.groups.len()
                > 16
        {
            return Err(Error::Invalid(
                "maximum result window 10000 and 16 aggregations".into(),
            ));
        }
        if let Some(group) = &request.nested_aggregation {
            group.validate(self, request)?;
        }
        if let Some(page) = &request.composite {
            page.validate(self, request)?;
        }
        let mut remaining = 16usize;
        for (name, filter) in &request.filter_aggregations {
            if request.metrics.contains_key(name) {
                return Err(Error::Invalid("duplicate aggregation name".into()));
            }
            remaining = remaining
                .checked_sub(filter.metrics.len())
                .ok_or_else(|| Error::Invalid("at most 16 child metrics across filters".into()))?;
        }
        let (mut filters, mut clauses) = (0, 0);
        for (name, group) in &request.groups {
            let asked = group.filters()?;
            (filters, clauses) = (filters + asked.0, clauses + asked.1);
            if filters > 16 || clauses > 64 {
                return Err(Error::Invalid(
                    "at most 16 filters and 64 clauses in all aggregations".into(),
                ));
            }
            if request.metrics.contains_key(name) || request.filter_aggregations.contains_key(name)
            {
                return Err(Error::Invalid("duplicate aggregation name".into()));
            }
            remaining = remaining
                .checked_sub(group.metrics.len())
                .ok_or_else(|| Error::Invalid("at most 16 child metrics in all buckets".into()))?;
        }
        if request.distinct_values && request.cardinality.is_none() {
            return Err(Error::Invalid(
                "distinct_values requires cardinality".into(),
            ));
        }
        if let Some(key) = &request.cardinality {
            if request.distinct_by.is_some() {
                return Err(Error::Invalid(
                    "choose either distinct_by or cardinality".into(),
                ));
            }
            if !matches!(self.field(key)?.1, FieldType::Keyword | FieldType::Long) {
                return Err(Error::Invalid(
                    "cardinality requires a keyword or long field".into(),
                ));
            }
        }
        for name in request.facets.iter().chain(&request.distinct_by) {
            if self.field(name)?.1.is_text() {
                return Err(Error::Invalid(format!(
                    "use a keyword field to aggregate {name}"
                )));
            }
        }
        let searcher = self.reader.searcher();
        let query = self.compile_query(request, &searcher, cancel)?;
        // Aggregations keep the query, hits also pass the later filter.
        let everything = match &request.post_filter {
            None => None,
            Some(filter) => {
                filter.bounded()?;
                if filter.fuzzy_count() + filter.autocomplete_count() > 0 {
                    return Err(Error::Invalid("post_filter requires exact clauses".into()));
                }
                Some(self.boolean(filter, &searcher, cancel)?)
            }
        };
        let (query, everything) = match everything {
            None => (query, None),
            Some(filter) => {
                let filter = ConstScoreQuery::new(Box::new(filter), 0.0);
                let both: Vec<Box<dyn Query>> = vec![Box::new(query.clone()), Box::new(filter)];
                (BooleanQuery::intersection(both), Some(query))
            }
        };
        let (total, hits) = if let Some(group) = &request.collapse {
            self.collapse_page(request, group, &searcher, &query, cancel)?
        } else if let Some(cursor) = &request.cursor {
            self.cursor_page(request, cursor, &searcher, &query, cancel)?
        } else if long_keys
            && let Some(sort) = &request.sort
            && self.field(&sort.field)?.1 == FieldType::Long
        {
            self.cursor_page(
                request,
                &super::Cursor::default(),
                &searcher,
                &query,
                cancel,
            )?
        } else {
            self.offset_page(request, &searcher, &query, cancel)?
        };
        let (facets, variant_facets, distinct_values, metrics) = match &everything {
            None => self.aggregate(request, &searcher, &query, Some(total), cancel)?,
            Some(query) => self.aggregate(request, &searcher, query, None, cancel)?,
        };
        cancel.check()?;
        Ok(SearchResult {
            hits,
            total,
            facets,
            variant_facets,
            distinct_values,
            metrics,
        })
    }

    fn offset_page(
        &self,
        request: &Search,
        searcher: &Searcher,
        query: &dyn Query,
        cancel: Cancellation<'_>,
    ) -> Result<(usize, Vec<super::Hit>)> {
        let top = TopDocs::with_limit(request.size.max(1)).and_offset(request.from);
        // Index merges may change document addresses. An external ID gives page boundaries
        // a stable tie breaker whenever scores or user-selected values are equal.
        let by_id = (SortByString::for_field("_id"), Order::Asc);
        let (total, addresses) = if let Some(sort) = &request.sort {
            let name = &sort.field;
            let order = if sort.desc { Order::Desc } else { Order::Asc };
            match self.field(name)?.1 {
                FieldType::Long => sorted(
                    cancel,
                    searcher,
                    query,
                    top.order_by((
                        (SortByStaticFastValue::<i64>::for_field(name), order),
                        by_id,
                    )),
                    |_| None,
                )?,
                FieldType::Double => sorted(
                    cancel,
                    searcher,
                    query,
                    top.order_by((
                        (SortByStaticFastValue::<f64>::for_field(name), order),
                        by_id,
                    )),
                    |(value, _)| Some(value.map_or(Value::Null, Value::from)),
                )?,
                FieldType::Date => sorted(
                    cancel,
                    searcher,
                    query,
                    top.order_by((
                        (
                            SortByStaticFastValue::<tantivy::DateTime>::for_field(name),
                            order,
                        ),
                        by_id,
                    )),
                    |(value, _)| {
                        Some(
                            value.map_or(Value::Null, |at| Value::from(at.into_timestamp_millis())),
                        )
                    },
                )?,
                FieldType::Keyword => sorted(
                    cancel,
                    searcher,
                    query,
                    top.order_by(((SortByString::for_field(name), order), by_id)),
                    |(value, _)| Some(value.map_or(Value::Null, Value::from)),
                )?,
                _ => return Err(Error::Invalid(format!("cannot sort by {name}"))),
            }
        } else {
            let collector = top.order_by(((SortBySimilarityScore, Order::Desc), by_id));
            let (total, docs) = cancel.collect(searcher, query, &(Count, collector))?;
            (
                total,
                docs.into_iter()
                    .map(|((score, _), addr)| (score, addr, None))
                    .collect(),
            )
        };
        let mut source_budget = 16 * 1024 * 1024;
        let hits = addresses
            .into_iter()
            .take(request.size)
            .map(|(score, addr, value)| {
                cancel.check()?;
                let mut hit = self.hit(searcher, addr, score, Some(&mut source_budget))?;
                hit.sort_value = value;
                Ok(hit)
            })
            .collect::<Result<_>>()?;
        Ok((total, hits))
    }

    fn aggregate(
        &self,
        request: &Search,
        searcher: &Searcher,
        query: &dyn Query,
        total: Option<usize>,
        cancel: Cancellation<'_>,
    ) -> Result<(
        FacetCounts,
        FacetCounts,
        DistinctValues,
        BTreeMap<String, Value>,
    )> {
        if request.facets.is_empty()
            && request.metrics.is_empty()
            && request.filter_aggregations.is_empty()
            && request.groups.is_empty()
            && request.composite.is_none()
            && request.nested_aggregation.is_none()
        {
            return Ok(Default::default());
        }
        // Count on the same reader generation as the hits. Bound the exact distinct set
        // before collecting document addresses, and never return sampled counts.
        let total = match total {
            Some(total) => total,
            None => cancel.collect(searcher, query, &Count)?,
        };
        if total > 100_000 {
            return Err(Error::Invalid(
                "narrow the query to 100000 matches for aggregations".into(),
            ));
        }
        let grouped = request.distinct_by.is_some() || request.cardinality.is_some();
        let mut variants = DistinctCounts::default();
        let mut groups = DistinctCounts::default();
        let mut listed = DistinctValues::new();
        let mut bytes_remaining = 64_000_000usize;
        let mut addresses: Vec<_> = cancel
            .collect(searcher, query, &DocSetCollector)?
            .into_iter()
            .collect();
        // Keep compressed document blocks hot while reading the matching variants.
        cancel.check()?;
        addresses.sort_unstable();
        cancel.check()?;
        if let Some(group) = &request.nested_aggregation {
            let result = group.collect(self, searcher, &addresses, &mut bytes_remaining, cancel)?;
            return Ok((
                BTreeMap::new(),
                BTreeMap::new(),
                BTreeMap::new(),
                BTreeMap::from([(group.name.clone(), result)]),
            ));
        }
        if let Some(page) = &request.composite {
            let result = page.collect(searcher, &addresses, &mut bytes_remaining, cancel)?;
            return Ok((
                BTreeMap::new(),
                BTreeMap::new(),
                BTreeMap::new(),
                BTreeMap::from([(page.name.clone(), result)]),
            ));
        }
        let mut metrics = self.metrics(
            &request.metrics,
            searcher,
            &addresses,
            &mut bytes_remaining,
            cancel,
        )?;
        for (name, filter) in &request.filter_aggregations {
            cancel.check()?;
            let result = self.filter_aggregation(
                filter,
                searcher,
                &addresses,
                &mut bytes_remaining,
                cancel,
            )?;
            metrics.insert(name.clone(), result);
        }
        for (name, group) in &request.groups {
            cancel.check()?;
            let result =
                self.group_aggregation(group, searcher, &addresses, &mut bytes_remaining, cancel)?;
            metrics.insert(name.clone(), result);
        }
        if request.facets.is_empty() {
            return Ok((BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), metrics));
        }
        let mut work = 0usize;
        for addr in addresses {
            cancel.check()?;
            let hit = self.hit(searcher, addr, 0.0, None)?;
            let mut fields = BTreeMap::<&str, Vec<&Value>>::new();
            self.mapped_values(&hit.source, |name, value, multi| {
                work += 1;
                if work.is_multiple_of(256) {
                    cancel.check()?;
                }
                if multi && request.distinct_by.as_deref() == Some(name) {
                    return Err(Error::Invalid(format!(
                        "{name} must contain one group key per hit"
                    )));
                }
                if request.facets.iter().any(|field| field == name)
                    || request.distinct_by.as_deref() == Some(name)
                    || request.cardinality.as_deref() == Some(name)
                {
                    fields.entry(name).or_default().push(value);
                }
                Ok(())
            })?;
            let values = |name: &str| fields.get(name).map(Vec::as_slice).unwrap_or_default();
            let group_scalar;
            let keys = if let Some(group) = &request.distinct_by {
                let value = values(group).first().copied().unwrap_or(&Value::Null);
                if !value.is_string() && !value.is_number() {
                    return Err(Error::Invalid(format!(
                        "{group} must contain one group key per hit"
                    )));
                }
                group_scalar = value.to_string();
                vec![Cow::Borrowed(group_scalar.as_str())]
            } else if let Some(group) = &request.cardinality {
                values(group)
                    .iter()
                    .filter_map(|value| match value.as_i64() {
                        Some(number) => Some(Cow::Owned(number.to_string())),
                        None => value.as_str().map(Cow::Borrowed),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            for field in &request.facets {
                for value in values(field) {
                    let scalar;
                    let label = if let Some(s) = value.as_str() {
                        s
                    } else {
                        scalar = value.to_string();
                        &scalar
                    };
                    let mut record = |counts: &mut DistinctCounts, key: &str| -> Result<()> {
                        work += 1;
                        if work.is_multiple_of(256) {
                            cancel.check()?;
                        }
                        // Bound the combined work even for two large arrays in a single document.
                        bytes_remaining = bytes_remaining
                            .checked_sub(128 + label.len() + key.len())
                            .ok_or_else(|| {
                                Error::Invalid("too many facet values, narrow the query".into())
                            })?;
                        counts.insert(field, label, key);
                        Ok(())
                    };
                    record(&mut variants, &hit.id)?;
                    for key in &keys {
                        record(&mut groups, key)?;
                        if request.distinct_values {
                            listed
                                .entry(field.clone())
                                .or_default()
                                .entry(label.to_owned())
                                .or_default()
                                .insert(key.to_string());
                        }
                    }
                }
            }
        }
        cancel.check()?;
        let mut raw = variants.counts();
        for field in &request.facets {
            raw.entry(field.clone()).or_default();
        }
        if !grouped {
            return Ok((raw, BTreeMap::new(), BTreeMap::new(), metrics));
        }
        let mut distinct = groups.counts();
        for (field, buckets) in &raw {
            let counts = distinct.entry(field.clone()).or_default();
            for label in buckets.keys() {
                work += 1;
                if work.is_multiple_of(256) {
                    cancel.check()?;
                }
                counts.entry(label.clone()).or_default();
            }
        }
        Ok((distinct, raw, listed, metrics))
    }
}

// Tantivy 0.26 BooleanWeight::explain calls every optional child. A phrase
// starting after this document would then seek backwards, which violates
// DocSet's precondition. Check each node first and only explain matching leaves.
fn explain_match(
    query: &dyn Query,
    searcher: &Searcher,
    address: DocAddress,
) -> Result<Option<ScoreTree>> {
    let reader = searcher.segment_reader(address.segment_ord);
    let weight = query.weight(EnableScoring::enabled_from_searcher(searcher))?;
    let mut scorer = weight.scorer(reader, 1.0)?;
    if scorer.doc() > address.doc_id || scorer.seek(address.doc_id) != address.doc_id {
        return Ok(None);
    }
    let score = scorer.score();
    drop(scorer);
    if let Some(boolean) = query.downcast_ref::<BooleanQuery>() {
        let mut tree = ScoreTree::new("Boolean query, sum of matching clauses", score);
        for (occur, child) in boolean.clauses() {
            if *occur != Occur::MustNot
                && let Some(detail) = explain_match(child.as_ref(), searcher, address)?
            {
                tree.add_detail(detail);
            }
        }
        Ok(Some(tree))
    } else if query.is::<tantivy::query::DisjunctionMaxQuery>() {
        // Explaining every expansion would seek backwards on later terms.
        Ok(Some(ScoreTree::new(
            "Best of several queries, plus the tie breaker times the others",
            score,
        )))
    } else if query.is::<BoostQuery>() && terms(query) != 1 {
        // The query inside is not accessible, and may be a Boolean one. The
        // weight of a field holds one term, which explains itself below.
        Ok(Some(ScoreTree::new("Score multiplied by a boost", score)))
    } else if query.is::<ConstScoreQuery>() {
        Ok(Some(ScoreTree::new("Constant score", score)))
    } else {
        Ok(Some(weight.explain(reader, address.doc_id)?))
    }
}

fn terms(query: &dyn Query) -> usize {
    let mut count = 0;
    query.query_terms(&mut |_, _| count += 1);
    count
}

/// A hit's score and address, with the value a sort ordered it by.
type Ranked = (f32, DocAddress, Option<Value>);

fn sorted<T>(
    cancel: Cancellation<'_>,
    searcher: &Searcher,
    query: &dyn Query,
    collector: impl Collector<Fruit = Vec<(T, DocAddress)>>,
    value: impl Fn(T) -> Option<Value>,
) -> Result<(usize, Vec<Ranked>)>
where
    T: Send + 'static,
{
    let (total, docs) = cancel.collect(searcher, query, &(Count, collector))?;
    Ok((
        total,
        docs.into_iter()
            .map(|(key, addr)| (0.0, addr, value(key)))
            .collect(),
    ))
}
