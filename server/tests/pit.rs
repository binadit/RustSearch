use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, m: &str, path: &str, data: Value, code: u16) -> Value {
    let req = Request::builder()
        .method(m)
        .uri(path)
        .header("content-type", "application/json")
        .body(if data.is_null() {
            Body::empty()
        } else {
            Body::from(data.to_string())
        })
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let result = serde_json::from_slice(&body).unwrap_or(Value::Null);
    assert_eq!(status, code, "{m} {path}: {result}");
    result
}
async fn open(api: &Router, ttl: u64) -> Value {
    call(
        api,
        "POST",
        &format!("/items/_search/point_in_time?keep_alive={ttl}s"),
        Value::Null,
        200,
    )
    .await["pit_id"]
        .clone()
}
fn page(id: &Value, order: &str) -> Value {
    json!({"size":2,"pit":{"id":id},"query":{"match_all":{}},"sort":[{"n":order},{"_id":"asc"}]})
}
async fn close(api: &Router, id: &Value, status: u16) {
    let result = call(
        api,
        "DELETE",
        "/_search/point_in_time",
        json!({"pit_id":[id]}),
        status,
    )
    .await;
    if status == 200 {
        assert_eq!(result["pits"][0]["successful"], true);
    }
}

#[tokio::test]
async fn pages_survive_writes_deletes_and_a_new_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (id, source) in [
        ("a", json!({"n":1})),
        ("b", json!({"n":[1,4]})),
        ("c", json!({"n":1})),
        ("d", json!({"n":null})),
        ("e", json!({"n":i64::MAX})),
        ("f", json!({"n":i64::MIN})),
        ("g", json!({})),
        ("h", json!({"n":[]})),
    ] {
        call(&api, "PUT", &format!("/items/_doc/{id}"), source, 201).await;
    }
    let id = open(&api, 60).await;
    let mut baseline = vec![];
    for order in ["asc", "desc"] {
        let q = json!({"size":10,"sort":[{"n":order},{"_id":"asc"}]});
        baseline.push(call(&api, "POST", "/items/_search", q, 200).await["hits"]["hits"].clone());
    }
    let first = call(&api, "GET", "/_search", page(&id, "asc"), 200).await;
    assert_eq!(first["pit_id"], id);
    let writes = async {
        call(
            &api,
            "PUT",
            "/items/_doc/z",
            json!({"n":2,"new_field":100}),
            201,
        )
        .await;
        call(&api, "DELETE", "/items/_doc/c", Value::Null, 200).await;
        call(&api, "PUT", "/items/_doc/c", json!({"n":-80}), 201).await;
        call(&api, "PUT", "/items/_doc/h", json!({"n":0}), 200).await;
        call(&api, "DELETE", "/items/_doc/b", Value::Null, 200).await;
    };
    let (_, during) = tokio::join!(
        writes,
        call(&api, "POST", "/_search", page(&id, "asc"), 200)
    );
    assert_eq!(first["hits"], during["hits"]);
    for (order, expected) in ["asc", "desc"].into_iter().zip(baseline) {
        let mut q = page(&id, order);
        let mut actual = vec![];
        for _ in 0..5 {
            let result = call(&api, "POST", "/_search", q.clone(), 200).await;
            assert_eq!(result["hits"]["total"]["value"], 8);
            let hits = result["hits"]["hits"].as_array().unwrap();
            if hits.is_empty() {
                break;
            }
            actual.extend_from_slice(hits);
            q["search_after"] = hits.last().unwrap()["sort"].clone();
        }
        assert_eq!(Value::Array(actual), expected);
    }
    let mut q = page(&id, "asc");
    q["sort"][0] = json!({"new_field":"asc"});
    call(&api, "POST", "/_search", q, 400).await;
    close(&api, &id, 200).await;
    call(&api, "POST", "/_search", page(&id, "asc"), 404).await;
}

#[tokio::test]
async fn expiry_capacity_and_index_recreation() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/items/_doc/a", json!({"n":1}), 201).await;
    let id = open(&api, 1).await;
    let other = open(&api, 60).await;
    call(
        &api,
        "POST",
        "/items/_search/point_in_time?keep_alive=30s",
        Value::Null,
        429,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    call(&api, "GET", "/_search", page(&id, "asc"), 404).await;
    let third = open(&api, 60).await;
    call(&api, "DELETE", "/items", Value::Null, 200).await;
    call(&api, "PUT", "/items/_doc/a", json!({"n":2}), 201).await;
    for old in [other, third] {
        call(&api, "POST", "/_search", page(&old, "asc"), 404).await;
    }
}

#[tokio::test]
async fn reject_unsupported_requests_and_forget_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/items/_doc/a", json!({"n":1}), 201).await;
    for ttl in ["0s", "61s", "1m", "1s&keep_alive=30s"] {
        call(
            &api,
            "POST",
            &format!("/items/_search/point_in_time?keep_alive={ttl}"),
            Value::Null,
            400,
        )
        .await;
    }
    let id = open(&api, 60).await;
    for (field, input) in [
        ("query", json!({"term":{"n":1}})),
        ("aggs", json!({})),
        ("size", json!(10001)),
        ("from", json!(1)),
        ("sort", json!([{"n":"asc"}])),
        ("pit", json!({"id":id,"keep_alive":"30s"})),
    ] {
        let mut q = page(&id, "asc");
        q[field] = input;
        call(&api, "POST", "/_search", q, 400).await;
    }
    drop(api);
    let api = app(dir.path()).unwrap();
    call(&api, "POST", "/_search", page(&id, "asc"), 404).await;
}
