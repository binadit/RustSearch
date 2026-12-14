//! Expand only the requested prefix on the pinned search generation. Charge
//! repeated terms across segments, even if a later step deduplicates them.
use super::{Error, Result, cancel::Cancellation};
use tantivy::{InvertedIndexReader, Searcher, SegmentReader, postings::TermInfo, schema::Field};

pub(super) fn visit_prefix(
    searcher: &Searcher,
    field: Field,
    prefix: &str,
    cancel: Cancellation<'_>,
    mut visit: impl FnMut(&str, &str) -> Result<()>,
) -> Result<()> {
    visit_entries(searcher, field, prefix, cancel, |word, tail, _, _, _| {
        visit(word, tail)
    })
}

pub(super) fn visit_entries(
    searcher: &Searcher,
    field: Field,
    prefix: &str,
    cancel: Cancellation<'_>,
    mut visit: impl FnMut(&str, &str, &SegmentReader, &InvertedIndexReader, &TermInfo) -> Result<()>,
) -> Result<()> {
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
            if !terms.key().starts_with(prefix.as_bytes()) {
                break;
            }
            visits += 1;
            bytes += terms.key().len();
            if visits > 4096 {
                return Err(Error::Invalid(
                    "dictionary budget exceeded (4096 term visits), use a longer prefix".into(),
                ));
            }
            if bytes > 512 * 1024 {
                return Err(Error::Invalid(
                    "dictionary budget exceeded (512 KiB), use a longer prefix".into(),
                ));
            }
            if visits.is_multiple_of(64) {
                cancel.check()?;
            }
            let word = std::str::from_utf8(terms.key()).map_err(|_| Error::Corrupt)?;
            visit(
                word,
                &word[prefix.len()..],
                reader,
                &inverted,
                terms.value(),
            )?;
        }
    }
    Ok(())
}
