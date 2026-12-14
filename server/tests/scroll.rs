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
fn body() -> Value {
    json!({"query":{"match_all":{}},"size":1,"sort":[{"n":"asc"},{"_id":"asc"}]})
}
const START: &str = "/items/_search?scroll=30s";
const NEXT: &str = "/_search/scroll";
#[tokio::test]
async fn frozen_results_rotate_ids_and_share_pit_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for id in ["a", "b", "c"] {
        call(
            &api,
            "PUT",
            &format!("/items/_doc/{id}"),
            json!({"n":1}),
            201,
        )
        .await;
    }
    let first = call(&api, "POST", START, body(), 200).await;
    assert_eq!(first["hits"]["total"]["value"], 3);
    assert_eq!(first["hits"]["hits"][0]["_id"], "a");
    let first_id = &first["_scroll_id"];
    let pit = open(&api, 30).await;
    call(&api, "POST", START, body(), 429).await;
    call(
        &api,
        "POST",
        NEXT,
        json!({"scroll_id":pit,"scroll":"10s"}),
        404,
    )
    .await;
    call(
        &api,
        "DELETE",
        "/_search/point_in_time",
        json!({"pit_id":[first_id]}),
        404,
    )
    .await;
    call(&api, "DELETE", "/items/_doc/b", Value::Null, 200).await;
    call(&api, "PUT", "/items/_doc/d", json!({"n":0}), 201).await;
    let mut id = first_id.clone();
    for expected in ["b", "c", ""] {
        let q = json!({"scroll_id":id,"scroll":"20s"});
        let next = call(&api, "POST", NEXT, q.clone(), 200).await;
        assert_eq!(next["hits"]["total"]["value"], 3);
        assert_eq!(
            next["hits"]["hits"][0]["_id"].as_str().unwrap_or(""),
            expected
        );
        assert_ne!(next["_scroll_id"], id);
        call(&api, "POST", NEXT, q, 404).await;
        id = next["_scroll_id"].clone();
    }
    assert_eq!(
        call(&api, "DELETE", NEXT, json!({"scroll_id":[id]}), 200).await,
        json!({"succeeded":true,"num_freed":1})
    );
    call(&api, "DELETE", NEXT, json!({"scroll_id":[id]}), 404).await;
}
#[tokio::test]
async fn scroll_expires_and_cannot_access_recreated_index() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/items/_doc/a", json!({"n":1}), 201).await;
    for bad in [
        json!({"size":0}),
        json!({"size":1001}),
        json!({"query":{"term":{"n":1}}}),
        json!({"from":1}),
        json!({"sort":[{"n":"asc"}]}),
        json!({"search_after":[0,"a"]}),
        json!({"collapse":{"field":"n"}}),
    ] {
        let mut q = body();
        q.as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        call(&api, "POST", START, q, 400).await;
    }
    for bad in ["61s", "0s", "1s&scroll=1s", "10s&typed_keys=true"] {
        call(
            &api,
            "POST",
            &format!("/items/_search?scroll={bad}"),
            body(),
            400,
        )
        .await;
    }
    let id = call(&api, "GET", "/items/_search?scroll=1s", body(), 200).await["_scroll_id"].clone();
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    call(
        &api,
        "POST",
        NEXT,
        json!({"scroll_id":id,"scroll":"10s"}),
        404,
    )
    .await;
    let id = call(&api, "POST", START, body(), 200).await["_scroll_id"].clone();
    call(&api, "DELETE", "/items", Value::Null, 200).await;
    call(&api, "PUT", "/items/_doc/b", json!({"n":2}), 201).await;
    call(
        &api,
        "POST",
        NEXT,
        json!({"scroll_id":id,"scroll":"30s"}),
        404,
    )
    .await;
}

#[tokio::test]
async fn retry_cannot_skip_a_page_or_consume_the_same_id_twice() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for id in ["a", "b", "c"] {
        call(
            &api,
            "PUT",
            &format!("/items/_doc/{id}"),
            json!({"n":1}),
            201,
        )
        .await;
    }
    let id = call(&api, "GET", START, body(), 200).await["_scroll_id"].clone();
    let request = || {
        Request::builder()
            .method("GET")
            .uri(NEXT)
            .header("content-type", "application/json")
    };
    let data = || Body::from(json!({"scroll_id":id}).to_string());
    let rejected = request()
        .header("accept-encoding", "gzip,identity;q=0")
        .body(data())
        .unwrap();
    assert_eq!(api.clone().oneshot(rejected).await.unwrap().status(), 406);
    let run = || api.clone().oneshot(request().body(data()).unwrap());
    let (left, right) = tokio::join!(run(), run());
    let mut results = [left.unwrap(), right.unwrap()];
    results.sort_by_key(|r| r.status());
    let [success, replay] = results;
    assert_eq!(success.status(), 200);
    assert_eq!(success.headers()["cache-control"], "no-store");
    assert!(matches!(replay.status().as_u16(), 404 | 429));
    let response: Value =
        serde_json::from_slice(&to_bytes(success.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(response["hits"]["hits"][0]["_id"], "b");
    let last = call(
        &api,
        "GET",
        NEXT,
        json!({"scroll_id":response["_scroll_id"]}),
        200,
    )
    .await;
    assert_eq!(last["hits"]["hits"][0]["_id"], "c");
}

#[tokio::test]
async fn scroll_can_renew_but_is_local_to_this_server() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/items/_doc/a", json!({"n":1}), 201).await;
    let first = call(&api, "POST", "/items/_search?scroll=1s", body(), 200).await;
    let next = call(
        &api,
        "POST",
        NEXT,
        json!({"scroll_id":first["_scroll_id"],"scroll":"30s"}),
        200,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let empty = call(
        &api,
        "POST",
        NEXT,
        json!({"scroll_id":next["_scroll_id"]}),
        200,
    )
    .await;
    assert_eq!(empty["hits"]["hits"], json!([]));
    drop(api);
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "GET",
        NEXT,
        json!({"scroll_id":empty["_scroll_id"]}),
        404,
    )
    .await;
}
