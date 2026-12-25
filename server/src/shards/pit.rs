//! A point in time over all shards. Every shard freezes its own view on one
//! member. The router keeps nothing: the ID it hands out names, per shard,
//! the member and the ID that member gave.
use super::{
    Incoming, Lost, Plan, Reply, index_name, invalid, lost, merge_hits, object, order, parsed,
    refuse, uniform,
};
use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Instant};

const PREFIX: &str = "rsp1";

/// One view on one member of a shard.
#[derive(Clone, Debug, PartialEq)]
struct Part {
    member: usize,
    id: String,
}

fn join(parts: &[Part]) -> String {
    parts.iter().fold(PREFIX.to_owned(), |mut out, part| {
        out.push_str(&format!(".{}:{}", part.member, part.id));
        out
    })
}

/// Read an ID back. `members` holds the number of members per shard. The
/// caller can send anything, but only members of the route file are asked.
fn split(id: &str, members: &[usize]) -> Option<Vec<Part>> {
    let mut words = id.split('.');
    if words.next() != Some(PREFIX) {
        return None;
    }
    let parts = words
        .map(|word| {
            let (member, id) = word.split_once(':')?;
            let plain = (1..=128).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
            let member = member.parse().ok().filter(|_| plain && member.len() == 1)?;
            Some(Part {
                member,
                id: id.to_owned(),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let known = parts.len() == members.len()
        && parts
            .iter()
            .zip(members)
            .all(|(part, count)| part.member < *count);
    known.then_some(parts)
}

fn missing() -> Response {
    refuse(
        StatusCode::NOT_FOUND,
        "resource_not_found_exception",
        "PIT unavailable",
    )
}

/// Ask the member that holds each part, all at once.
async fn ask(
    plan: &Arc<Plan>,
    request: &Arc<Incoming>,
    method: Method,
    target: &'static str,
    parts: &[Part],
    body: impl Fn(&str) -> Value,
) -> Vec<Result<Reply, Lost>> {
    let mut tasks = Vec::new();
    for (shard, part) in parts.iter().enumerate() {
        let (plan, request, method) = (plan.clone(), request.clone(), method.clone());
        let (member, body) = (part.member, body(&part.id).to_string().into_bytes());
        tasks.push(tokio::spawn(async move {
            let mut call = request.call(&method, target, &body);
            call.kind = Some(b"application/json");
            plan.shards[shard].ask_member(member, &call).await
        }));
    }
    let mut replies = Vec::new();
    for task in tasks {
        replies.push(task.await.unwrap_or(Err(Lost::Unknown)));
    }
    replies
}

/// Close what was opened. A view that stays open ends by itself.
async fn release(
    plan: &Arc<Plan>,
    request: &Arc<Incoming>,
    parts: &[Part],
) -> Vec<Result<Reply, Lost>> {
    ask(
        plan,
        request,
        Method::DELETE,
        "/_search/point_in_time",
        parts,
        |id| json!({"pit_id": [id]}),
    )
    .await
}

pub(super) async fn open(
    State(plan): State<Arc<Plan>>,
    Path(index): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = async {
        index_name(&index)?;
        let request = Arc::new(Incoming::new(Method::POST, &headers, query, body)?);
        // The members check the option. It holds no index and no ID.
        let query = request.query.clone().unwrap_or_default();
        let target = format!("/{index}/_search/point_in_time?{query}");
        let mut tasks = Vec::new();
        for shard in 0..plan.shards.len() {
            let (plan, request, target) = (plan.clone(), request.clone(), target.clone());
            tasks.push(tokio::spawn(async move {
                let call = request.call(&Method::POST, &target, &request.body);
                plan.shards[shard].find(&call, true).await
            }));
        }
        let (mut opened, mut replies, mut failed, mut created) = (Vec::new(), Vec::new(), None, 0);
        for (shard, task) in tasks.into_iter().enumerate() {
            match task.await.unwrap_or(Err(Lost::Unknown)) {
                Ok((member, reply)) => {
                    if reply.status == 200 {
                        let body = parsed(&reply)?;
                        let id = body["pit_id"].as_str().unwrap_or_default().to_owned();
                        created = created.max(body["creation_time"].as_u64().unwrap_or(0));
                        opened.push((shard, Part { member, id }));
                    }
                    replies.push(reply);
                }
                Err(error) => failed = Some(error),
            }
        }
        let shards = plan.shards.len();
        if opened.len() == shards {
            let parts: Vec<Part> = opened.into_iter().map(|(_, part)| part).collect();
            return Ok(axum::Json(json!({
                "pit_id": join(&parts), "creation_time": created,
                "_shards": {"total": shards, "successful": shards, "failed": 0},
            }))
            .into_response());
        }
        for (shard, part) in opened {
            let body = json!({"pit_id": [part.id]}).to_string().into_bytes();
            let mut call = request.call(&Method::DELETE, "/_search/point_in_time", &body);
            call.kind = Some(b"application/json");
            let _ = plan.shards[shard].ask_member(part.member, &call).await;
        }
        if let Some(error) = failed {
            return Err(lost(error));
        }
        // Nothing stays open, so one refusal decides for all shards.
        Err(replies
            .into_iter()
            .find(|reply| reply.status != 200)
            .map_or_else(|| lost(Lost::Unknown), super::pass))
    };
    run.await.unwrap_or_else(|response: Response| response)
}

/// A shard without its view has nothing to continue with, so the whole
/// point in time is gone.
fn present(replies: Vec<Result<Reply, Lost>>) -> Result<Vec<Reply>, Response> {
    let replies = replies
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(lost)?;
    if replies.iter().any(|reply| reply.status == 404) {
        return Err(missing());
    }
    uniform(&replies, &[200])?;
    Ok(replies)
}

pub(super) async fn page(
    State(plan): State<Arc<Plan>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let start = Instant::now();
    let run = async {
        let request = Arc::new(Incoming::new(Method::POST, &headers, query, body)?);
        request.no_query()?;
        let body = request.json()?;
        let fields = object(
            &body,
            &["pit", "query", "sort", "search_after", "size", "from"],
        )?;
        let id = fields
            .get("pit")
            .and_then(Value::as_object)
            .filter(|pit| pit.len() == 1)
            .and_then(|pit| pit.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("a search without an index needs a pit with its id"))?;
        let size = match fields.get("size") {
            None => 10,
            Some(size) => size.as_u64().ok_or_else(|| invalid("invalid count"))?,
        };
        let order = order(fields)?;
        let parts = split(id, &sizes(&plan)).ok_or_else(missing)?;
        let replies = present(
            ask(&plan, &request, Method::POST, "/_search", &parts, |id| {
                let mut part = fields.clone();
                part.insert("pit".into(), json!({"id": id}));
                Value::Object(part)
            })
            .await,
        )?;
        let (total, hits, _) = merge_hits(&replies, &order, 0, size)?;
        let shards = plan.shards.len();
        Ok(axum::Json(json!({
            "took": start.elapsed().as_millis() as u64,
            "timed_out": false,
            "_shards": {"total": shards, "successful": shards, "failed": 0},
            "hits": {"total": {"value": total, "relation": "eq"}, "hits": hits},
            "pit_id": id,
        }))
        .into_response())
    };
    run.await.unwrap_or_else(|response: Response| response)
}

pub(super) async fn close(
    State(plan): State<Arc<Plan>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = async {
        let request = Arc::new(Incoming::new(Method::DELETE, &headers, query, body)?);
        request.no_query()?;
        let body = request.json()?;
        let id = object(&body, &["pit_id"])?
            .get("pit_id")
            .and_then(Value::as_array)
            .filter(|ids| ids.len() == 1)
            .and_then(|ids| ids[0].as_str())
            .ok_or_else(|| invalid("expected one pit_id in an array"))?;
        let parts = split(id, &sizes(&plan)).ok_or_else(missing)?;
        // Every member is asked before the first failure is reported.
        present(release(&plan, &request, &parts).await)?;
        Ok(axum::Json(json!({"pits":[{"successful":true,"pit_id":id}]})).into_response())
    };
    run.await.unwrap_or_else(|response: Response| response)
}

fn sizes(plan: &Plan) -> Vec<usize> {
    plan.shards
        .iter()
        .map(|shard| shard.members.len())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_names_one_known_member_per_shard() {
        let part = |member, id: &str| Part {
            member,
            id: id.into(),
        };
        let parts = [part(2, "aZ-_9"), part(0, "b")];
        let id = join(&parts);
        assert_eq!(id, "rsp1.2:aZ-_9.0:b");
        assert_eq!(split(&id, &[3, 1]).unwrap(), parts);
        assert!(split(&id, &[2, 1]).is_none(), "no such member");
        assert!(split(&id, &[3]).is_none() && split(&id, &[3, 1, 1]).is_none());
        for bad in [
            "",
            "rsp1",
            "rsp1.",
            "rsp2.0:a",
            "0:a",
            "rsp1.0:",
            "rsp1.0",
            "rsp1.:a",
            "rsp1.+0:a",
            "rsp1.00:a",
            "rsp1.-1:a",
            "rsp1.0:a b",
            "rsp1.0:a:b",
            "rsp1.0:\"",
            "rsp1.0:a.",
        ] {
            assert!(split(bad, &[1]).is_none(), "{bad}");
        }
    }
}
