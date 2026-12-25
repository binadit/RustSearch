use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{ScopedGrant, app};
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
async fn one_shard_per_index_and_one_row_per_segment() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "GET", "/_cat/shards?format=json", "").await,
        (200, json!([]))
    );
    for (path, body) in [
        ("/b/_doc/1", r#"{"n":1}"#),
        ("/b/_doc/2", r#"{"n":2}"#),
        ("/a/_doc/1", r#"{"n":1}"#),
    ] {
        assert_eq!(call(&api, "PUT", path, body).await.0, 201);
    }
    assert_eq!(call(&api, "PUT", "/b/_alias/live", "").await.0, 200);
    let row = |index: &str, docs: &str| json!({"index":index,"shard":"0","prirep":"p","state":"STARTED","docs":docs,"node":"RustSearch"});
    assert_eq!(
        call(&api, "GET", "/_cat/shards?format=json", "").await,
        (200, json!([row("a", "1"), row("b", "2")]))
    );
    for name in ["b", "live"] {
        let path = format!("/_cat/shards/{name}?format=json&h=i,d,st");
        assert_eq!(
            call(&api, "GET", &path, "").await,
            (200, json!([{"i":"b","d":"2","st":"STARTED"}]))
        );
    }

    // The table and the segment inventory describe the same segments.
    let inventory = call(&api, "GET", "/b/_segments", "").await.1;
    let known = &inventory["indices"]["b"]["shards"]["0"][0]["segments"];
    let (status, rows) = call(&api, "GET", "/_cat/segments/b?format=json&bytes=b", "").await;
    assert_eq!(status, 200);
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), known.as_object().unwrap().len());
    assert!(!rows.is_empty());
    for row in rows {
        let segment = &known[row["segment"].as_str().unwrap()];
        assert_eq!(
            row,
            &json!({"index":"b","shard":"0","prirep":"p","segment":row["segment"],
                "docs.count":segment["num_docs"].to_string(),"docs.deleted":segment["deleted_docs"].to_string(),
                "size":segment["size_in_bytes"].to_string(),"searchable":"true"})
        );
    }
    let short = call(&api, "GET", "/_cat/segments?h=si,index&format=json", "").await;
    assert!(
        short.1.as_array().unwrap().iter().all(|row| {
            let size = row["si"].as_str().unwrap();
            size.ends_with("kb") || size.trim_end_matches('b').parse::<u32>().is_ok()
        }),
        "{short:?}"
    );

    for (path, status) in [
        ("/_cat/health", 400),
        ("/_cat/health?format=json&h=pending_tasks", 400),
        ("/_cat/health?format=json&ts=no", 400),
        ("/_cat/nodes?format=json&h=ip", 400),
        ("/_cat/master", 400),
        ("/_cat/plugins", 400),
        ("/_cat/pending_tasks?format=json&ts=true", 400),
        ("/_cluster/settings?flat_settings=true", 400),
        ("/_cluster/pending_tasks?local=true", 400),
        ("/_cat/health?format=json&ts=false&h=epoch", 400),
        ("/_cat/shards", 400),
        ("/_cat/shards?format=text", 400),
        ("/_cat/shards?format=json&bytes=b", 400),
        ("/_cat/shards?format=json&h=store", 400),
        ("/_cat/shards/a,b?format=json", 400),
        ("/_cat/shards/none?format=json", 404),
        ("/_cat/segments?format=json&bytes=kb", 400),
        ("/_cat/segments?format=json&bytes=b&bytes=b", 400),
        ("/_cat/segments?format=json&bytes=b&bytes=kb", 400),
        ("/_cat/segments/none?format=json", 404),
    ] {
        assert_eq!(call(&api, "GET", path, "").await.0, status, "{path}");
    }
    for path in [
        "/_cat/health?format=json",
        "/_cat/shards?format=json",
        "/_cat/segments/a?format=json",
        "/_cat/nodes?format=json",
        "/_cluster/settings",
    ] {
        assert_eq!(call(&api, "GET", path, "{}").await.0, 400);
        let mut request = Request::get(path).body(Body::empty()).unwrap();
        request.extensions_mut().insert(ScopedGrant);
        let reply = api.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status().as_u16(), 403);
    }
}

#[tokio::test]
async fn health_counts_the_shards_of_one_name() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for name in ["a", "b"] {
        let mapping = r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#;
        assert_eq!(call(&api, "PUT", &format!("/{name}"), mapping).await.0, 200);
    }
    let row = call(&api, "GET", "/_cat/health?format=json&ts=false", "").await;
    assert_eq!(
        row,
        (
            200,
            json!([{"cluster":"rustsearch-local","status":"green","node.total":"1","node.data":"1","shards":"2",
                "pri":"2","relo":"0","init":"0","unassign":"0","active_shards_percent":"100.0%"}])
        )
    );
    let short = call(&api, "GET", "/_cat/health?format=json&h=t,st,sh,p,u", "").await;
    assert_eq!(short.1[0].as_object().unwrap().len(), 5);
    assert!(short.1[0]["t"].as_str().unwrap().parse::<u64>().unwrap() > 1_700_000_000);
    for (path, count) in [
        ("/_cluster/health", 2),
        ("/_cluster/health/a", 1),
        ("/_cluster/health/b?wait_for_status=yellow&timeout=500ms", 1),
        ("/_cluster/health?wait_for_status=green&timeout=60s", 2),
    ] {
        let (status, health) = call(&api, "GET", path, "").await;
        assert_eq!(status, 200, "{path}");
        for field in [
            "number_of_indices",
            "active_primary_shards",
            "active_shards",
        ] {
            assert_eq!(health[field], count, "{path} {field}");
        }
        for field in [
            "relocating_shards",
            "initializing_shards",
            "unassigned_shards",
        ] {
            assert_eq!(health[field], 0, "{path} {field}");
        }
        assert_eq!(health["status"], "green");
        assert_eq!(health["timed_out"], false);
        assert_eq!(health["active_shards_percent_as_number"], 100.0);
    }
    for (path, status) in [
        ("/_cluster/health/none", 404),
        ("/_cluster/health/a,b", 400),
        ("/_cluster/health?wait_for_status=red", 400),
        ("/_cluster/health?wait_for_nodes=2", 400),
        ("/_cluster/health?timeout=1", 400),
        ("/_cluster/health?timeout=1s&timeout=1s", 400),
    ] {
        assert_eq!(call(&api, "GET", path, "").await.0, status, "{path}");
    }
}
