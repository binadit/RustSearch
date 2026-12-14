//! Verify two-token proximity within individual source values. Tantivy 0.26
//! can reuse one position twice and allows a one-position gap between values.
use super::{Error, FieldType, Index, Result, cancel::Cancellation};
use tantivy::{
    Searcher, Term,
    collector::{Count, DocSetCollector},
    query::{BooleanQuery, ConstScoreQuery, EmptyQuery, Query, TermQuery, TermSetQuery},
    schema::IndexRecordOption,
};

impl Index {
    pub(crate) fn proximity_query(
        &self,
        name: &str,
        terms: &[(usize, Term)],
        slop: u8,
        searcher: &Searcher,
        cancel: Cancellation<'_>,
    ) -> Result<Box<dyn Query>> {
        let (field, kind) = self.field(name)?;
        let invalid = || Error::Invalid("slop 1..8 requires two consecutive text tokens".into());
        let [(first, a), (second, b)] = terms else {
            return Err(invalid());
        };
        if !(1..=8).contains(&slop) || kind != FieldType::Text || *second != first + 1 {
            return Err(invalid());
        }
        let query = |term: &Term| -> Box<dyn Query> {
            Box::new(TermQuery::new(term.clone(), IndexRecordOption::Basic))
        };
        let candidates = if a == b {
            query(a)
        } else {
            Box::new(BooleanQuery::intersection(vec![query(a), query(b)]))
        };
        if cancel.collect(searcher, candidates.as_ref(), &Count)? > 10_000 {
            return Err(Error::Invalid(
                "phrase exceeds 10000 candidate documents".into(),
            ));
        }
        let mut addresses: Vec<_> = cancel
            .collect(searcher, candidates.as_ref(), &DocSetCollector)?
            .into_iter()
            .collect();
        addresses.sort_unstable();
        let mut remaining = 16 * 1024 * 1024;
        let mut by_cost = vec![Vec::new(); usize::from(slop) + 1];
        let mut analyzer = self.engine.tokenizer_for_field(field)?;
        let a = a.value();
        let left = a.as_str().ok_or(Error::Corrupt)?;
        let b = b.value();
        let right = b.as_str().ok_or(Error::Corrupt)?;
        for addr in addresses {
            cancel.check()?;
            let hit = self
                .hit(searcher, addr, 0.0, Some(&mut remaining))
                .map_err(|e| match e {
                    Error::Invalid(_) => {
                        Error::Invalid("phrase exceeds 16 MiB of candidate sources".into())
                    }
                    other => other,
                })?;
            let mut best = usize::MAX;
            self.mapped_values(&hit.source, |key, value, _| {
                cancel.check()?;
                if key != name || best == 0 {
                    return Ok(());
                }
                let mut stream = analyzer.token_stream(value.as_str().ok_or(Error::Corrupt)?);
                let mut last_left = None;
                let mut last_right = None;
                while stream.advance() {
                    let token = stream.token();
                    let pos = token.position;
                    if pos.is_multiple_of(256) {
                        cancel.check()?;
                    }
                    // Only the nearest previous occurrence can improve either
                    // direction. Compare before updating, especially for "a a".
                    if token.text == right
                        && let Some(previous) = last_left
                    {
                        best = best.min(pos - previous - 1);
                    }
                    if token.text == left
                        && let Some(previous) = last_right
                    {
                        best = best.min(pos - previous + 1);
                    }
                    if best == 0 {
                        break;
                    }
                    if token.text == left {
                        last_left = Some(pos);
                    }
                    if token.text == right {
                        last_right = Some(pos);
                    }
                }
                Ok(())
            })?;
            if let Some(bucket) = by_cost.get_mut(best) {
                bucket.push(Term::from_field_text(self.id, &hit.id));
            }
        }
        let mut buckets: Vec<Box<dyn Query>> = Vec::new();
        for (cost, ids) in by_cost.into_iter().enumerate() {
            cancel.check()?;
            if !ids.is_empty() {
                buckets.push(Box::new(ConstScoreQuery::new(
                    Box::new(TermSetQuery::new(ids)),
                    1.0 / (cost + 1) as f32,
                )));
            }
        }
        if buckets.is_empty() {
            return Ok(Box::new(EmptyQuery));
        }
        Ok(Box::new(BooleanQuery::union(buckets)))
    }
}
