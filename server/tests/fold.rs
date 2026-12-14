use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: Value, code: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        })
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        status,
        code,
        "{method} {path}: {}",
        String::from_utf8_lossy(&bytes)
    );
    if code == 413 {
        return Value::Null;
    }
    serde_json::from_slice(&bytes).unwrap()
}

fn mapping() -> Value {
    json!({"properties":{
    "name":{"type":"text","analyzer":"rs_fold_v1","fields":{"keyword":{"type":"keyword"}}},
    "plain":{"type":"text"}
    }})
}
async fn populate(api: &Router) {
    call(api, "PUT", "/docs", json!({"mappings":mapping()}), 200).await;
    call(
        api,
        "PUT",
        "/docs/_doc/1",
        json!({"name":"Café Straße","plain":"Voilà"}),
        201,
    )
    .await;
}
async fn search(api: &Router, query: Value, expected: u64) {
    let result = call(api, "POST", "/docs/_search", json!({"query":query}), 200).await;
    assert_eq!(result["hits"]["total"]["value"], expected, "{query}");
}
#[tokio::test]
async fn folded_fields_round_trip_preserving_keyword_and_source() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    populate(&api).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "GET", "/docs/_mapping", Value::Null, 200).await["docs"]["mappings"],
        mapping()
    );
    search(&api, json!({"match":{"name":"cafe"}}), 1).await;
    search(&api, json!({"match":{"plain":"voila"}}), 0).await;
    search(&api, json!({"term":{"name.keyword":"Café Straße"}}), 1).await;
    search(&api, json!({"term":{"name.keyword":"cafe strasse"}}), 0).await;
    let result=call(&api,"POST","/docs/_search",json!({"query":{"match":{"name":"strasse"}},"highlight":{"fields":{"name":{}},"encoder":"html","number_of_fragments":0}}),200).await;
    let hit = &result["hits"]["hits"][0];
    assert_eq!(hit["_source"]["name"], "Café Straße");
    assert_eq!(hit["highlight"]["name"][0], "Café <em>Straße</em>");
}
#[tokio::test]
async fn mixed_fields_use_each_analyzer_in_both_orders() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    populate(&api).await;
    for fields in [
        json!(["plain", "name^2"]),
        json!(["name", "plain"]),
        json!(["plain", "name"]),
    ] {
        search(
            &api,
            json!({"multi_match":{"fields":fields,"query":"CÁFE Voilà"}}),
            1,
        )
        .await;
        search(
            &api,
            json!({"multi_match":{"fields":fields,"query":"CÁFE Voila"}}),
            0,
        )
        .await;
    }
    for query in [
        json!({"match_phrase":{"name":"Cafe strasse"}}),
        json!({"match_phrase":{"name":{"query":"Cafe strasse","slop":1}}}),
        json!({"match_bool_prefix":{"name":"Café strâ"}}),
        json!({"match":{"name":{"query":"cafe strasse xyz","minimum_should_match":2}}}),
        json!({"prefix":{"name":"caf"}}),
        json!({"wildcard":{"name":"cafe*"}}),
        json!({"fuzzy":{"name":{"value":"cafex","fuzziness":1}}}),
    ] {
        search(&api, query, 1).await;
    }
    search(&api, json!({"prefix":{"name":"café"}}), 0).await;
    let result = call(
        &api,
        "POST",
        "/docs/_explain/1",
        json!({"query":{"match":{"name":"CAFE"}}}),
        200,
    )
    .await;
    assert_eq!(result["matched"], true);
}

#[tokio::test]
async fn fold_versions_survive_replication_restore_and_reindex() {
    use rustsearch_server::{replicated_app, restore_snapshot};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let api = app(&source).unwrap();
    populate(&api).await;
    call(
        &api,
        "POST",
        "/_reindex",
        json!({"source":{"index":"docs"},"dest":{"index":"copy"}}),
        200,
    )
    .await;
    drop(api);
    let feed = dir.path().join("feed");
    let _publisher = replicated_app(&source, Some(feed.clone()), None).unwrap();
    let follower = replicated_app(&dir.path().join("reader"), None, Some(feed.clone())).unwrap();
    let restored = dir.path().join("restored");
    restore_snapshot(&feed.join("current.rsnap"), &restored).unwrap();
    for api in [follower, app(&restored).unwrap()] {
        search(&api, json!({"match":{"name":"Cafe"}}), 1).await;
        assert_eq!(
            call(&api, "GET", "/copy/_mapping", Value::Null, 200).await["copy"]["mappings"],
            mapping()
        );
    }
}
#[tokio::test]
async fn global_and_field_analysis_use_original_offsets_and_exact_keyword_limits() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    populate(&api).await;
    let expected = json!({"tokens":[
    {"token":"strasse","position":0,"start_offset":3,"end_offset":9,"type":"<ALPHANUM>"},
    {"token":"aero","position":1,"start_offset":10,"end_offset":13,"type":"<ALPHANUM>"}
    ]});
    for (uri, mut request) in [
        ("/_analyze", json!({"analyzer":"rs_fold_v1"})),
        ("/docs/_analyze", json!({"analyzer":"rs_fold_v1"})),
        ("/docs/_analyze", json!({"field":"name"})),
    ] {
        request["text"] = json!("🐱 Straße Æro");
        assert_eq!(call(&api, "POST", uri, request, 200).await, expected);
    }
    let text = "a".repeat(8193);
    let result = call(
        &api,
        "POST",
        "/docs/_analyze",
        json!({"field":"name.keyword","text":text}),
        200,
    )
    .await;
    assert_eq!(result["tokens"], json!([]));
    call(&api, "PUT", "/docs/_doc/2", json!({"name":text}), 201).await;
    call(
        &api,
        "PUT",
        "/docs/_doc/3",
        json!({"name.keyword":"no"}),
        400,
    )
    .await;
    call(
        &api,
        "POST",
        "/docs/_search",
        json!({"aggs":{"a":{"terms":{"field":"name"}}}}),
        400,
    )
    .await;
    call(
        &api,
        "POST",
        "/docs/_search",
        json!({"query":{"term":{"name":"cafe"}}}),
        400,
    )
    .await;
    for spec in [
        json!({"type":"text","analyzer":"unknown"}),
        json!({"type":"text","analyzer":null}),
        json!({"type":"text","search_analyzer":"rs_fold_v1"}),
        json!({"type":"keyword","analyzer":"rs_fold_v1"}),
        json!({"type":"rs_fold_v1"}),
    ] {
        call(
            &api,
            "PUT",
            "/invalid",
            json!({"mappings":{"properties":{"n":spec}}}),
            400,
        )
        .await;
    }
}
#[tokio::test]
async fn stream_template_retains_folded_analyzer_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mut schema = mapping();
    schema["properties"]["@timestamp"] = json!({"type":"date"});
    call(
        &api,
        "PUT",
        "/_component_template/names",
        json!({"template":{"mappings":schema}}),
        200,
    )
    .await;
    call(
        &api,
        "PUT",
        "/_index_template/logs",
        json!({"index_patterns":["events*"],"data_stream":{},"composed_of":["names"]}),
        200,
    )
    .await;
    drop(api);
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/_data_stream/events", Value::Null, 200).await;
    call(
        &api,
        "POST",
        "/events/_doc",
        json!({"@timestamp":"2026-01-02T03:04:05.123Z","name":"Café"}),
        201,
    )
    .await;
    drop(api);
    let api = app(dir.path()).unwrap();
    let result = call(
        &api,
        "POST",
        "/events/_search",
        json!({"query":{"match":{"name":"cafe"}}}),
        200,
    )
    .await;
    assert_eq!(result["hits"]["total"]["value"], 1);
}
