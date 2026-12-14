use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: Value, status: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), status, "{method} {path}");
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn global_preserves_order_duplicates_and_item_errors() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for index in ["blue", "green"] {
        call(
            &api,
            "PUT",
            &format!("/{index}/_doc/a"),
            json!({"edition":index}),
            201,
        )
        .await;
    }
    call(
        &api,
        "POST",
        "/_aliases",
        json!({"actions":[{"add":{"index":"blue","alias":"live"}}]}),
        200,
    )
    .await;
    let docs = json!({"docs":[
        {"_index":"live","_id":"a"},{"_index":"missing","_id":"a"},
        {"_index":"green","_id":"absent"},{"_index":"green","_id":"a"},
        {"_index":"live","_id":"a"}]});
    for method in ["GET", "POST"] {
        let response = call(&api, method, "/_mget", docs.clone(), 200).await;
        let rows = response["docs"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0]["_index"], "blue");
        assert_eq!(rows[0]["_source"]["edition"], "blue");
        assert_eq!(rows[0]["_version"], 1);
        assert_eq!(rows[1]["error"]["type"], "index_not_found_exception");
        assert_eq!(rows[1]["error"]["index"], "missing");
        assert!(rows[1].get("found").is_none());
        assert_eq!(
            rows[2],
            json!({"_index":"green","_id":"absent","found":false})
        );
        assert_eq!(rows[3]["_source"]["edition"], "green");
        assert_eq!(rows[0], rows[4]);
        let scoped = call(
            &api,
            method,
            "/live/_mget",
            json!({"ids":["a","absent"]}),
            200,
        )
        .await;
        assert_eq!(scoped["docs"][0], rows[0]);
        assert_eq!(scoped["docs"][1]["found"], false);
    }
    call(&api, "POST", "/blue/_mget", docs, 400).await;
}

#[tokio::test]
async fn validate_all_items_and_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let doc = json!({"_index":"blue","_id":"a"});
    for item in [
        json!({"_id":"x"}),
        json!({"_index":"blue"}),
        json!({"_index":"*","_id":"a"}),
        json!({"_index":"blue","_id":"a","routing":"route"}),
        json!({"_index":"blue","_id":"a".repeat(513)}),
    ] {
        call(&api, "POST", "/_mget", json!({"docs":[doc,item]}), 400).await;
    }
    for body in [
        json!({"ids":["a"]}),
        json!({"docs":[]}),
        json!({"docs":vec![doc.clone();257]}),
        json!({"docs":[doc],"other":true}),
    ] {
        call(&api, "POST", "/_mget", body, 400).await;
    }
    call(
        &api,
        "GET",
        "/_mget?refresh=true",
        json!({"docs":[doc]}),
        400,
    )
    .await;
    let result = call(&api, "POST", "/_mget", json!({"docs":vec![doc;256]}), 200).await;
    assert_eq!(result["docs"].as_array().unwrap().len(), 256);
}

#[tokio::test]
async fn expanded_sources_are_bounded_on_both_routes() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "/blue/_doc/a",
        json!({"text":"test ".repeat(14000)}),
        201,
    )
    .await;
    for (path, body) in [
        (
            "/_mget",
            json!({"docs":vec![json!({"_index":"blue","_id":"a"});256]}),
        ),
        ("/blue/_mget", json!({"ids":vec!["a";256]})),
    ] {
        let result = call(&api, "POST", path, body, 400).await;
        assert!(
            result["error"]["reason"]
                .as_str()
                .unwrap()
                .contains("16 MiB")
        );
    }
}
