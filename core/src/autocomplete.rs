//! Analyzed Boolean autocomplete with a bounded expansion of the final token.
use super::{
    Boolean, Clause, Error, FieldType, Index, Result, Search, cancel::Cancellation,
    dictionary::visit_prefix,
};
use std::collections::BTreeSet;
use tantivy::{
    Searcher, Term,
    query::{BooleanQuery, ConstScoreQuery, EmptyQuery, Query, TermQuery, TermSetQuery},
    schema::IndexRecordOption,
};

impl Boolean {
    pub(super) fn autocomplete_count(&self) -> usize {
        self.must
            .iter()
            .chain(&self.filter)
            .chain(&self.should)
            .chain(&self.must_not)
            .filter(|item| matches!(item, Clause::MatchBoolPrefix { .. }))
            .count()
    }
}
impl Search {
    pub fn uses_candidates(&self) -> bool {
        self.uses_fuzzy()
            || self
                .boolean
                .as_ref()
                .is_some_and(|b| b.autocomplete_count() != 0)
    }
}

impl Index {
    pub(super) fn autocomplete_query(
        &self,
        name: &str,
        text: &str,
        all: bool,
        searcher: &Searcher,
        cancel: Cancellation<'_>,
    ) -> Result<Box<dyn Query>> {
        let (field, kind) = self.field(name)?;
        if !matches!(kind, FieldType::Text | FieldType::Keyword)
            || text.len() > 256
            || text.trim().is_empty()
        {
            return Err(Error::Invalid(
                "match_bool_prefix requires text or keyword and 1 to 256 bytes".into(),
            ));
        }
        // The default analyzer drops tokens of 40 bytes and above. Never
        // turn a previous token into the prefix or silently relax AND.
        if kind == FieldType::Text
            && text
                .split(|c: char| !c.is_alphanumeric())
                .any(|part| part.len() >= 40)
        {
            return Err(Error::Invalid(
                "autocomplete text token exceeds 39 bytes".into(),
            ));
        }
        let mut analyzer = self.engine.tokenizer_for_field(field)?;
        let mut stream = analyzer.token_stream(text);
        let mut clauses: Vec<Box<dyn Query>> = Vec::new();
        while stream.advance() {
            if clauses.len() >= 16 {
                return Err(Error::Invalid("autocomplete exceeds 16 tokens".into()));
            }
            let token = stream.token();
            // Trailing separators complete the last token. Use source byte
            // offsets since lowercase conversion may change encoded length.
            if token.offset_to != text.len() {
                clauses.push(Box::new(TermQuery::new(
                    Term::from_field_text(field, &token.text),
                    IndexRecordOption::WithFreqs,
                )));
                continue;
            }
            if token.text.chars().count() < 2 {
                return Err(Error::Invalid(
                    "autocomplete prefix requires at least two characters".into(),
                ));
            }
            let mut found = BTreeSet::new();
            visit_prefix(searcher, field, &token.text, cancel, |word, _| {
                found.insert(Term::from_field_text(field, word));
                if found.len() > 128 {
                    return Err(Error::Invalid(
                        "autocomplete exceeds 128 completions, use a longer prefix".into(),
                    ));
                }
                Ok(())
            })?;
            if found.is_empty() {
                clauses.push(Box::new(EmptyQuery));
            } else {
                clauses.push(Box::new(ConstScoreQuery::new(
                    Box::new(TermSetQuery::new(found)),
                    1.0,
                )));
            }
        }
        if clauses.is_empty() {
            return Ok(Box::new(EmptyQuery));
        }
        Ok(Box::new(if all {
            BooleanQuery::intersection(clauses)
        } else {
            BooleanQuery::union(clauses)
        }))
    }
}
