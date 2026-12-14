//! Expand a bounded prefix range of the pinned term dictionary. A separate
//! prefix filter on documents would allow different terms to satisfy each test.
use super::{Boolean, Clause, Error, FieldType, Index, Result, Search, cancel::Cancellation};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tantivy::{
    Searcher, Term,
    query::{ConstScoreQuery, DisjunctionMaxQuery, EmptyQuery, Query, TermQuery},
    schema::IndexRecordOption,
};

const MAX_CHARS: usize = 64;
const VISITS: usize = 4096;
const BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Fuzzy {
    pub value: String,
    pub fuzziness: u8,
    pub prefix_length: usize,
    pub transpositions: bool,
    pub max_expansions: usize,
}

impl Fuzzy {
    pub fn validate(&self) -> Result<()> {
        let n = self.value.chars().count();
        if self.value.trim().is_empty()
            || self.value.len() > 128
            || n > MAX_CHARS
            || self.prefix_length > n
            || self.fuzziness > 2
            || !(1..=50).contains(&self.max_expansions)
        {
            return Err(Error::Invalid("invalid fuzzy term or limits".into()));
        }
        Ok(())
    }
}

impl Boolean {
    pub(super) fn fuzzy_count(&self) -> usize {
        self.must
            .iter()
            .chain(&self.filter)
            .chain(&self.should)
            .chain(&self.must_not)
            .filter(|item| matches!(item, Clause::Fuzzy(..)))
            .count()
    }
}

impl Search {
    /// A candidate query is never evidence of exact identifier verification.
    pub fn uses_fuzzy(&self) -> bool {
        self.boolean.as_ref().is_some_and(|b| b.fuzzy_count() != 0)
    }
}

// Banded optimal string alignment on Unicode scalar values. Only three rows
// are needed to allow adjacent transpositions without reusing an edit.
fn distance(query: &[char], term: &str, edits: u8, swaps: bool) -> Option<u8> {
    let limit = usize::from(edits);
    if query.len().abs_diff(term.chars().count()) > limit {
        return None;
    }
    const ROW: usize = MAX_CHARS + 1;
    let mut previous = [100u8; ROW];
    let mut older = previous;
    for (i, cost) in previous.iter_mut().take(query.len() + 1).enumerate() {
        *cost = i as u8;
    }
    let mut prior = None;
    for (index, ch) in term.chars().enumerate() {
        let i = index + 1;
        let mut current = [100u8; ROW];
        current[0] = i as u8;
        for j in i.saturating_sub(limit).max(1)..=query.len().min(i + limit) {
            current[j] = (previous[j] + 1)
                .min(current[j - 1] + 1)
                .min(previous[j - 1] + u8::from(query[j - 1] != ch));
            if swaps && j > 1 && query[j - 2] == ch && prior == Some(query[j - 1]) {
                current[j] = current[j].min(older[j - 2] + 1);
            }
        }
        older = previous;
        previous = current;
        prior = Some(ch);
    }
    let d = previous[query.len()];
    (d <= edits).then_some(d)
}

impl Index {
    pub(super) fn fuzzy_query(
        &self,
        name: &str,
        spec: &Fuzzy,
        searcher: &Searcher,
        cancel: Cancellation<'_>,
    ) -> Result<Box<dyn Query>> {
        spec.validate()?;
        let (field, kind) = self.field(name)?;
        if !matches!(kind, FieldType::Text | FieldType::Keyword) {
            return Err(Error::Invalid(
                "fuzzy requires a text or keyword field".into(),
            ));
        }
        let scored = |word: &str, d: u8| -> Box<dyn Query> {
            let term = TermQuery::new(Term::from_field_text(field, word), IndexRecordOption::Basic);
            Box::new(ConstScoreQuery::new(Box::new(term), f32::from(3 - d)))
        };
        if spec.fuzziness == 0 {
            return Ok(scored(&spec.value, 0));
        }
        let prefix: String = spec.value.chars().take(spec.prefix_length).collect();
        let suffix: Vec<_> = spec.value.chars().skip(spec.prefix_length).collect();
        let mut found = BTreeMap::new();
        let mut bytes = 0;
        let mut visits = 0usize;
        for reader in searcher.segment_readers() {
            cancel.check()?;
            let inverted = reader.inverted_index(field)?;
            let mut terms = inverted
                .terms()
                .range()
                .ge(prefix.as_bytes())
                .into_stream()?;
            while terms.advance() {
                let Some(tail) = terms.key().strip_prefix(prefix.as_bytes()) else {
                    break;
                };
                visits += 1;
                bytes += terms.key().len();
                if visits > VISITS || bytes > BYTES {
                    return Err(Error::Invalid(
                        "fuzzy dictionary budget exceeded, increase prefix_length".into(),
                    ));
                }
                if visits.is_multiple_of(64) {
                    cancel.check()?;
                }
                let tail = std::str::from_utf8(tail).map_err(|_| Error::Corrupt)?;
                if let Some(d) = distance(&suffix, tail, spec.fuzziness, spec.transpositions) {
                    found.insert(
                        std::str::from_utf8(terms.key())
                            .map_err(|_| Error::Corrupt)?
                            .to_owned(),
                        d,
                    );
                    if found.len() > spec.max_expansions {
                        return Err(Error::Invalid(
                            "fuzzy max_expansions exceeded, narrow the request".into(),
                        ));
                    }
                }
            }
        }
        if found.is_empty() {
            return Ok(Box::new(EmptyQuery));
        }
        Ok(Box::new(DisjunctionMaxQuery::new(
            found
                .into_iter()
                .map(|(word, d)| scored(&word, d))
                .collect(),
        )))
    }
}
