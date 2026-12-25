//! Searches and counts over several indexes, also those of other clusters.
//! A remote is reached like a client would, with the caller's own token, and
//! decides for itself. An answer covers everything named or it is an error.
use super::*;

pub struct Remote {
    pub name: String,
    /// Its entry points: a router, one server, or the members of one group.
    pub entry: Shard,
}

pub fn valid(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
}

/// One index of this router's shards or of a remote.
#[derive(PartialEq)]
pub struct Target {
    remote: Option<usize>,
    index: String,
}

/// Read `items`, `eu:items` or a list of these.
pub fn targets(plan: &Plan, names: &str) -> Result<Vec<Target>, Response> {
    let mut found = Vec::new();
    for name in names.split(',') {
        let (remote, index) = match name.split_once(':') {
            None => (None, name),
            Some((cluster, index)) => {
                let at = plan.remotes.iter().position(|known| known.name == cluster);
                let at = at.ok_or_else(|| {
                    refuse(
                        StatusCode::NOT_FOUND,
                        "no_such_remote_cluster_exception",
                        "the route file names no such remote cluster",
                    )
                })?;
                (Some(at), index)
            }
        };
        index_name(index)?;
        let target = Target {
            remote,
            index: index.to_owned(),
        };
        if found.contains(&target) {
            return Err(invalid("an index is named twice"));
        }
        found.push(target);
    }
    if found.len() > 16 {
        return Err(invalid("expected at most 16 indexes"));
    }
    Ok(found)
}

/// What a search reports about the clusters it asked, if any was remote.
pub fn clusters(targets: &[Target]) -> Option<Value> {
    let asked: HashSet<Option<usize>> = targets.iter().map(|target| target.remote).collect();
    asked
        .iter()
        .any(Option::is_some)
        .then(|| json!({"total": asked.len(), "successful": asked.len(), "skipped": 0}))
}

/// Every answer, with the remote it came from.
pub struct Found {
    pub replies: Vec<Reply>,
    pub labels: Vec<Option<String>>,
}

impl Found {
    fn sum(&self, pointer: &str) -> Result<u64, Response> {
        self.replies.iter().try_fold(0u64, |sum, reply| {
            parsed(reply)?
                .pointer(pointer)
                .and_then(Value::as_u64)
                .and_then(|n| sum.checked_add(n))
                .ok_or_else(|| lost(Lost::Unknown))
        })
    }

    pub fn shards(&self) -> Result<u64, Response> {
        self.sum("/_shards/total")
    }
}

/// Send one read to every shard of every target at once. Nothing was changed
/// when one of them fails, so the first failure is the answer.
pub async fn ask(
    plan: &Arc<Plan>,
    request: &Arc<Incoming>,
    targets: &[Target],
    action: &str,
    body: Vec<u8>,
    composed: bool,
) -> Result<Found, Response> {
    let body = Arc::new(body);
    let mut asked = Vec::new();
    for target in targets {
        let path = format!("/{}/{action}", target.index);
        let entries = match target.remote {
            None => plan.shards.len(),
            Some(_) => 1,
        };
        let tasks: Vec<_> = (0..entries)
            .map(|at| {
                let (plan, request, body, path, remote) = (
                    plan.clone(),
                    request.clone(),
                    body.clone(),
                    path.clone(),
                    target.remote,
                );
                tokio::spawn(async move {
                    let mut call = request.call(&Method::POST, &path, &body);
                    if composed {
                        call.kind = Some(b"application/json");
                    }
                    let entry = match remote {
                        None => &plan.shards[at],
                        Some(at) => &plan.remotes[at].entry,
                    };
                    entry.ask(&call, true).await
                })
            })
            .collect();
        asked.push((target, tasks));
    }
    let mut found = Found {
        replies: Vec::new(),
        labels: Vec::new(),
    };
    for (target, tasks) in asked {
        let mut replies = Vec::new();
        for task in tasks {
            replies.push(Some(task.await.unwrap_or(Err(Lost::Unknown))));
        }
        let label = target.remote.map(|at| plan.remotes[at].name.clone());
        let replies = match &label {
            None => all(replies)?,
            Some(name) => replies
                .into_iter()
                .flatten()
                .map(|reply| from_remote(name, reply))
                .collect::<Result<_, _>>()?,
        };
        uniform(&replies, &[200])?;
        found
            .labels
            .extend(std::iter::repeat_n(label, replies.len()));
        found.replies.extend(replies);
    }
    Ok(found)
}

/// Say which cluster refused or did not answer.
fn from_remote(name: &str, reply: Result<Reply, Lost>) -> Result<Reply, Response> {
    let Ok(reply) = reply else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({"error":{"type":"remote_cluster_unavailable",
                "reason":"a remote cluster gave no complete answer","cluster":name},"status":503})),
        )
            .into_response());
    };
    if reply.status == 200 {
        return Ok(reply);
    }
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut body = parsed(&reply).unwrap_or(Value::Null);
    if !body["error"].is_object() {
        body = json!({"error":{"type":"remote_cluster_refused",
            "reason":"a remote cluster refused the request"},"status":reply.status});
    }
    body["error"]["cluster"] = json!(name);
    Err((status, axum::Json(body)).into_response())
}

pub async fn count(
    plan: &Arc<Plan>,
    targets: &[Target],
    request: &Arc<Incoming>,
) -> Result<Response, Response> {
    request.no_query()?;
    object(&request.json()?, &["query"])?;
    let found = ask(
        plan,
        request,
        targets,
        "_count",
        request.body.to_vec(),
        false,
    )
    .await?;
    let shards = found.shards()?;
    let count = found.sum("/count")?;
    Ok(
        axum::Json(
            json!({"count":count,"_shards":{"total":shards,"successful":shards,"failed":0}}),
        )
        .into_response(),
    )
}
