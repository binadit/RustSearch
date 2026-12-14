//! Single-word spelling candidates from the live documents of one reader.
//! Dictionary entries can outlive deleted documents. Count each posting once.
use super::{Error, Index, Result, analyze::Analyzer, cancel::Cancellation, dictionary, fuzzy};
use std::collections::BTreeMap;
use tantivy::{
    DocSet, InvertedIndexReader, SegmentReader, TERMINATED, Term, postings::TermInfo,
    schema::IndexRecordOption,
};

#[derive(serde::Serialize)]
pub struct Suggestion {
    pub text: String,
    pub offset: usize,
    pub length: usize,
    pub options: Vec<Candidate>,
}

#[derive(serde::Serialize)]
pub struct Candidate {
    pub text: String,
    pub freq: u64,
    pub score: f64,
}

fn live(
    reader: &SegmentReader,
    inverted: &InvertedIndexReader,
    info: &TermInfo,
    remaining: &mut usize,
    cancel: Cancellation<'_>,
    exists_only: bool,
) -> Result<u64> {
    let Some(alive) = reader.alive_bitset() else {
        return Ok(u64::from(info.doc_freq));
    };
    let mut docs = inverted.read_postings_from_terminfo(info, IndexRecordOption::Basic)?;
    let mut freq = 0;
    while docs.doc() != TERMINATED {
        if remaining.is_multiple_of(256) {
            cancel.check()?;
        }
        *remaining = remaining
            .checked_sub(1)
            .ok_or_else(|| Error::Invalid("suggest exceeds 100000 posting checks".into()))?;
        if alive.is_alive(docs.doc()) {
            freq += 1;
            if exists_only {
                break;
            }
        }
        docs.advance();
    }
    Ok(freq)
}

impl Index {
    pub fn suggest_term(
        &self,
        field: &str,
        text: &str,
        size: usize,
        max_edits: u8,
        prefix_length: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Suggestion> {
        let cancel = Cancellation(Some(cancelled));
        cancel.check()?;
        let (key, kind) = self.field(field)?;
        if !kind.is_text()
            || text.is_empty()
            || text.len() >= 40
            || !text.chars().all(char::is_alphanumeric)
            || !(1..=10).contains(&size)
            || !(1..=2).contains(&max_edits)
            || !(1..=8).contains(&prefix_length)
        {
            return Err(Error::Invalid(
                "invalid suggestion field, word or limits".into(),
            ));
        }
        let mut tokens = self.analyze(Analyzer::Field(field), text)?.tokens;
        if tokens.len() != 1 {
            return Err(Error::Invalid("expected a single analyzed token".into()));
        }
        let token = tokens.pop().ok_or(Error::Corrupt)?;
        let word: Vec<char> = token.token.chars().collect();
        if word.len() > fuzzy::MAX_CHARS || word.len() < prefix_length {
            return Err(Error::Invalid(
                "invalid suggestion token length or prefix".into(),
            ));
        }
        let mut result = Suggestion {
            text: token.token,
            offset: token.start_offset,
            length: token.end_offset - token.start_offset,
            options: Vec::new(),
        };
        if word.len() < 4 {
            return Ok(result);
        }
        let reader = self.reader.searcher();
        let mut remaining = 100_000;
        let exact = Term::from_field_text(key, &result.text);
        for segment in reader.segment_readers() {
            cancel.check()?;
            let inverted = segment.inverted_index(key)?;
            if let Some(info) = inverted.get_term_info(&exact)?
                && live(segment, &inverted, &info, &mut remaining, cancel, true)? != 0
            {
                return Ok(result);
            }
        }
        let prefix: String = word[..prefix_length].iter().collect();
        let mut found = BTreeMap::new();
        dictionary::visit_entries(
            &reader,
            key,
            &prefix,
            cancel,
            |name, tail, segment, inverted, info| {
                let Some(d) = fuzzy::distance(&word[prefix_length..], tail, max_edits, true) else {
                    return Ok(());
                };
                // Score edits relative to the shorter word, including the prefix.
                let n = word.len().min(name.chars().count());
                if d == 0 || usize::from(d) * 2 > n {
                    return Ok(());
                }
                let freq = live(segment, inverted, info, &mut remaining, cancel, false)?;
                if freq > 0 {
                    let (_, total) = found
                        .entry(name.to_owned())
                        .or_insert((1. - f64::from(d) / n as f64, 0u64));
                    *total += freq;
                    if found.len() > 128 {
                        return Err(Error::Invalid(
                            "suggest exceeds 128 candidates, use a longer prefix".into(),
                        ));
                    }
                }
                Ok(())
            },
        )?;
        cancel.check()?;
        result.options = found
            .into_iter()
            .map(|(text, (score, freq))| Candidate { text, score, freq })
            .collect();
        result.options.sort_unstable_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(b.freq.cmp(&a.freq))
                .then(a.text.cmp(&b.text))
        });
        result.options.truncate(size);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FieldType;
    use serde_json::json;

    #[test]
    fn deleted_and_live_postings_share_a_single_budget() {
        let dir = tempfile::tempdir().unwrap();
        let idx = Index::create(dir.path(), [("label".into(), FieldType::Text)].into()).unwrap();
        idx.bulk(
            (0..4)
                .map(|id| (id.to_string(), Some(json!({"label":"coffee coffee"}))))
                .collect(),
        )
        .unwrap();
        idx.delete("1").unwrap();
        let reader = idx.reader.searcher();
        let segment = reader.segment_reader(0);
        let field = idx.field("label").unwrap().0;
        let inverted = segment.inverted_index(field).unwrap();
        let info = inverted
            .get_term_info(&Term::from_field_text(field, "coffee"))
            .unwrap()
            .unwrap();
        let mut budget = 4;
        assert_eq!(
            live(
                segment,
                &inverted,
                &info,
                &mut budget,
                Cancellation::default(),
                false
            )
            .unwrap(),
            3
        );
        assert_eq!(budget, 0);
        assert!(matches!(
            live(
                segment,
                &inverted,
                &info,
                &mut budget,
                Cancellation::default(),
                true
            ),
            Err(Error::Invalid(_))
        ));
    }
}
