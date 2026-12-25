//! The indexed terms of one document with frequencies, positions and the
//! statistics of the field. Nothing is stored for this: the terms come from
//! the source with the analyzer that indexed it.
use super::{Error, FieldType, Index, Result, analyze::Analyzer};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use tantivy::{
    DocSet, TERMINATED, Term,
    postings::Postings,
    schema::{Field, IndexRecordOption},
};

/// Which parts of the answer to compute.
#[derive(Debug, Clone, Copy)]
pub struct TermVectorOptions {
    pub positions: bool,
    pub offsets: bool,
    pub field_statistics: bool,
    pub term_statistics: bool,
}

/// Counts of all segments. Deleted documents count until a merge.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct FieldStatistics {
    pub sum_doc_freq: u64,
    pub doc_count: u64,
    pub sum_ttf: u64,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Place {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_offset: Option<usize>,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct TermEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_freq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttf: Option<u64>,
    pub term_freq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Vec<Place>>,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct TermVector {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_statistics: Option<FieldStatistics>,
    pub terms: BTreeMap<String, TermEntry>,
}

impl Index {
    /// Fields that are absent, or neither text nor keyword, are left out.
    pub fn term_vectors(
        &self,
        source: &Value,
        fields: &[String],
        options: TermVectorOptions,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<BTreeMap<String, TermVector>> {
        let mut texts: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        self.mapped_values(source, |name, value, _| {
            let kind = self.types.get(name).ok_or(Error::Corrupt)?;
            if fields.iter().any(|field| field == name)
                && (kind.is_text() || *kind == FieldType::Keyword)
            {
                let text = value
                    .as_str()
                    .ok_or_else(|| Error::Invalid(format!("expected text for {name}")))?;
                texts.entry(name).or_default().push(text);
            }
            Ok(())
        })?;
        let mut vectors = BTreeMap::new();
        for (name, values) in texts {
            // Values of a list have no common text that offsets could refer to.
            let placed = (options.positions || options.offsets) && values.len() == 1;
            let mut vector = TermVector::default();
            for text in values {
                for token in self.analyze(Analyzer::Field(name), text)?.tokens {
                    let entry = vector.terms.entry(token.token).or_default();
                    entry.term_freq += 1;
                    if placed {
                        entry.tokens.get_or_insert_default().push(Place {
                            position: options.positions.then_some(token.position),
                            start_offset: options.offsets.then_some(token.start_offset),
                            end_offset: options.offsets.then_some(token.end_offset),
                        });
                    }
                }
            }
            let (field, kind) = self.field(name)?;
            if options.field_statistics {
                vector.field_statistics = Some(self.field_statistics(field, cancelled)?);
            }
            if options.term_statistics {
                for (text, entry) in &mut vector.terms {
                    let term = Term::from_field_text(field, text);
                    let (documents, all) =
                        self.term_statistics(&term, kind == FieldType::Keyword, cancelled)?;
                    entry.doc_freq = Some(documents);
                    entry.ttf = Some(all);
                }
            }
            vectors.insert(name.to_owned(), vector);
        }
        Ok(vectors)
    }

    /// Walks the term dictionary and the field lengths once.
    fn field_statistics(
        &self,
        field: Field,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<FieldStatistics> {
        let mut sum = FieldStatistics::default();
        for segment in self.reader.searcher().segment_readers() {
            let inverted = segment.inverted_index(field)?;
            sum.sum_ttf += inverted.total_num_tokens();
            let mut terms = inverted.terms().stream()?;
            let mut seen = 0_u32;
            while terms.advance() {
                sum.sum_doc_freq += u64::from(terms.value().doc_freq);
                seen = seen.wrapping_add(1);
                if seen.is_multiple_of(4096) && cancelled() {
                    return Err(Error::Cancelled);
                }
            }
            let lengths = segment.get_fieldnorms_reader(field)?;
            sum.doc_count += (0..segment.max_doc())
                .filter(|doc| lengths.fieldnorm_id(*doc) > 0)
                .count() as u64;
        }
        Ok(sum)
    }

    /// Documents that hold a term, and how often all of them do together.
    fn term_statistics(
        &self,
        term: &Term,
        keyword: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(u64, u64)> {
        let (mut documents, mut all) = (0, 0);
        for segment in self.reader.searcher().segment_readers() {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let inverted = segment.inverted_index(term.field())?;
            let Some(info) = inverted.get_term_info(term)? else {
                continue;
            };
            documents += u64::from(info.doc_freq);
            if keyword {
                // A keyword is indexed without a frequency: one per document.
                all += u64::from(info.doc_freq);
                continue;
            }
            let mut postings =
                inverted.read_postings_from_terminfo(&info, IndexRecordOption::WithFreqs)?;
            let mut seen = 0_u32;
            while postings.doc() != TERMINATED {
                all += u64::from(postings.term_freq());
                postings.advance();
                seen = seen.wrapping_add(1);
                if seen.is_multiple_of(4096) && cancelled() {
                    return Err(Error::Cancelled);
                }
            }
        }
        Ok((documents, all))
    }
}
