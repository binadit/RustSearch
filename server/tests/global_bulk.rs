use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{app, replicated_app};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str, expected: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(
            "content-type",
            if path.contains("_bulk") {
                "application/x-ndjson"
            } else {
                "application/json"
            },
        )
        .body(Body::from(body.to_owned()))
        .unwrap();
    let result = api.clone().oneshot(request).await.unwrap();
    let status = result.status();
    let bytes = to_bytes(result.into_body(), 1024 * 1024).await.unwrap();
    let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(status, expected, "{method} {path}: {data}");
    data
}

async fn setup(api: &Router) {
    for index in ["blue", "green"] {
        call(
            api,
            "PUT",
            &format!("/{index}"),
            r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#,
            200,
        )
        .await;
    }
}

#[tokio::test]
async fn cross_index_order_partial_failures_and_generated_ids() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let batch = r#"{"index":{"_index":"green","_id":"a"}}
{"n":1}
{"create":{"_index":"blue","_id":"a"}}
{"n":2}
{"index":{"_index":"green","_id":"bad"}}
{"n":"invalid"}
{"delete":{"_index":"blue","_id":"absent"}}
{"create":{"_index":"green"}}
{"n":3}
"#;
    let result = call(&api, "POST", "/_bulk?refresh=wait_for", batch, 200).await;
    assert_eq!(result["errors"], true);
    let rows = result["items"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    for (i, (op, target, status)) in [
        ("index", "green", 201),
        ("create", "blue", 201),
        ("index", "green", 400),
        ("delete", "blue", 404),
        ("create", "green", 201),
    ]
    .iter()
    .enumerate()
    {
        let row = &rows[i][op];
        assert_eq!(row["_index"], *target);
        assert_eq!(row["status"], *status);
    }
    assert_eq!(
        rows[2]["index"]["error"]["type"],
        "mapper_parsing_exception"
    );
    let generated = &rows[4]["create"];
    let path = format!("/green/_doc/{}", generated["_id"].as_str().unwrap());
    let doc = call(&api, "GET", &path, "", 200).await;
    assert_eq!(doc["_source"]["n"], 3);
    assert_eq!(doc["_seq_no"], generated["_seq_no"]);
    call(&api, "GET", "/green/_doc/bad", "", 404).await;
}

#[tokio::test]
async fn retries_do_not_overwrite_newer_documents() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let first = call(&api, "PUT", "/blue/_doc/a", r#"{"n":1}"#, 201).await;
    let meta = json!({"index":{"_index":"blue","_id":"a","if_seq_no":first["_seq_no"],"if_primary_term":first["_primary_term"]}});
    let batch = format!("{meta}\n{{\"n\":2}}\n")
        + r#"{"index":{"_index":"green","_id":"a","version_type":"external","version":8}}
{"n":3}
{"create":{"_index":"blue","_id":"b"}}
{"n":4}
"#;
    let result = call(&api, "PUT", "/_bulk?refresh=true", &batch, 200).await;
    assert_eq!(result["errors"], false);
    assert_eq!(result["items"][0]["index"]["status"], 200);
    assert_eq!(result["items"][1]["index"]["_version"], 8);
    let retry = batch.to_owned() + "{\"delete\":{\"_index\":\"green\",\"_id\":\"b\"}}\n";
    let result = call(&api, "POST", "/_bulk?refresh=false", &retry, 200).await;
    assert_eq!(result["errors"], true);
    for (i, op) in ["index", "index", "create"].iter().enumerate() {
        assert_eq!(result["items"][i][op]["status"], 409);
    }
    assert_eq!(result["items"][3]["delete"]["status"], 404);
    assert_eq!(
        call(&api, "GET", "/blue/_doc/a", "", 200).await["_version"],
        2
    );
    assert_eq!(
        call(&api, "GET", "/green/_doc/a", "", 200).await["_version"],
        8
    );
}

#[tokio::test]
async fn validate_entire_envelope_and_resolve_targets_before_first_write() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    call(
        &api,
        "POST",
        "/_aliases",
        r#"{"actions":[{"add":{"index":"blue","alias":"live"}}]}"#,
        200,
    )
    .await;
    let mapping = json!({"mappings":{"_meta":{"rustsearch_import_id":"a".repeat(64)},"properties":{"n":{"type":"long"}}}});
    call(&api, "PUT", "/owned", &mapping.to_string(), 200).await;
    let prefix = "{\"index\":{\"_index\":\"blue\",\"_id\":\"a\"}}\n{\"n\":1}\n";
    for (target, status) in [("live", 400), ("owned", 400), ("unknown", 404), ("*", 400)] {
        let batch = format!(
            "{prefix}{}\n",
            json!({"delete":{"_index":target,"_id":"b"}})
        );
        call(&api, "POST", "/_bulk", &batch, status).await;
    }
    for tail in [
        json!({"delete":{"_id":"b"}}),
        json!({"delete":{"_index":"blue","_id":"a"}}),
        json!({"delete":{"_index":"green","_id":"x".repeat(513)}}),
        json!({"delete":{"_index":"green","_id":"b","if_seq_no":1}}),
        json!({"update":{"_index":"green","_id":"b"}}),
        json!({"index":{"_index":"green","_id":"b"}}),
    ] {
        call(&api, "PUT", "/_bulk", &format!("{prefix}{tail}\n"), 400).await;
    }
    for query in [
        "refresh=true&refresh=true",
        "pipeline=x",
        "refresh=bad",
        "version=1",
    ] {
        call(&api, "POST", &format!("/_bulk?{query}"), prefix, 400).await;
    }
    for (key, value) in [
        ("x-rustsearch-import-id", "a".repeat(64)),
        ("origin", "http://localhost".into()),
    ] {
        let req = Request::builder()
            .method("POST")
            .uri("/_bulk")
            .header(key, value)
            .body(Body::from(prefix))
            .unwrap();
        assert_eq!(api.clone().oneshot(req).await.unwrap().status(), 400);
    }
    call(&api, "GET", "/unknown", "", 404).await;
    call(&api, "GET", "/blue/_doc/a", "", 404).await;
}

#[tokio::test]
async fn total_item_limit_applies_across_targets() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let mut batch = String::new();
    for i in 0..10001 {
        let index = if i % 2 == 0 { "blue" } else { "green" };
        batch.push_str(&format!(
            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{i}\"}}}}\n{{\"n\":1}}\n"
        ));
    }
    let result = call(&api, "POST", "/_bulk", &batch, 400).await;
    assert!(
        result["error"]["reason"]
            .as_str()
            .unwrap()
            .contains("10000")
    );
    call(&api, "GET", "/blue/_doc/0", "", 404).await;
}

#[tokio::test]
async fn replica_refuses_global_writes_before_target_lookup() {
    let data = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let primary = tempfile::tempdir().unwrap();
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    let batch = "{\"delete\":{\"_index\":\"missing\",\"_id\":\"a\"}}\n";
    for method in ["PUT", "POST"] {
        let error = call(&api, method, "/_bulk", batch, 403).await;
        assert_eq!(error["error"]["type"], "cluster_block_exception");
    }
}
