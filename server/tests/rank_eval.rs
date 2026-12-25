use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

#[tokio::test]
async fn rates_the_first_hits_without_showing_documents() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mapping = r#"{"mappings":{"properties":{"t":{"type":"text"},"n":{"type":"long"}}}}"#;
    assert_eq!(call(&api, "PUT", "/items", mapping).await.0, 200);
    for (id, text) in [
        ("a", "red"),
        ("b", "red bike with a bell"),
        ("c", "a very old and worn red bike with one bell"),
        ("d", "car"),
    ] {
        let body = json!({"t":text,"n":1}).to_string();
        let path = format!("/items/_doc/{id}");
        assert_eq!(call(&api, "PUT", &path, &body).await.0, 201);
    }
    assert_eq!(call(&api, "PUT", "/items/_alias/live", "").await.0, 200);
    let rating = |id: &str, rating: u64| json!({"_index":"items","_id":id,"rating":rating});
    let request = |id: &str, ratings: Vec<Value>| json!({"id":id,"request":{"query":{"match":{"t":"red"}}},"ratings":ratings});
    let good = json!({"requests":[
        request("one", vec![rating("b", 1), rating("c", 0), rating("d", 1)]),
        request("two", vec![rating("a", 1)])],
        "metric":{"precision":{"k":2}}});
    for (method, path) in [
        ("POST", "/items/_rank_eval"),
        ("GET", "/items/_rank_eval"),
        ("POST", "/live/_rank_eval"),
    ] {
        let (status, body) = call(&api, method, path, &good.to_string()).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["metric_score"], 0.5);
        let one = &body["details"]["one"];
        assert_eq!(one["metric_score"], 0.5);
        assert_eq!(one["unrated_docs"], json!([{"_index":"items","_id":"a"}]));
        assert_eq!(
            one["metric_details"],
            json!({"precision":{"relevant_docs_retrieved":1,"docs_retrieved":2}})
        );
        assert_eq!(one["hits"][0]["rating"], Value::Null);
        assert_eq!(one["hits"][1]["rating"], 1);
        assert_eq!(one["hits"][1]["hit"].as_object().unwrap().len(), 3);
        assert!(!body.to_string().contains("bike"));
    }

    let change = |pointer: &str, value: Value| {
        let mut body = good.clone();
        *body.pointer_mut(pointer).unwrap() = value;
        body
    };
    let row = "/requests/0/ratings/0";
    for body in [
        json!({}),
        change("/requests", json!([])),
        change("/requests", json!(vec![good["requests"][0].clone(); 33])),
        change("/requests/1/id", json!("one")),
        change("/requests/0/id", json!("")),
        change("/requests/0/request", json!({})),
        change(
            "/requests/0/request",
            json!({"query":{"match_all":{}},"size":3}),
        ),
        change("/requests/0/request", json!({"query":{"nope":{}}})),
        change(
            "/requests/0/request",
            json!({"query":{"term":{"n":"word"}}}),
        ),
        change(row, rating("d", 1)),
        change(row, rating("b", 101)),
        change(row, json!({"_index":"items","_id":"b","rating":-1})),
        change(row, json!({"_index":"items","_id":"b"})),
        change(row, json!({"_index":"other","_id":"b","rating":1})),
        change("/metric", json!({"precision":{"k":1001}})),
    ] {
        let reply = call(&api, "POST", "/items/_rank_eval", &body.to_string()).await;
        assert_eq!(reply.0, 400, "{body}: {}", reply.1);
    }
    let text = good.to_string();
    for (path, status) in [
        ("/none/_rank_eval", 404),
        ("/items,live/_rank_eval", 400),
        ("/items/_rank_eval?search_type=x", 400),
    ] {
        assert_eq!(call(&api, "POST", path, &text).await.0, status, "{path}");
    }
}
