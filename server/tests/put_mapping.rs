use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: Value) -> (u16, Value) {
    let body = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(body)
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

async fn properties(api: &Router, name: &str) -> Value {
    let (status, data) = call(api, "GET", &format!("/{name}/_mapping"), Value::Null).await;
    assert_eq!(status, 200);
    data[name]["mappings"]["properties"].clone()
}

#[tokio::test]
async fn adds_fields_keeps_documents_and_refuses_type_changes() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let create = json!({"mappings":{"properties":{"code":{"type":"keyword"}}}});
    assert_eq!(call(&api, "PUT", "/items", create).await.0, 200);
    let (status, doc) = call(
        &api,
        "PUT",
        "/items/_doc/1?refresh=true",
        json!({"code":"0001"}),
    )
    .await;
    assert_eq!(status, 201);
    let revision = (doc["_seq_no"].clone(), doc["_primary_term"].clone());

    let ack = (200, json!({"acknowledged":true}));
    assert_eq!(
        call(
            &api,
            "PUT",
            "/items/_mapping",
            json!({"properties":{"stock":{"type":"long"}}})
        )
        .await,
        ack
    );
    assert_eq!(
        call(
            &api,
            "POST",
            "/items/_mapping",
            json!({"properties":{"title":{"type":"text"}}})
        )
        .await,
        ack
    );
    // Repeating a field with its type and empty bodies change nothing.
    assert_eq!(
        call(
            &api,
            "PUT",
            "/items/_mapping",
            json!({"properties":{"code":{"type":"keyword"}}})
        )
        .await,
        ack
    );
    assert_eq!(
        call(&api, "PUT", "/items/_mapping", json!({"properties":{}})).await,
        ack
    );
    assert_eq!(call(&api, "PUT", "/items/_mapping", json!({})).await, ack);
    let props = properties(&api, "items").await;
    assert_eq!(props["code"]["type"], "keyword");
    assert_eq!(props["stock"]["type"], "long");
    assert_eq!(props["title"]["type"], "text");

    // The stored document and its revision survive; new fields are searchable.
    let (_, read) = call(&api, "GET", "/items/_doc/1", Value::Null).await;
    assert_eq!(read["_source"], json!({"code":"0001"}));
    assert_eq!(
        (read["_seq_no"].clone(), read["_primary_term"].clone()),
        revision
    );
    assert_eq!(
        call(
            &api,
            "PUT",
            "/items/_doc/2?refresh=true",
            json!({"code":"2","stock":5,"title":"blue boat"})
        )
        .await
        .0,
        201
    );
    let (_, found) = call(
        &api,
        "POST",
        "/items/_search",
        json!({"query":{"range":{"stock":{"gte":5}}}}),
    )
    .await;
    assert_eq!(found["hits"]["total"]["value"], 1);
    let (_, found) = call(
        &api,
        "POST",
        "/items/_search",
        json!({"query":{"match":{"title":"boat"}}}),
    )
    .await;
    assert_eq!(found["hits"]["total"]["value"], 1);
    // Strict mappings keep refusing unknown fields.
    assert_eq!(
        call(
            &api,
            "PUT",
            "/items/_doc/3",
            json!({"code":"3","color":"red"})
        )
        .await
        .0,
        400
    );

    let before = properties(&api, "items").await;
    let (status, error) = call(
        &api,
        "PUT",
        "/items/_mapping",
        json!({"properties":{"code":{"type":"long"}}}),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error["error"]["type"], "illegal_argument_exception");
    for body in [
        json!({"properties":{"a":{"type":"bogus"}}}),
        json!({"properties":{"a":{"type":"long"}},"dynamic":true}),
        json!({"mappings":{"properties":{"a":{"type":"long"}}}}),
        json!({"properties":[]}),
        json!([]),
        // Half of a request never applies.
        json!({"properties":{"fresh":{"type":"long"},"code":{"type":"text"}}}),
    ] {
        assert_eq!(
            call(&api, "PUT", "/items/_mapping", body.clone()).await.0,
            400,
            "{body}"
        );
    }
    assert_eq!(properties(&api, "items").await, before);
    let (status, error) = call(
        &api,
        "PUT",
        "/absent/_mapping",
        json!({"properties":{"a":{"type":"long"}}}),
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(error["error"]["type"], "index_not_found_exception");
    assert_eq!(
        call(&api, "GET", "/absent/_mapping", Value::Null).await.0,
        404
    );
    drop(api);

    // The added fields are durable.
    let api = app(dir.path()).unwrap();
    assert_eq!(properties(&api, "items").await, before);
    let (_, found) = call(
        &api,
        "POST",
        "/items/_count",
        json!({"query":{"range":{"stock":{"gte":5}}}}),
    )
    .await;
    assert_eq!(found["count"], 1);
}

#[tokio::test]
async fn refuses_aliases_and_data_streams() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let create = json!({"mappings":{"properties":{"code":{"type":"keyword"}}}});
    assert_eq!(call(&api, "PUT", "/items", create).await.0, 200);
    assert_eq!(
        call(&api, "PUT", "/items/_alias/current", Value::Null)
            .await
            .0,
        200
    );
    let add = json!({"properties":{"stock":{"type":"long"}}});
    assert_eq!(
        call(&api, "PUT", "/current/_mapping", add.clone()).await.0,
        400
    );
    let template = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"}}}}});
    assert_eq!(
        call(&api, "PUT", "/_index_template/events", template)
            .await
            .0,
        200
    );
    assert_eq!(
        call(&api, "PUT", "/_data_stream/events", Value::Null)
            .await
            .0,
        200
    );
    assert_eq!(
        call(&api, "PUT", "/events/_mapping", add.clone()).await.0,
        400
    );
    let (_, streams) = call(&api, "GET", "/_data_stream/events", Value::Null).await;
    let backing = streams["data_streams"][0]["indices"][0]["index_name"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(&api, "PUT", &format!("/{backing}/_mapping"), add)
            .await
            .0,
        400
    );
    let (status, mapping) = call(&api, "GET", "/events/_mapping", Value::Null).await;
    assert_eq!(status, 200);
    assert!(
        mapping[&backing]["mappings"]["properties"]
            .get("stock")
            .is_none()
    );
    assert!(
        mapping[&backing]["mappings"]["properties"]
            .get("@timestamp")
            .is_some()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn translog_server_keeps_added_fields_and_writes_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let api = rustsearch_server::translog_app(dir.path()).unwrap();
    let create = json!({"mappings":{"properties":{"code":{"type":"keyword"}}}});
    assert_eq!(call(&api, "PUT", "/items", create).await.0, 200);
    assert_eq!(
        call(&api, "PUT", "/items/_doc/1", json!({"code":"1"}))
            .await
            .0,
        201
    );
    let add = json!({"properties":{"stock":{"type":"long"}}});
    assert_eq!(call(&api, "PUT", "/items/_mapping", add).await.0, 200);
    assert_eq!(
        call(&api, "PUT", "/items/_doc/2", json!({"code":"2","stock":7}))
            .await
            .0,
        201
    );
    drop(api);
    let api = rustsearch_server::translog_app(dir.path()).unwrap();
    let (_, found) = call(
        &api,
        "POST",
        "/items/_count",
        json!({"query":{"range":{"stock":{"gte":7}}}}),
    )
    .await;
    assert_eq!(found["count"], 1);
    let (_, found) = call(&api, "POST", "/items/_count", json!({})).await;
    assert_eq!(found["count"], 2);
}
