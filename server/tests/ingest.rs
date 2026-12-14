use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: impl ToString) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    if method == "HEAD" {
        assert!(bytes.is_empty());
    }
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn ok(api: &Router, method: &str, path: &str, body: impl ToString) -> Value {
    let (status, result) = call(api, method, path, body).await;
    assert_eq!(status, 200, "{method} {path}: {result}");
    result
}
const PATH: &str = "/_ingest/pipeline/clean";
fn pipeline() -> Value {
    json!({"processors":[{"trim":{"field":"name"}},{"lowercase":{"field":"name"}},{"rename":{"field":"name","target_field":"label"}},{"set":{"field":"kind","value":"part"}},{"remove":{"field":"unused","ignore_missing":true}}]})
}

#[tokio::test]
async fn persist_simulate_ingest_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", PATH, pipeline()).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(ok(&api, "GET", PATH, "").await["clean"], pipeline());
    let expected = json!({"label":"café","kind":"part"});
    let docs = json!([{"_source":{"name":" CAFÉ "}},{"_source":{}}]);
    for method in ["GET", "POST"] {
        for (path, body) in [
            (
                "/_ingest/pipeline/_simulate",
                json!({"pipeline":pipeline(),"docs":docs}),
            ),
            ("/_ingest/pipeline/clean/_simulate", json!({"docs":docs})),
        ] {
            let result = ok(&api, method, path, body).await;
            assert!(result.get("pipeline").is_none());
            assert_eq!(result["docs"][0]["doc"]["_source"], expected);
            assert!(result["docs"][1]["error"].is_object());
        }
    }
    let url = "/items/_doc/1?pipeline=clean&refresh=true";
    assert_eq!(
        call(&api, "PUT", url, json!({"name":" CAFÉ ","unused":2}))
            .await
            .0,
        201
    );
    assert_eq!(call(&api, "PUT", url, json!({})).await.0, 400);
    assert_eq!(ok(&api, "GET", "/items/_source/1", "").await, expected);
    ok(&api, "DELETE", PATH, "").await;
    assert_eq!(call(&api, "GET", PATH, "").await.0, 404);
    assert_eq!(call(&api, "PUT", url, json!({"name":"other"})).await.0, 400);
    assert_eq!(ok(&api, "GET", "/items/_source/1", "").await, expected);
}
#[tokio::test]
async fn invalid_changes_never_replace_a_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", PATH, pipeline()).await;
    for processor in [
        json!({"script":{"source":"noop"}}),
        json!({"set":{"field":"_index","value":"other"}}),
        json!({"set":{"field":"id","value":"{{key}}"}}),
        json!({"trim":{"field":"a.b"}}),
        json!({"remove":{"field":"x","if":"true"}}),
    ] {
        assert_eq!(
            call(&api, "PUT", PATH, json!({"processors":[processor]}))
                .await
                .0,
            400
        );
    }
    assert_eq!(
        ok(&api, "GET", "/_ingest/pipeline", "").await["clean"],
        pipeline()
    );
    for url in [
        "/items/_doc/a?pipeline=clean&pipeline=clean",
        "/items/_doc/a?pipeline=clean&bogus=1",
        "/items/_bulk?pipeline=clean",
    ] {
        assert_eq!(call(&api, "PUT", url, json!({"name":"ok"})).await.0, 400);
    }
    assert_eq!(call(&api, "GET", "/items", "").await.0, 404);
}

#[tokio::test]
async fn bulk_transform_is_bounded_and_excludes_failed_items_from_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", PATH, pipeline()).await;
    let url = "/items/_bulk?pipeline=clean";
    let rows = concat!(
        "{\"index\":{\"_id\":\"a\"}}\n{\"name\":\" X \"}\n",
        "{\"create\":{\"_id\":\"b\"}}\n{\"ignored\":true}\n",
        "{\"index\":{\"_id\":\"c\"}}\n{\"name\":\" Y \"}\n",
    );
    assert_eq!(call(&api, "POST", url, rows).await.0, 400);
    assert_eq!(
        call(&api, "PUT", "/items/_doc/start", json!({"kind":"seed"}))
            .await
            .0,
        201
    );
    for suffix in ["&pipeline=clean", "&unknown=1"] {
        assert_eq!(
            call(&api, "POST", &format!("{url}{suffix}"), rows).await.0,
            400
        );
    }
    let body = ok(&api, "PUT", url, rows).await;
    assert_eq!(body["errors"], true);
    let items = &body["items"];
    assert_eq!(items[0]["index"]["status"], 201);
    assert_eq!(items[1]["create"]["status"], 400);
    assert_eq!(
        items[2]["index"]["_seq_no"].as_u64().unwrap(),
        items[0]["index"]["_seq_no"].as_u64().unwrap() + 1
    );
    let mapping = ok(&api, "GET", "/items/_mapping", "").await;
    let props = &mapping["items"]["mappings"]["properties"];
    assert!(props.get("label").is_some());
    assert!(props.get("ignored").is_none() && props.get("name").is_none());
    let steps: Vec<_> = (0..12)
        .map(|i| json!({"set":{"field":format!("x{i}"),"value":"x".repeat(900)}}))
        .collect();
    ok(&api, "PUT", PATH, json!({"processors":steps})).await;
    let large: String = (0..800)
        .map(|i| format!("{{\"index\":{{\"_id\":\"big{i}\"}}}}\n{{}}\n"))
        .collect();
    assert_eq!(call(&api, "POST", url, large).await.0, 413);
    assert_eq!(call(&api, "GET", "/items/_doc/big0", "").await.0, 404);
}
