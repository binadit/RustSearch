use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{app, replicated_app};
use serde_json::{Value, json};
use std::fs;
use tower::ServiceExt;

const TEMPLATE: &str = "/_index_template/feed";
const STREAM: &str = "/_data_stream/events";
const BACKING: &str = ".ds-events-000001";
const META: &str = "index-.ds-events-000001/manifest.json";
const DOC: &str = r#"{"@timestamp":"2026-01-02T03:04:05.123Z","message":"ok"}"#;

async fn call(api: &Router, method: &str, url: &str, body: &str, status: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(url)
        .header(
            "content-type",
            if url.ends_with("_bulk") {
                "application/x-ndjson"
            } else {
                "application/json"
            },
        )
        .body(Body::from(body.to_owned()))
        .unwrap();
    let reply = api.clone().oneshot(request).await.unwrap();
    let code = reply.status();
    let value: Value =
        serde_json::from_slice(&to_bytes(reply.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{method} {url}: {value}");
    value
}

async fn install(api: &Router) {
    let definition = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"},"message":{"type":"keyword"}}}}});
    call(api, "PUT", TEMPLATE, &definition.to_string(), 200).await;
}

#[tokio::test]
async fn standalone_stream_restarts_with_exact_mapping_and_all_documents() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "GET", "/_data_stream", "", 200).await,
        json!({"data_streams":[]})
    );
    call(&api, "GET", STREAM, "", 404).await;
    call(&api, "PUT", STREAM, "", 400).await;
    install(&api).await;
    call(&api, "POST", "/events/_doc", DOC, 400).await;
    call(&api, "PUT", STREAM, "{}", 400).await;
    call(&api, "PUT", STREAM, "", 200).await;
    call(&api, "PUT", STREAM, "", 400).await;
    let metadata = call(&api, "GET", STREAM, "", 200).await;
    assert_eq!(
        metadata["data_streams"][0]["indices"][0]["index_name"],
        BACKING
    );
    assert_eq!(
        metadata["data_streams"][0]["timestamp_field"]["name"],
        "@timestamp"
    );
    assert_eq!(metadata["data_streams"][0]["template"], "feed");
    assert_eq!(
        call(&api, "GET", "/events/_mapping", "", 200).await[BACKING]["mappings"]["properties"]["@timestamp"]
            ["type"],
        "date"
    );
    call(&api, "POST", "/events/_doc", DOC, 201).await;
    call(&api, "PUT", "/events/_create/id", DOC, 201).await;
    call(&api, "PUT", "/events/_create/id", DOC, 409).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "GET", "/_data_stream", "", 200).await, metadata);
    let result = call(
        &api,
        "POST",
        "/events/_search",
        r#"{"query":{"range":{"@timestamp":{"gte":"2026-01-01"}}}}"#,
        200,
    )
    .await;
    assert_eq!(result["hits"]["total"]["value"], 2);
    for row in result["hits"]["hits"].as_array().unwrap() {
        assert_eq!(row["_index"], BACKING);
        assert_eq!(row["_source"], serde_json::from_str::<Value>(DOC).unwrap());
    }
}

#[tokio::test]
async fn stream_rejects_mutations_and_invalid_timestamps() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    for timestamp in [
        json!(null),
        json!(false),
        json!("2026-01-01"),
        json!("+2026-01-01"),
        json!("2026-01-01T12:00:00"),
        json!("2026-02-29T12:00:00Z"),
        json!("bad"),
        json!(123),
        json!(["2026-01-01T00:00:00Z"]),
    ] {
        call(
            &api,
            "POST",
            "/events/_doc",
            &json!({"@timestamp":timestamp}).to_string(),
            400,
        )
        .await;
    }
    call(&api, "POST", "/events/_doc", "{}", 400).await;
    for (method, path) in [
        ("PUT", "/events"),
        ("DELETE", "/events"),
        ("PUT", "/events/_doc/1"),
        ("DELETE", "/events/_doc/1"),
        ("POST", "/events/_update/1"),
        ("PUT", "/.ds-events-000001/_create/id"),
    ] {
        call(&api, method, path, DOC, 400).await;
    }
    let batch = format!(
        "{{\"create\":{{\"_id\":\"a\"}}}}\n{DOC}\n{{\"create\":{{\"_id\":\"b\"}}}}\n{{}}\n"
    );
    let result = call(&api, "PUT", "/events/_bulk", &batch, 200).await;
    assert_eq!(result["errors"], true);
    assert_eq!(result["items"][0]["create"]["status"], 201);
    assert_eq!(result["items"][1]["create"]["status"], 400);
    call(
        &api,
        "POST",
        "/events/_bulk",
        &format!("{{\"create\":{{\"_id\":\"c\"}}}}\n{DOC}\n{{\"delete\":{{\"_id\":\"a\"}}}}\n"),
        400,
    )
    .await;
    call(
        &api,
        "POST",
        "/_bulk",
        &format!("{{\"create\":{{\"_index\":\"events\",\"_id\":\"d\"}}}}\n{DOC}\n"),
        400,
    )
    .await;
    assert_eq!(
        call(&api, "GET", "/events/_count", "", 200).await["count"],
        1
    );
}

#[tokio::test]
async fn reject_corrupt_metadata_and_incompatible_replication() {
    let dir = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    drop(api);
    assert!(replicated_app(dir.path(), Some(feed.path().into()), None).is_err());
    assert!(replicated_app(dir.path(), None, Some(feed.path().into())).is_err());
    let auth = feed.path().join("test-auth");
    fs::write(&auth, b"").unwrap();
    assert!(
        rustsearch_server::failover_app(dir.path(), "127.0.0.1:0".parse().unwrap(), &auth).is_err()
    );
    assert!(!dir.path().join(".failover.json").exists());
    let path = dir.path().join(META);
    let good = fs::read(&path).unwrap();
    let mut broken: Value = serde_json::from_slice(&good).unwrap();
    broken["generation"] = json!(2);
    fs::write(&path, broken.to_string()).unwrap();
    assert!(app(dir.path()).is_err());
    fs::write(&path, good).unwrap();
    fs::create_dir(dir.path().join(".creating-orphan")).unwrap();
    let reopened = app(dir.path()).unwrap();
    call(&reopened, "GET", STREAM, "", 200).await;
}

#[tokio::test]
async fn disallow_removing_required_template_or_replacing_it_with_an_ordinary_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    call(&api, "DELETE", TEMPLATE, "", 400).await;
    let ordinary = json!({"index_patterns":["events*"],"template":{"mappings":{"properties":{"message":{"type":"keyword"}}}}});
    call(&api, "PUT", TEMPLATE, &ordinary.to_string(), 400).await;
    let updated = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"},"new":{"type":"long"}}}}});
    call(&api, "PUT", TEMPLATE, &updated.to_string(), 200).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    call(&api, "POST", "/events/_doc", DOC, 201).await;
    call(&api, "PUT", "/_data_stream/events2", "", 200).await;
    call(&api, "POST", "/events2/_doc", DOC, 400).await;
    assert_eq!(
        call(&api, "GET", "/_data_stream", "", 200).await["data_streams"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn stream_checks_the_transformed_timestamp_on_single_and_bulk_create() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    call(
        &api,
        "PUT",
        "/_ingest/pipeline/stamp",
        r#"{"processors":[{"rename":{"field":"observed","target_field":"@timestamp"}}]}"#,
        200,
    )
    .await;
    let doc = r#"{"observed":"2026-03-19T13:45:00+01:00","message":"test"}"#;
    call(&api, "PUT", "/events/_create/a?pipeline=stamp", doc, 201).await;
    let result=call(&api,"POST","/events/_bulk?pipeline=stamp",&format!("{{\"create\":{{\"_id\":\"b\"}}}}\n{doc}\n{{\"create\":{{\"_id\":\"c\"}}}}\n{{\"observed\":\"2025-01-01\"}}\n"),200).await;
    assert_eq!(result["items"][0]["create"]["status"], 201);
    assert_eq!(result["items"][1]["create"]["status"], 400);
    assert_eq!(
        call(&api, "GET", "/events/_count", "", 200).await["count"],
        2
    );
}

#[tokio::test]
async fn stream_stats_use_pinned_segments_and_maximum_event_time() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let global = "/_data_stream/_stats";
    let named = "/_data_stream/events/_stats";
    let empty = call(&api, "GET", global, "", 200).await;
    assert_eq!(
        empty,
        json!({"_shards":{"total":0,"successful":0,"failed":0},
        "data_stream_count":0,"backing_indices":0,"total_store_size_bytes":0,"data_streams":[]})
    );
    assert_eq!(
        call(&api, "GET", named, "", 404).await["error"]["type"],
        "index_not_found_exception"
    );
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    call(&api, "PUT", "/_data_stream/events2", "", 200).await;
    let initial = call(&api, "GET", named, "", 200).await;
    assert_eq!(initial["data_streams"][0]["maximum_timestamp"], 0);
    assert_eq!(initial["data_streams"][0]["store_size_bytes"], 0);
    call(
        &api,
        "POST",
        "/events/_doc",
        r#"{"@timestamp":"2026-01-02T04:04:05.123456+01:00"}"#,
        201,
    )
    .await;
    call(
        &api,
        "POST",
        "/events/_doc",
        r#"{"@timestamp":"2020-06-02T03:04:05Z"}"#,
        201,
    )
    .await;
    call(
        &api,
        "POST",
        "/events2/_doc",
        r#"{"@timestamp":"1967-01-02T03:04:05Z"}"#,
        201,
    )
    .await;
    let result = call(&api, "GET", named, "", 200).await;
    assert_eq!(result["data_stream_count"], 1);
    assert_eq!(result["data_streams"][0]["data_stream"], "events");
    assert_eq!(
        result["data_streams"][0]["maximum_timestamp"],
        1767323045123i64
    );
    assert_eq!(
        result["data_streams"][0]["store_size_bytes"],
        result["total_store_size_bytes"]
    );
    assert!(result["total_store_size_bytes"].as_u64().unwrap() > 0);
    drop(api);
    let api = app(dir.path()).unwrap();
    let all = call(&api, "GET", global, "", 200).await;
    assert_eq!(all["_shards"], json!({"total":2,"successful":2,"failed":0}));
    assert_eq!(all["data_stream_count"], 2);
    assert_eq!(all["backing_indices"], 2);
    assert_eq!(all["data_streams"][0], result["data_streams"][0]);
    assert_eq!(all["data_streams"][1]["maximum_timestamp"], 0);
    let total: u64 = all["data_streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["store_size_bytes"].as_u64().unwrap())
        .sum();
    assert_eq!(all["total_store_size_bytes"], total);
    for route in [named, global] {
        call(&api, "GET", route, "{}", 400).await;
        call(&api, "GET", &format!("{route}?human=true"), "", 400).await;
    }
    call(&api, "GET", "/_data_stream/*/_stats", "", 400).await;
}

#[tokio::test]
async fn delete_is_exact_durable_and_independent_of_recreated_names() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    for stream in ["events", "events2"] {
        call(&api, "PUT", &format!("/_data_stream/{stream}"), "", 200).await;
        call(&api, "PUT", &format!("/{stream}/_create/same"), DOC, 201).await;
    }
    let old =
        call(&api, "GET", STREAM, "", 200).await["data_streams"][0]["indices"][0]["index_uuid"]
            .clone();
    for path in [
        "/_data_stream/*",
        "/_data_stream/events,events2",
        "/_data_stream/events?expand_wildcards=all",
        "/_data_stream/%2e%2e",
    ] {
        call(&api, "DELETE", path, "", 400).await;
    }
    call(&api, "DELETE", STREAM, "{}", 400).await;
    call(&api, "DELETE", "/events", "", 400).await;
    let quarantine = dir
        .path()
        .join(format!(".retired-stream-{}", old.as_str().unwrap()));
    fs::create_dir(&quarantine).unwrap();
    call(&api, "DELETE", STREAM, "", 500).await;
    assert!(quarantine.is_dir());
    fs::remove_dir(&quarantine).unwrap();
    assert_eq!(
        call(&api, "GET", "/events/_count", "", 200).await["count"],
        1
    );
    for _ in 0..2 {
        assert_eq!(
            call(&api, "DELETE", STREAM, "", 200).await,
            json!({"acknowledged":true})
        );
    }
    assert!(quarantine.join("payload/manifest.json").is_file());
    call(&api, "GET", STREAM, "", 404).await;
    call(&api, "GET", "/events/_count", "", 404).await;
    call(&api, "POST", "/events/_doc", DOC, 400).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    call(&api, "GET", STREAM, "", 404).await;
    assert_eq!(
        call(&api, "GET", "/events2/_count", "", 200).await["count"],
        1
    );
    call(&api, "PUT", STREAM, "", 200).await;
    let fresh = call(&api, "GET", STREAM, "", 200).await;
    assert_ne!(fresh["data_streams"][0]["indices"][0]["index_uuid"], old);
    assert_eq!(
        call(&api, "GET", "/events/_count", "", 200).await["count"],
        0
    );
    call(&api, "PUT", "/events/_create/same", DOC, 201).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "GET", STREAM, "", 200).await, fresh);
    assert_eq!(
        call(&api, "GET", "/events/_count", "", 200).await["count"],
        1
    );
}

#[tokio::test]
async fn changed_manifest_blocks_delete_without_touching_data() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    let file = dir.path().join(META);
    let good = fs::read(&file).unwrap();
    let mut broken: Value = serde_json::from_slice(&good).unwrap();
    broken["uuid"] = json!("00000000000000000000000000000000");
    fs::write(&file, broken.to_string()).unwrap();
    call(&api, "DELETE", STREAM, "", 500).await;
    assert!(file.is_file());
    fs::write(&file, good).unwrap();
    call(&api, "GET", STREAM, "", 200).await;
}

async fn conditional(api: &Router, condition: &str) -> u16 {
    let request = Request::delete(STREAM)
        .header("if-match", condition)
        .body(Body::empty())
        .unwrap();
    api.clone()
        .oneshot(request)
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test]
async fn stale_delete_cannot_remove_a_replacement_stream() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    let token =
        call(&api, "GET", STREAM, "", 200).await["data_streams"][0]["indices"][0]["index_uuid"]
            .to_string();
    for invalid in ["*", "not-quoted", "W/\"weak\""] {
        assert_eq!(conditional(&api, invalid).await, 400);
    }
    let (a, b) = tokio::join!(conditional(&api, &token), conditional(&api, &token));
    assert!((a == 200 && b == 412) || (a == 412 && b == 200));
    assert_eq!(conditional(&api, &token).await, 412);
    call(&api, "PUT", STREAM, "", 200).await;
    assert_eq!(conditional(&api, &token).await, 412);
    call(&api, "GET", STREAM, "", 200).await;
}

#[tokio::test]
async fn overlapping_append_never_survives_retirement() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    let token =
        call(&api, "GET", STREAM, "", 200).await["data_streams"][0]["indices"][0]["index_uuid"]
            .to_string();
    let request = Request::put("/events/_create/concurrent")
        .header("content-type", "application/json")
        .body(Body::from(DOC))
        .unwrap();
    let (a, b) = tokio::join!(api.clone().oneshot(request), conditional(&api, &token));
    assert_eq!(b, 200);
    assert!(matches!(
        a.unwrap().status().as_u16(),
        201 | 400 | 409 | 503
    ));
    call(&api, "PUT", STREAM, "", 200).await;
    assert_eq!(
        call(&api, "GET", "/events/_count", "", 200).await["count"],
        0
    );
    call(&api, "PUT", "/events/_create/concurrent", DOC, 201).await;
}

#[tokio::test]
async fn stream_search_can_return_physical_tie_breaker() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let template = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"},"rank":{"type":"long"}}}}});
    call(&api, "PUT", TEMPLATE, &template.to_string(), 200).await;
    call(&api, "PUT", STREAM, "", 200).await;
    call(
        &api,
        "PUT",
        "/events/_create/a",
        r#"{"@timestamp":"2026-01-02T03:04:05.123Z","rank":7}"#,
        201,
    )
    .await;
    let query =
        r#"{"query":{"match_all":{}},"sort":[{"rank":"asc"},{"_id":"asc"},{"_index":"asc"}]}"#;
    let page = call(&api, "POST", "/events/_search", query, 200).await;
    assert_eq!(page["hits"]["hits"][0]["sort"], json!([7, "a", BACKING]));
}

async fn roll(
    api: &Router,
    option: Option<&str>,
    token: Option<&str>,
    uri: &str,
    body: &str,
    status: u16,
) -> Value {
    let mut r = Request::post(uri).header("content-type", "application/json");
    if let Some(flag) = option {
        r = r.header("x-rustsearch-stream-rollover", flag);
    }
    if let Some(id) = token {
        r = r.header("if-match", id);
    }
    let res = api
        .clone()
        .oneshot(r.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let code = res.status();
    let value: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{uri}: {value}");
    value
}
const ROLL: &str = "/events/_rollover";

#[tokio::test]
async fn stream_rollover_requires_an_exact_uuid_and_preserves_every_generation() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    call(&api, "PUT", "/events/_create/a", DOC, 201).await;
    let token =
        call(&api, "GET", STREAM, "", 200).await["data_streams"][0]["indices"][0]["index_uuid"]
            .to_string();
    for (flag, id) in [
        (None, None),
        (None, Some(token.as_str())),
        (Some("false"), Some(token.as_str())),
        (Some("true"), None),
    ] {
        roll(&api, flag, id, ROLL, "{}", 400).await;
    }
    roll(
        &api,
        Some("true"),
        Some(&token),
        ROLL,
        r#"{"conditions":{"max_docs":0}}"#,
        400,
    )
    .await;
    let dry = roll(&api, None, None, "/events/_rollover?dry_run=true", "", 200).await;
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["new_index"], ".ds-events-000002");
    let switched = roll(&api, Some("true"), Some(&token), ROLL, "{}", 200).await;
    assert_eq!(switched["rolled_over"], true);
    roll(&api, Some("true"), Some(&token), ROLL, "{}", 412).await;
    assert_eq!(conditional(&api, &token).await, 412);
    call(&api, "DELETE", STREAM, "", 400).await;
    let old = r#"{"@timestamp":"1969-12-31T23:59:59.999999Z","message":"earlier"}"#;
    assert_eq!(
        call(&api, "PUT", "/events/_create/a", old, 201).await["_index"],
        ".ds-events-000002"
    );
    drop(api);
    let api = app(dir.path()).unwrap();
    let streams = call(&api, "GET", STREAM, "", 200).await;
    assert_eq!(streams["data_streams"][0]["generation"], 2);
    let cat = call(
        &api,
        "GET",
        "/_cat/indices/events?format=json&h=i,dc",
        "",
        200,
    )
    .await;
    assert_eq!(
        cat,
        json!([{"i":BACKING,"dc":"1"},{"i":".ds-events-000002","dc":"1"}])
    );
    let next = streams["data_streams"][0]["indices"][1]["index_uuid"].to_string();
    let query = r#"{"sort":[{"@timestamp":"asc"},{"_id":"asc"},{"_index":"asc"}]}"#;
    let page = call(&api, "POST", "/events/_search", query, 200).await;
    assert_eq!(
        page["hits"]["hits"][0]["sort"],
        json!([-1, "a", ".ds-events-000002"])
    );
    for (label, expected) in [("ok", BACKING), ("earlier", ".ds-events-000002")] {
        let body = json!({"query":{"term":{"message":label}},"sort":[{"@timestamp":"desc"},{"_id":"asc"},{"_index":"asc"}]});
        let filtered = call(&api, "POST", "/events/_search", &body.to_string(), 200).await;
        assert_eq!(filtered["hits"]["total"]["value"], 1);
        assert_eq!(filtered["hits"]["hits"][0]["_index"], expected);
    }
    call(&api,"POST","/events/_search", r#"{"query":{"term":{"@timestamp":"2026-01-02T03:04:05.123Z"}},"sort":{"@timestamp":"desc"}}"#,400).await;
    assert_eq!(page["hits"]["hits"][1]["_index"], BACKING);
    call(&api, "POST", "/events/_search", "{}", 400).await;
    assert_eq!(
        call(&api, "GET", "/events/_count", "", 200).await["count"],
        2
    );
    roll(&api, Some("true"), Some(&next), ROLL, "", 200).await;
    let last =
        call(&api, "GET", STREAM, "", 200).await["data_streams"][0]["indices"][2]["index_uuid"]
            .to_string();
    assert_eq!(conditional(&api, &last).await, 200);
    drop(api);
    let api = app(dir.path()).unwrap();
    call(&api, "GET", STREAM, "", 404).await;
    call(&api, "PUT", STREAM, "", 200).await;
    assert_eq!(
        call(&api, "GET", "/events/_count", "", 200).await["count"],
        0
    );
}

#[tokio::test]
async fn changed_schema_prevents_rollover_and_competing_requests_cannot_skip_generations() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    install(&api).await;
    call(&api, "PUT", STREAM, "", 200).await;
    let token =
        call(&api, "GET", STREAM, "", 200).await["data_streams"][0]["indices"][0]["index_uuid"]
            .to_string();
    let changed = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"},"rank":{"type":"long"}}}}});
    call(&api, "PUT", TEMPLATE, &changed.to_string(), 200).await;
    roll(&api, Some("true"), Some(&token), ROLL, "", 400).await;
    install(&api).await;
    let attempt = || {
        api.clone().oneshot(
            Request::post(ROLL)
                .header("x-rustsearch-stream-rollover", "true")
                .header("if-match", token.as_str())
                .body(Body::empty())
                .unwrap(),
        )
    };
    let (a, b) = tokio::join!(attempt(), attempt());
    let mut codes = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    codes.sort();
    assert_eq!(codes, [200, 412]);
    assert_eq!(
        call(&api, "GET", STREAM, "", 200).await["data_streams"][0]["generation"],
        2
    );
}
