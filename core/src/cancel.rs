//! Cooperative cancellation for an active scan. Tantivy's for_each callback
//! cannot stop iteration. Use its scorer and existing segment collectors so
//! stopping also releases the searcher, without manufacturing partial counts.
use super::{Error, Result};
use tantivy::{
    COLLECT_BLOCK_BUFFER_LEN, Searcher, TERMINATED,
    collector::{Collector, SegmentCollector},
    query::{EnableScoring, Query},
};

#[derive(Clone, Copy, Default)]
pub(super) struct Cancellation<'a>(pub Option<&'a dyn Fn() -> bool>);

impl Cancellation<'_> {
    pub fn check(self) -> Result<()> {
        if self.0.is_some_and(|cancelled| cancelled()) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub fn collect<C: Collector>(
        self,
        searcher: &Searcher,
        query: &dyn Query,
        collector: &C,
    ) -> Result<C::Fruit> {
        if self.0.is_none() {
            return Ok(searcher.search(query, collector)?);
        }
        self.check()?;
        let scoring = collector.requires_scoring();
        let enabled = if scoring {
            EnableScoring::enabled_from_searcher(searcher)
        } else {
            EnableScoring::disabled_from_searcher(searcher)
        };
        let weight = query.weight(enabled)?;
        collector.check_schema(searcher.schema())?;
        let mut fruits = Vec::with_capacity(searcher.segment_readers().len());
        for (ord, reader) in searcher.segment_readers().iter().enumerate() {
            self.check()?;
            let mut segment = collector.for_segment(ord as u32, reader)?;
            let mut scorer = weight.scorer(reader, 1.0)?;
            let alive = reader.alive_bitset();
            if scoring {
                let mut scanned = 0usize;
                let mut doc = scorer.doc();
                while doc != TERMINATED {
                    if scanned.is_multiple_of(256) {
                        self.check()?;
                    }
                    if alive.is_none_or(|bits| bits.is_alive(doc)) {
                        segment.collect(doc, scorer.score());
                    }
                    scanned += 1;
                    doc = scorer.advance();
                }
            } else {
                let mut block = [0; COLLECT_BLOCK_BUFFER_LEN];
                loop {
                    self.check()?;
                    let n = scorer.fill_buffer(&mut block);
                    let docs = &block[..n];
                    if let Some(bits) = alive {
                        for &doc in docs {
                            if bits.is_alive(doc) {
                                segment.collect(doc, 0.0);
                            }
                        }
                    } else {
                        segment.collect_block(docs);
                    }
                    if n < block.len() {
                        break;
                    }
                }
            }
            self.check()?;
            fruits.push(segment.harvest());
        }
        self.check()?;
        Ok(collector.merge_fruits(fruits)?)
    }
}
