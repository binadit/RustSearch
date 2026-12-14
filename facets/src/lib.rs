//! Count a document once per distinct field/value pair, even across many passages.
use std::collections::{BTreeMap, HashSet};

#[derive(Default)]
pub struct DistinctCounts {
    buckets: BTreeMap<String, BTreeMap<String, HashSet<String>>>,
}

impl DistinctCounts {
    pub fn insert(&mut self, field: &str, value: &str, id: &str) {
        self.buckets
            .entry(field.to_owned())
            .or_default()
            .entry(value.to_owned())
            .or_default()
            .insert(id.to_owned());
    }

    pub fn counts(&self) -> BTreeMap<String, BTreeMap<String, u64>> {
        self.buckets
            .iter()
            .map(|(field, values)| {
                let counts = values
                    .iter()
                    .map(|(value, ids)| (value.clone(), ids.len() as u64))
                    .collect();
                (field.clone(), counts)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_unique_documents_within_each_bucket() {
        let mut counts = DistinctCounts::default();
        for id in ["a", "a", "b"] {
            counts.insert("category", "one", id);
        }
        counts.insert("category", "two", "a");
        counts.insert("brand", "one", "a");
        let result = counts.counts();
        assert_eq!(result["category"]["one"], 2);
        assert_eq!(result["category"]["two"], 1);
        assert_eq!(result["brand"]["one"], 1);
    }
}
