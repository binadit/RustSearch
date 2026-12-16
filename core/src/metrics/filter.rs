//! Single-bucket keyword filters over the already matched, live document set.
use super::{
    BTreeMap, Cancellation, Deserialize, DocAddress, Error, FieldType, Index, Metric, MetricKind,
    Result, Searcher, Serialize, Value, json,
};
use tantivy::{
    Term,
    query::{EnableScoring, Query, TermQuery},
    schema::IndexRecordOption,
};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilterAggregation {
    pub field: String,
    pub value: String,
    #[serde(default)]
    pub metrics: BTreeMap<String, Metric>,
}

impl Index {
    pub(crate) fn filter_aggregation(
        &self,
        filter: &FilterAggregation,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<Value> {
        let (field, kind) = self.field(&filter.field)?;
        if kind != FieldType::Keyword
            || filter.value.is_empty()
            || filter.value.len() > crate::mapping::MAX_KEYWORD_BYTES
        {
            return Err(Error::Invalid(
                "filter requires one keyword term of 1 to 8192 bytes".into(),
            ));
        }
        for (name, metric) in &filter.metrics {
            if name.trim().is_empty()
                || name == "doc_count"
                || matches!(
                    metric.kind,
                    MetricKind::DateHistogram { .. }
                        | MetricKind::DateHistogramOffset { .. }
                        | MetricKind::DateHistogramNamedDay { .. }
                        | MetricKind::Histogram { .. }
                )
            {
                return Err(Error::Invalid(
                    "expected a named numeric child metric".into(),
                ));
            }
        }
        let query = TermQuery::new(
            Term::from_field_text(field, &filter.value),
            IndexRecordOption::Basic,
        );
        let weight = query.weight(EnableScoring::disabled_from_searcher(searcher))?;
        let mut count = 0;
        let mut selected = if filter.metrics.is_empty() {
            Vec::new()
        } else {
            *remaining = remaining
                .checked_sub(std::mem::size_of_val(addresses))
                .ok_or_else(|| Error::Invalid("filter work exceeds aggregation budget".into()))?;
            Vec::with_capacity(addresses.len())
        };
        // One monotonic walk per segment. Seeking only to outer matches avoids
        // collecting an unbounded global set for a common keyword.
        for docs in addresses.chunk_by(|a, b| a.segment_ord == b.segment_ord) {
            cancel.check()?;
            let mut scorer = weight.scorer(searcher.segment_reader(docs[0].segment_ord), 1.0)?;
            for (i, &doc) in docs.iter().enumerate() {
                if i.is_multiple_of(256) {
                    cancel.check()?;
                }
                if scorer.doc() < doc.doc_id {
                    scorer.seek(doc.doc_id);
                }
                if scorer.doc() == doc.doc_id {
                    count += 1;
                    if !filter.metrics.is_empty() {
                        selected.push(doc);
                    }
                }
            }
        }
        let children = self.metrics(&filter.metrics, searcher, &selected, remaining, cancel)?;
        let mut result = json!({"doc_count":count});
        for (key, value) in children {
            result[key] = value;
        }
        Ok(result)
    }
}
