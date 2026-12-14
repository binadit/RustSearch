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

#[tokio::test]
async fn one_pipeline_keeps_positions_and_skips_failed_items_without_deleting() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    call(
        &api,
        "PUT",
        "/_ingest/pipeline/clean",
        r#"{"processors":[{"convert":{"field":"n","type":"long"}}]}"#,
        200,
    )
    .await;
    for name in ["blue", "green"] {
        call(
            &api,
            "PUT",
            &format!("/{name}/_doc/existing"),
            r#"{"n":99}"#,
            201,
        )
        .await;
    }
    let body = concat!(
        "{\"create\":{\"_index\":\"green\",\"_id\":\"bad\"}}\n{\"n\":\"x\"}\n",
        "{\"index\":{\"_index\":\"blue\",\"_id\":\"a\"}}\n{\"n\":\"1\"}\n",
        "{\"index\":{\"_index\":\"green\",\"_id\":\"existing\"}}\n{}\n",
        "{\"delete\":{\"_index\":\"blue\",\"_id\":\"existing\"}}\n",
        "{\"create\":{\"_index\":\"green\",\"_id\":\"a\"}}\n{\"n\":\"2\"}\n",
    );
    let path = "/_bulk?refresh=wait_for&pipeline=clean";
    let result = call(&api, "POST", path, body, 200).await;
    assert_eq!(result["errors"], true);
    let rows = result["items"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    for (row, (op, status)) in rows.iter().zip([
        ("create", 400),
        ("index", 201),
        ("index", 400),
        ("delete", 200),
        ("create", 201),
    ]) {
        assert_eq!(row[op]["status"], status);
        if status == 400 {
            assert!(row[op]["error"].is_object());
            assert!(row[op].get("_seq_no").is_none());
        }
    }
    for (name, n) in [("blue", 1), ("green", 2)] {
        assert_eq!(
            call(&api, "GET", &format!("/{name}/_doc/a"), "", 200).await["_source"]["n"],
            n
        );
    }
    assert_eq!(
        call(&api, "GET", "/green/_doc/existing", "", 200).await["_source"]["n"],
        99
    );
    call(&api, "GET", "/blue/_doc/existing", "", 404).await;
    call(&api, "GET", "/green/_doc/bad", "", 404).await;
    // Both targets fail, but the result must still include both errors.
    let all_bad = concat!(
        "{\"index\":{\"_index\":\"blue\",\"_id\":\"x\"}}\n{}\n",
        "{\"create\":{\"_index\":\"green\",\"_id\":\"x\"}}\n{}\n",
    );
    let failed = call(&api, "PUT", path, all_bad, 200).await;
    assert_eq!(failed["errors"], true);
    assert_eq!(failed["items"].as_array().unwrap().len(), 2);
    assert_eq!(failed["items"][0]["index"]["status"], 400);
    assert_eq!(failed["items"][1]["create"]["status"], 400);
}

#[tokio::test]
async fn global_pipeline_checks_all_targets_even_when_their_processors_fail() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    call(
        &api,
        "PUT",
        "/_ingest/pipeline/clean",
        r#"{"processors":[{"convert":{"field":"n","type":"long"}}]}"#,
        200,
    )
    .await;
    call(
        &api,
        "PUT",
        "/blue/_alias/live",
        r#"{"is_write_index":true}"#,
        200,
    )
    .await;
    call(&api,"PUT","/_index_template/feed",r#"{"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"}}}}}"#,200).await;
    call(&api, "PUT", "/_data_stream/events", "", 200).await;
    let mapping = json!({"mappings":{"_meta":{"rustsearch_import_id":"a".repeat(64)},"properties":{"n":{"type":"long"}}}});
    call(&api, "PUT", "/owned", &mapping.to_string(), 200).await;
    let prefix = "{\"index\":{\"_index\":\"blue\",\"_id\":\"1\"}}\n{\"n\":\"1\"}\n";
    let path = "/_bulk?pipeline=clean";
    for (name, expected) in [
        ("events", 400),
        ("live", 400),
        ("owned", 400),
        ("absent", 404),
        ("blue", 400),
    ] {
        let row = json!({"create":{"_index":name,"_id":"1"}});
        call(
            &api,
            "PUT",
            path,
            &format!("{prefix}{row}\n{{}}\n"),
            expected,
        )
        .await;
    }
    for suffix in ["&pipeline=clean", "&refresh=invalid", "&unknown=1"] {
        call(&api, "POST", &format!("{path}{suffix}"), prefix, 400).await;
    }
    let bad = json!({"index":{"_index":"green","_id":"b","pipeline":"clean"}});
    call(&api, "PUT", path, &format!("{prefix}{bad}\n{{}}\n"), 400).await;
    call(&api, "GET", "/blue/_doc/1", "", 404).await;
}

#[tokio::test]
async fn expanded_request_limit_is_shared_before_any_commit() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    call(&api, "PUT", "/blue/_doc/keep", r#"{"n":1}"#, 201).await;
    let steps: Vec<_> = (0..12)
        .map(|i| json!({"set":{"field":format!("x{i}"),"value":"x".repeat(900)}}))
        .collect();
    call(
        &api,
        "PUT",
        "/_ingest/pipeline/grow",
        &json!({"processors":steps}).to_string(),
        200,
    )
    .await;
    let mut batch = String::from("{\"delete\":{\"_index\":\"blue\",\"_id\":\"keep\"}}\n");
    for name in ["blue", "green"] {
        for n in 0..400 {
            let item = json!({"index":{"_index":name,"_id":n.to_string()}});
            batch.push_str(&format!("{item}\n{{}}\n"));
        }
    }
    call(&api, "POST", "/_bulk?pipeline=grow", &batch, 413).await;
    assert_eq!(
        call(&api, "GET", "/blue/_doc/keep", "", 200).await["_source"]["n"],
        1
    );
}
