//! Single-reader field collapse. Validate every matching document even on
//! empty pages. Fetch stored sources only for the final page of group winners.
use super::{
    Error, FieldType, GroupMembers, Hit, Index, Result, Search,
    cancel::Cancellation,
    cursor::{ordered, retain},
};
use std::collections::{BinaryHeap, HashMap, hash_map::Entry};
use tantivy::{
    DocAddress, DocSet, Searcher, TERMINATED,
    query::{EnableScoring, Query},
};

const MAX_MATCHES: usize = 100_000;
const WORK: usize = 32 * 1024 * 1024;

fn charge(budget: &mut usize, bytes: usize) -> Result<()> {
    *budget = budget
        .checked_sub(bytes)
        .ok_or_else(|| Error::Invalid("collapse exceeds work budget, narrow the query".into()))?;
    Ok(())
}

impl Index {
    pub(super) fn collapse_page(
        &self,
        request: &Search,
        field: &str,
        searcher: &Searcher,
        query: &dyn Query,
        cancel: Cancellation<'_>,
    ) -> Result<(usize, Vec<Hit>)> {
        let window = request.from.saturating_add(request.size);
        let Some(sort) = &request.sort else {
            return Err(Error::Invalid(
                "collapse requires a long sort and ascending _id".into(),
            ));
        };
        if window > 1000
            || request
                .cursor
                .as_ref()
                .is_none_or(|cursor| cursor.after.is_some())
            || self.field(&sort.field)?.1 != FieldType::Long
            || self.field(field)?.1 != FieldType::Keyword
        {
            return Err(Error::Invalid("collapse requires keyword, long sort then ascending _id, from + size <= 1000 and no search_after".into()));
        }
        if request.uses_candidates()
            || request.distinct_by.is_some()
            || request.cardinality.is_some()
            || request.composite.is_some()
            || !request.metrics.is_empty()
            || !request.facets.is_empty()
            || !request.filter_aggregations.is_empty()
            || !request.groups.is_empty()
        {
            return Err(Error::Invalid(
                "collapse requires an exact query without aggregations".into(),
            ));
        }
        let limit = request.inner_hits.as_ref().map_or(0, |(_, n)| *n);
        if let Some((name, _)) = &request.inner_hits
            && (!(1..=10).contains(&limit)
                || !(1..=64).contains(&name.len())
                || request.size.saturating_mul(limit) > 1000)
        {
            return Err(Error::Invalid("inner hits require a name of 1-64 bytes, size 1-10 and at most 1000 returned members".into()));
        }
        let mut winners = HashMap::new();
        let mut total = 0usize;
        let mut work = WORK;
        let weight = query.weight(EnableScoring::disabled_from_searcher(searcher))?;
        for (segment, reader) in searcher.segment_readers().iter().enumerate() {
            cancel.check()?;
            if reader.num_docs() == 0 {
                continue;
            }
            let mut scorer = weight.scorer(reader, 1.0)?;
            let alive = reader.alive_bitset();
            let fast = reader.fast_fields();
            let ids = fast.str("_id")?.ok_or(Error::Corrupt)?;
            let groups = fast.str(field)?;
            let ranks = fast.column_opt::<i64>(&sort.field)?;
            while scorer.doc() != TERMINATED {
                cancel.check()?;
                let doc = scorer.doc();
                scorer.advance();
                if alive.is_some_and(|bits| !bits.is_alive(doc)) {
                    continue;
                }
                total += 1;
                if total > MAX_MATCHES {
                    return Err(Error::Invalid(
                        "collapse exceeds 100000 matching documents".into(),
                    ));
                }
                let mut group = None;
                if let Some(column) = &groups {
                    let mut ords = column.term_ords(doc);
                    if let Some(ord) = ords.next() {
                        if ords.next().is_some() {
                            return Err(Error::Invalid(
                                "collapse needs one keyword value per matching document".into(),
                            ));
                        }
                        let mut key = String::new();
                        if !column.ord_to_str(ord, &mut key)? {
                            return Err(Error::Corrupt);
                        }
                        group = Some(key);
                    }
                }
                let mut id = String::new();
                if !ids.ord_to_str(ids.ords().first(doc).ok_or(Error::Corrupt)?, &mut id)? {
                    return Err(Error::Corrupt);
                }
                charge(
                    &mut work,
                    128 + id.len() + group.as_ref().map_or(0, String::len),
                )?;
                let mut rank = i64::MAX;
                if let Some(column) = &ranks {
                    for (i, value) in column.values_for_doc(doc).enumerate() {
                        if i != 0 && i.is_multiple_of(256) {
                            cancel.check()?;
                        }
                        charge(&mut work, 8)?;
                        rank = rank.min(ordered(sort, value));
                    }
                }
                let candidate = (rank, id, DocAddress::new(segment as u32, doc));
                match winners.entry(group) {
                    Entry::Vacant(slot) => {
                        slot.insert((candidate, 1usize, Vec::new()));
                    }
                    Entry::Occupied(mut slot) => {
                        let (winner, count, others) = slot.get_mut();
                        *count += 1;
                        let mut loser = candidate;
                        if loser < *winner {
                            std::mem::swap(winner, &mut loser);
                        }
                        // A group retains at most nine additional sort keys, never sources.
                        if limit > 1 {
                            let key = (loser.0, loser.1);
                            let pos = others.partition_point(|item| item < &key);
                            if pos < limit - 1 {
                                if others.len() == limit - 1 {
                                    others.pop();
                                }
                                others.insert(pos, key);
                            }
                        }
                    }
                }
            }
        }
        let mut page = BinaryHeap::new();
        for (group, winner) in winners {
            cancel.check()?;
            retain(&mut page, (winner, group), window);
        }
        let mut hits = Vec::new();
        let mut remaining = 16 * 1024 * 1024;
        for (((key, id, address), count, others), group) in
            page.into_sorted_vec().into_iter().skip(request.from)
        {
            cancel.check()?;
            let mut hit =
                self.cursor_hit(searcher, address, ordered(sort, key), id, &mut remaining)?;
            if limit > 0 {
                let mut keys = Vec::with_capacity(1 + others.len());
                keys.push((ordered(sort, key), hit.id.clone()));
                keys.extend(others.into_iter().map(|(n, id)| (ordered(sort, n), id)));
                hit.members = Some(GroupMembers { total: count, keys });
            }
            hit.collapse_key = group;
            hits.push(hit);
        }
        Ok((total, hits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cursor, Sort};
    use serde_json::json;
    use std::cell::Cell;

    #[test]
    fn collapse_can_stop_during_scan_and_preserves_signed_extremes() {
        let mut remaining = WORK;
        charge(&mut remaining, WORK).unwrap();
        assert!(matches!(charge(&mut remaining, 1), Err(Error::Invalid(_))));
        let dir = tempfile::tempdir().unwrap();
        let index = Index::create(
            dir.path(),
            [
                ("g".into(), FieldType::Keyword),
                ("n".into(), FieldType::Long),
            ]
            .into(),
        )
        .unwrap();
        index
            .bulk(
                (0..32)
                    .map(|id| {
                        (
                            format!("{id:02}"),
                            Some(json!({"g":"x","n":[i64::MAX,i64::MIN]})),
                        )
                    })
                    .collect(),
            )
            .unwrap();
        let mut query = Search {
            collapse: Some("g".into()),
            cursor: Some(Cursor::default()),
            sort: Some(Sort {
                field: "n".into(),
                desc: false,
            }),
            ..Search::default()
        };
        let checks = Cell::new(0);
        let stopped = index.search_checked(&query, &|| {
            checks.set(checks.get() + 1);
            checks.get() > 10
        });
        assert!(matches!(stopped, Err(Error::Cancelled)));
        for (desc, expected) in [(true, i64::MAX), (false, i64::MIN)] {
            query.sort.as_mut().unwrap().desc = desc;
            let page = index.search(&query).unwrap();
            assert_eq!(page.total, 32);
            assert_eq!(page.hits.len(), 1);
            assert_eq!(page.hits[0].sort, Some((expected, "00".into())));
        }
        index.put("dup", json!({"g":["x","x"]})).unwrap();
        query.size = 0;
        assert!(matches!(index.search(&query), Err(Error::Invalid(_))));
    }
}
