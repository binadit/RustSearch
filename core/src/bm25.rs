//! Optional BM25 leaf. Tantivy 0.26 fixes k1 and b in its native weight.
//! Keep postings, field lengths, corpus statistics and deletion masks native.
use serde::{Deserialize, Serialize};
use tantivy::{
    DocId, DocSet, Result, Score, SegmentReader, TantivyError, Term,
    fieldnorm::FieldNormReader,
    postings::{Postings, SegmentPostings},
    query::{
        EmptyScorer, EmptyWeight, EnableScoring, Explanation, Query, Scorer, TermQuery, Weight,
    },
    schema::IndexRecordOption,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bm25 {
    pub k1: f64,
    pub b: f64,
}

impl Bm25 {
    pub fn validate(self) -> super::Result<()> {
        if !(0.0..=10.0).contains(&self.k1) || !(0.0..=1.0).contains(&self.b) {
            return Err(super::Error::Invalid(
                "rustsearch_bm25 requires k1 from 0 to 10 and b from 0 to 1".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn term(self, term: Term) -> Box<dyn Query> {
        Box::new(TunedTerm { term, params: self })
    }
}

#[derive(Clone, Debug)]
struct TunedTerm {
    term: Term,
    params: Bm25,
}

impl Query for TunedTerm {
    fn query_terms<'a>(&'a self, visitor: &mut dyn FnMut(&'a Term, bool)) {
        visitor(&self.term, false);
    }

    fn weight(&self, scoring: EnableScoring<'_>) -> Result<Box<dyn Weight>> {
        let EnableScoring::Enabled {
            statistics_provider: stats,
            ..
        } = scoring
        else {
            return TermQuery::new(self.term.clone(), IndexRecordOption::WithFreqs).weight(scoring);
        };
        let df = stats.doc_freq(&self.term)?;
        if df == 0 {
            return Ok(Box::new(EmptyWeight));
        }
        // Like Tantivy, use max_doc alongside df and tokens, all including
        // deleted rows until merge. The collectors filter non-live hits.
        let n = stats.total_num_docs()?;
        let tokens = stats.total_num_tokens(self.term.field())?;
        if df > n || tokens == 0 {
            return Err(TantivyError::InvalidArgument(
                "inconsistent BM25 statistics".into(),
            ));
        }
        let idf = (1.0 + ((n - df) as Score + 0.5) / (df as Score + 0.5)).ln();
        Ok(Box::new(TunedWeight {
            term: self.term.clone(),
            similarity: Similarity {
                k1: self.params.k1 as Score,
                b: self.params.b as Score,
                idf,
                avgdl: tokens as Score / n as Score,
            },
        }))
    }
}

#[derive(Clone, Copy)]
struct Similarity {
    k1: Score,
    b: Score,
    idf: Score,
    avgdl: Score,
}

impl Similarity {
    fn score(self, tf: Score, dl: Score, boost: Score) -> Score {
        let norm = self.k1 * (1.0 - self.b + self.b * dl / self.avgdl);
        self.idf * (1.0 + self.k1) * boost * (tf / (tf + norm))
    }
}

struct TunedWeight {
    term: Term,
    similarity: Similarity,
}

impl TunedWeight {
    fn open(&self, reader: &SegmentReader, boost: Score) -> Result<Option<TunedScorer>> {
        let field = self.term.field();
        let Some(postings) = reader
            .inverted_index(field)?
            .read_postings(&self.term, IndexRecordOption::WithFreqs)?
        else {
            return Ok(None);
        };
        Ok(Some(TunedScorer {
            postings,
            norms: reader.get_fieldnorms_reader(field)?,
            similarity: self.similarity,
            boost,
        }))
    }
}

impl Weight for TunedWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> Result<Box<dyn Scorer>> {
        match self.open(reader, boost)? {
            Some(scorer) => Ok(Box::new(scorer)),
            None => Ok(Box::new(EmptyScorer)),
        }
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> Result<Explanation> {
        if doc < reader.max_doc()
            && !reader.is_deleted(doc)
            && let Some(mut scorer) = self.open(reader, 1.0)?
            && scorer.doc() <= doc
            && scorer.seek(doc) == doc
        {
            let mut why = Explanation::new("RustSearch BM25", scorer.score());
            why.add_const("k1", self.similarity.k1);
            why.add_const("b", self.similarity.b);
            why.add_const("idf", self.similarity.idf);
            why.add_const("tf", scorer.postings.term_freq() as Score);
            why.add_const("dl", scorer.norms.fieldnorm(doc) as Score);
            why.add_const("avgdl", self.similarity.avgdl);
            return Ok(why);
        }
        EmptyWeight.explain(reader, doc)
    }
}

struct TunedScorer {
    postings: SegmentPostings,
    norms: FieldNormReader,
    similarity: Similarity,
    boost: Score,
}

impl DocSet for TunedScorer {
    fn doc(&self) -> DocId {
        self.postings.doc()
    }
    fn advance(&mut self) -> DocId {
        self.postings.advance()
    }
    fn seek(&mut self, target: DocId) -> DocId {
        self.postings.seek(target)
    }
    fn size_hint(&self) -> u32 {
        self.postings.size_hint()
    }
}

impl Scorer for TunedScorer {
    fn score(&mut self) -> Score {
        self.similarity.score(
            self.postings.term_freq() as Score,
            self.norms.fieldnorm(self.doc()) as Score,
            self.boost,
        )
    }
}
