//! Count matching parents' individual nested objects on the pinned searcher.
use super::{BTreeMap, Error, FieldType, Index, Result, Search, Value, cancel::Cancellation};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tantivy::{DocAddress, Searcher};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NestedAggregation {
    pub name: String,
    pub path: String,
    pub terms: Option<NestedTerms>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NestedTerms {
    pub name: String,
    pub field: String,
    pub size: usize,
}

impl NestedAggregation {
    pub(super) fn validate(&self, index: &Index, request: &Search) -> Result<()> {
        if request.uses_candidates()
            || request.distinct_by.is_some()
            || request.cardinality.is_some()
            || request.composite.is_some()
            || request.collapse.is_some()
            || !request.metrics.is_empty()
            || !request.facets.is_empty()
            || !request.filter_aggregations.is_empty()
            || !request.groups.is_empty()
        {
            return Err(Error::Invalid(
                "nested needs one standalone aggregation and an exact query".into(),
            ));
        }
        if self.name.trim().is_empty()
            || self.name.len() > 128 + "nested#".len()
            || index.types.get(&self.path) != Some(&FieldType::Nested)
        {
            return Err(Error::Invalid(
                "expected a named aggregation on a nested path".into(),
            ));
        }
        if let Some(terms) = &self.terms
            && (terms.name.trim().is_empty()
                || terms.name == "doc_count"
                || terms.name.len() > 128 + "sterms#".len()
                || !(1..=1000).contains(&terms.size)
                || !terms
                    .field
                    .split_once('.')
                    .is_some_and(|(path, _)| path == self.path)
                || index.types.get(&terms.field) != Some(&FieldType::Keyword))
        {
            return Err(Error::Invalid(
                "nested terms require a direct keyword child and size 1 to 1000".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn collect(
        &self,
        index: &Index,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<Value> {
        let mut children = 0u64;
        let mut counts = BTreeMap::<String, (u64, u64)>::new();
        let mut sources = 16 * 1024 * 1024;
        let field = self
            .terms
            .as_ref()
            .and_then(|terms| terms.field.split_once('.').map(|(_, key)| key));
        for &addr in addresses {
            cancel.check()?;
            let hit = index.hit(searcher, addr, 0.0, Some(&mut sources))?;
            let Some(path) = hit.source.get(&self.path) else {
                continue;
            };
            for child in super::nested::values(path) {
                cancel.check()?;
                if child.is_null() {
                    continue;
                }
                let object = child.as_object().ok_or(Error::Corrupt)?;
                children += 1;
                if children > 100_000 {
                    return Err(Error::Invalid(
                        "narrow the query to 100000 nested objects".into(),
                    ));
                }
                let Some(values) = field.and_then(|key| object.get(key)) else {
                    continue;
                };
                for value in super::nested::values(values) {
                    cancel.check()?;
                    if value.is_null() {
                        continue;
                    }
                    let key = value.as_str().ok_or(Error::Corrupt)?;
                    *remaining = remaining.checked_sub(128 + key.len()).ok_or_else(|| {
                        Error::Invalid("nested terms exceed aggregation budget".into())
                    })?;
                    // Each child is visited contiguously, so even non-adjacent
                    // duplicates need only a last-seen child number per key.
                    if let Some((count, last)) = counts.get_mut(key) {
                        if *last != children {
                            *count += 1;
                            *last = children;
                        }
                    } else {
                        if counts.len() >= 10_000 {
                            return Err(Error::Invalid(
                                "at most 10000 distinct nested terms".into(),
                            ));
                        }
                        counts.insert(key.to_owned(), (1, children));
                    }
                }
            }
        }
        let mut result = json!({"doc_count":children});
        if let Some(terms) = &self.terms {
            cancel.check()?;
            let mut rows: Vec<_> = counts
                .into_iter()
                .map(|(key, (count, _))| (key, count))
                .collect();
            // The input is already key-sorted. Stable ordering breaks ties by key.
            rows.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
            let mut buckets = Vec::new();
            let mut other = 0;
            for (key, count) in rows {
                cancel.check()?;
                if buckets.len() < terms.size {
                    buckets.push(json!({"key":key,"doc_count":count}));
                } else {
                    other += count;
                }
            }
            result[&terms.name] = json!({"buckets":buckets,"sum_other_doc_count":other,"doc_count_error_upper_bound":0});
        }
        cancel.check()?;
        Ok(result)
    }
}

#[test]
fn duplicates_are_charged_and_cancellation_interrupts_the_child_scan() {
    use std::cell::Cell;
    let temp = tempfile::tempdir().unwrap();
    let index = Index::create(
        temp.path(),
        [
            ("v".into(), FieldType::Nested),
            ("v.k".into(), FieldType::Keyword),
        ]
        .into(),
    )
    .unwrap();
    index
        .put("id", json!({"v":[{"k":["a","z","a"]},{"k":"a"}]}))
        .unwrap();
    let agg = NestedAggregation {
        name: "items".into(),
        path: "v".into(),
        terms: Some(NestedTerms {
            name: "keys".into(),
            field: "v.k".into(),
            size: 1,
        }),
    };
    let reader = index.reader.searcher();
    let addresses = [DocAddress::new(0, 0)];
    let run = |budget: &mut usize, cancel| agg.collect(&index, &reader, &addresses, budget, cancel);
    let mut budget = 4 * 129;
    let result = run(&mut budget, Cancellation(None)).unwrap();
    assert_eq!(budget, 0);
    assert_eq!(
        result["keys"]["buckets"],
        json!([{"key":"a","doc_count":2}])
    );
    assert!(matches!(
        run(&mut (4 * 129 - 1), Cancellation(None)),
        Err(Error::Invalid(_))
    ));
    let counter = Cell::new(0);
    let stop = || {
        counter.set(counter.get() + 1);
        counter.get() == 4
    };
    let mut budget = 4 * 129;
    assert!(matches!(
        run(&mut budget, Cancellation(Some(&stop))),
        Err(Error::Cancelled)
    ));
    assert_eq!(budget, 3 * 129);
}
