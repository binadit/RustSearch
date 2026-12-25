//! Measure how well searches find documents that a person rated. Every
//! request runs as an ordinary search that returns its first k hits.
use super::{ApiError, Catalog, Result, admission, invalid, parse_json, query, valid_name};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

const MAX_REQUESTS: usize = 32;
const MAX_RATINGS: usize = 1000;

#[derive(Debug, PartialEq)]
enum Kind {
    Precision { ignore_unlabeled: bool },
    Recall,
    ReciprocalRank,
    Dcg { normalize: bool },
}

struct Metric {
    kind: Kind,
    k: usize,
    /// The lowest rating that counts as relevant.
    relevant: u64,
}

impl Metric {
    fn parse(input: &Value) -> Result<Self> {
        let bad = || {
            invalid(
                "expected one metric: precision, recall, mean_reciprocal_rank or dcg with their options",
            )
        };
        let metric = input.as_object().filter(|m| m.len() == 1).ok_or_else(bad)?;
        let (name, options) = metric.iter().next().ok_or_else(bad)?;
        let allowed: &[&str] = match name.as_str() {
            "precision" => &["k", "relevant_rating_threshold", "ignore_unlabeled"],
            "recall" | "mean_reciprocal_rank" => &["k", "relevant_rating_threshold"],
            "dcg" => &["k", "normalize"],
            _ => return Err(bad()),
        };
        query::object(options, allowed)?;
        let flag = |key: &str| match options.get(key) {
            None => Ok(false),
            Some(value) => value.as_bool().ok_or_else(bad),
        };
        let number = |key: &str, default: u64| match options.get(key) {
            None => Ok(default),
            Some(value) => value.as_u64().ok_or_else(bad),
        };
        let k = number("k", 10)?;
        if !(1..=1000).contains(&k) {
            return Err(invalid("k must be 1 through 1000"));
        }
        Ok(Self {
            kind: match name.as_str() {
                "precision" => Kind::Precision {
                    ignore_unlabeled: flag("ignore_unlabeled")?,
                },
                "recall" => Kind::Recall,
                "mean_reciprocal_rank" => Kind::ReciprocalRank,
                _ => Kind::Dcg {
                    normalize: flag("normalize")?,
                },
            },
            k: k as usize,
            relevant: number("relevant_rating_threshold", 1)?,
        })
    }

    /// `found` holds the rating of each hit in rank order, `known` every
    /// rating of the request. Returns the score and what it was made of.
    fn score(&self, found: &[Option<u64>], known: &[u64]) -> (f64, Value) {
        let good = |rating: &u64| *rating >= self.relevant;
        let hits = found.iter().flatten().filter(|r| good(r)).count();
        let share = |part: usize, whole: usize| {
            if whole == 0 {
                0.0
            } else {
                part as f64 / whole as f64
            }
        };
        match self.kind {
            Kind::Precision { ignore_unlabeled } => {
                let seen = if ignore_unlabeled {
                    found.iter().flatten().count()
                } else {
                    found.len()
                };
                (
                    share(hits, seen),
                    json!({"precision":{"relevant_docs_retrieved":hits,"docs_retrieved":seen}}),
                )
            }
            Kind::Recall => {
                let all = known.iter().filter(|r| good(r)).count();
                (
                    share(hits, all),
                    json!({"recall":{"relevant_docs_retrieved":hits,"relevant_docs":all}}),
                )
            }
            Kind::ReciprocalRank => {
                let first = found.iter().position(|r| r.as_ref().is_some_and(good));
                (
                    first.map_or(0.0, |at| 1.0 / (at + 1) as f64),
                    json!({"mean_reciprocal_rank":{"first_relevant":first.map_or(-1, |at| at as i64 + 1)}}),
                )
            }
            Kind::Dcg { normalize } => {
                let gain = |ratings: &[Option<u64>]| -> f64 {
                    ratings
                        .iter()
                        .enumerate()
                        .filter_map(|(at, rating)| {
                            rating.map(|r| ((r as f64).exp2() - 1.0) / ((at + 2) as f64).log2())
                        })
                        .sum()
                };
                let dcg = gain(found);
                let unrated = found.iter().filter(|r| r.is_none()).count();
                if !normalize {
                    return (dcg, json!({"dcg":{"dcg":dcg,"unrated_docs":unrated}}));
                }
                let mut best = known.to_vec();
                best.sort_unstable_by(|a, b| b.cmp(a));
                best.truncate(found.len());
                let ideal = gain(&best.into_iter().map(Some).collect::<Vec<_>>());
                let normal = if ideal == 0.0 { 0.0 } else { dcg / ideal };
                (
                    normal,
                    json!({"dcg":{"dcg":dcg,"ideal_dcg":ideal,"normalized_dcg":normal,"unrated_docs":unrated}}),
                )
            }
        }
    }
}

struct Judged {
    id: String,
    search: rustsearch_core::Search,
    /// Index name, document ID and rating as given.
    ratings: Vec<(String, String, u64)>,
}

fn judged(input: &Value, k: usize) -> Result<Judged> {
    query::object(input, &["id", "request", "ratings"])?;
    let id = query::string(&input["id"])?.to_owned();
    if id.is_empty() || id.len() > 512 {
        return Err(invalid("expected a request id of 1 to 512 bytes"));
    }
    query::object(&input["request"], &["query"])?;
    let query = input["request"]
        .get("query")
        .ok_or_else(|| invalid("each request needs a query"))?;
    let (search, _) = query::parse(&json!({"query": query, "size": k}), false)?;
    let rows = input["ratings"]
        .as_array()
        .filter(|rows| rows.len() <= MAX_RATINGS)
        .ok_or_else(|| invalid("expected at most 1000 ratings per request"))?;
    let mut seen = HashSet::new();
    let mut ratings = Vec::with_capacity(rows.len());
    for row in rows {
        query::object(row, &["_index", "_id", "rating"])?;
        let (index, doc) = (query::string(&row["_index"])?, query::string(&row["_id"])?);
        // 2 to the power of a rating must stay a useful number.
        let rating = row["rating"]
            .as_u64()
            .filter(|rating| *rating <= 100)
            .ok_or_else(|| invalid("a rating is a whole number from 0 through 100"))?;
        if !seen.insert(doc) {
            return Err(invalid("a document is rated twice in one request"));
        }
        ratings.push((index.to_owned(), doc.to_owned(), rating));
    }
    Ok(Judged {
        id,
        search,
        ratings,
    })
}

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(name): Path<String>,
    RawQuery(options): RawQuery,
    bytes: Bytes,
) -> Result<Response> {
    if !valid_name(&name) || options.is_some_and(|options| !options.is_empty()) {
        return Err(invalid("expected one exact index and no options"));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, bytes.len() <= 65536).await?;
    super::worker(slot, move |cancelled| {
        let body = parse_json(&bytes)?;
        query::object(&body, &["requests", "metric"])?;
        let metric = Metric::parse(&body["metric"])?;
        let requests = body["requests"]
            .as_array()
            .filter(|requests| (1..=MAX_REQUESTS).contains(&requests.len()))
            .ok_or_else(|| invalid("expected 1 to 32 requests"))?
            .iter()
            .map(|request| judged(request, metric.k))
            .collect::<Result<Vec<_>>>()?;
        let ids: HashSet<_> = requests.iter().map(|request| &request.id).collect();
        if ids.len() != requests.len() {
            return Err(invalid("request ids must differ"));
        }
        let indexes = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let target = catalog.aliases.read()?.single(&name)?.cloned();
        let physical = target.as_deref().unwrap_or(&name);
        let entry = indexes.get(physical).ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                "index_not_found_exception",
                "unknown index".into(),
            )
        })?;
        // One reader for all requests, so that they judge the same state.
        let generation = entry.read()?;
        let (mut details, mut sum) = (Map::new(), 0.0);
        for request in &requests {
            if cancelled() {
                return Err(ApiError::internal());
            }
            // A rating for another index could never match and would lower
            // the score without a sign.
            if request.ratings.iter().any(|(index, ..)| index != physical) {
                return Err(invalid("a rating names another index than the one searched"));
            }
            let known: HashMap<&str, u64> = request
                .ratings
                .iter()
                .map(|(_, id, rating)| (id.as_str(), *rating))
                .collect();
            let result = generation
                .index
                .search_with_long_keys(&request.search, &cancelled)?;
            let found: Vec<_> = result
                .hits
                .iter()
                .map(|hit| known.get(hit.id.as_str()).copied())
                .collect();
            let all: Vec<_> = known.values().copied().collect();
            let (score, made_of) = metric.score(&found, &all);
            sum += score;
            let hits: Vec<_> = result
                .hits
                .iter()
                .zip(&found)
                .map(|(hit, rating)| {
                    json!({"hit":{"_index":physical,"_id":hit.id,"_score":hit.score},"rating":rating})
                })
                .collect();
            let unrated: Vec<_> = result
                .hits
                .iter()
                .zip(&found)
                .filter(|(_, rating)| rating.is_none())
                .map(|(hit, _)| json!({"_index":physical,"_id":hit.id}))
                .collect();
            details.insert(
                request.id.clone(),
                json!({"metric_score":score,"unrated_docs":unrated,"hits":hits,"metric_details":made_of}),
            );
        }
        let score = sum / requests.len() as f64;
        Ok(Json(json!({"metric_score":score,"details":details,"failures":{}})).into_response())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(metric: Value, found: &[Option<u64>], known: &[u64]) -> (f64, Value) {
        let metric = Metric::parse(&metric).ok().unwrap();
        metric.score(found, known)
    }

    #[test]
    fn scores_match_hand_computed_values() {
        let found = [None, Some(1), Some(0), Some(3)];
        let known = [1, 0, 3, 2];
        assert_eq!(score(json!({"precision":{}}), &found, &known).0, 0.5);
        let ignoring = json!({"precision":{"ignore_unlabeled":true}});
        assert_eq!(score(ignoring, &found, &known).0, 2.0 / 3.0);
        let strict = json!({"precision":{"relevant_rating_threshold":2}});
        assert_eq!(score(strict, &found, &known).0, 0.25);
        assert_eq!(score(json!({"recall":{}}), &found, &known).0, 2.0 / 3.0);
        let first = score(json!({"mean_reciprocal_rank":{}}), &found, &known);
        assert_eq!(
            first,
            (0.5, json!({"mean_reciprocal_rank":{"first_relevant":2}}))
        );
        // 1/log2(3) + 7/log2(5), and ideally 7 + 3/log2(3) + 1/2.
        let near = |a: f64, b: f64| (a - b).abs() < 1e-12;
        let dcg = 0.6309297535714575 + 3.0147359065137514;
        assert!(near(score(json!({"dcg":{}}), &found, &known).0, dcg));
        let normal = score(json!({"dcg":{"normalize":true}}), &found, &known).0;
        assert!(near(normal, dcg / (7.5 + 1.8927892607143724)), "{normal}");
    }

    #[test]
    fn nothing_found_or_rated_is_zero() {
        for metric in [
            json!({"precision":{}}),
            json!({"precision":{"ignore_unlabeled":true}}),
            json!({"recall":{}}),
            json!({"mean_reciprocal_rank":{}}),
            json!({"dcg":{}}),
            json!({"dcg":{"normalize":true}}),
        ] {
            assert_eq!(score(metric.clone(), &[], &[3]).0, 0.0, "{metric}");
            assert_eq!(score(metric.clone(), &[None], &[]).0, 0.0, "{metric}");
        }
        for bad in [
            json!({}),
            json!({"precision":{},"recall":{}}),
            json!({"precision":{"k":0}}),
            json!({"precision":{"k":1001}}),
            json!({"recall":{"ignore_unlabeled":true}}),
            json!({"dcg":{"relevant_rating_threshold":1}}),
            json!({"expected_reciprocal_rank":{"maximum_relevance":3}}),
            json!({"dcg":{"normalize":1}}),
        ] {
            assert!(Metric::parse(&bad).is_err(), "{bad}");
        }
    }
}
