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
    "plain":{"type":"text"},
    "nl":{"type":"text","analyzer":"rs_nl_stem_v1","fields":{"keyword":{"type":"keyword"}}},
    "en":{"type":"text","analyzer":"rs_en_stem_v1"}
    }})
}
async fn populate(api: &Router) {
    call(api, "PUT", "/docs", json!({"mappings":mapping()}), 200).await;
    call(
        api,
        "PUT",
        "/docs/_doc/1",
        json!({"name":"Café Straße","plain":"Voilà","nl":"Boeken planten","en":"Running shoes"}),
        201,
    )
    .await;
}
async fn search(api: &Router, query: Value, expected: u64) {
    let result = call(api, "POST", "/docs/_search", json!({"query":query}), 200).await;
    assert_eq!(result["hits"]["total"]["value"], expected, "{query}");
}

#[tokio::test]
async fn profile_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    populate(&api).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "GET", "/docs/_mapping", Value::Null, 200).await["docs"]["mappings"],
        mapping()
    );
    search(&api, json!({"match_phrase":{"nl":"boek plant"}}), 1).await;
    search(&api, json!({"match_phrase":{"en":"run shoe"}}), 1).await;
}

#[tokio::test]
async fn combine_four_analyzers_without_changing_exact_fields_or_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    populate(&api).await;
    for fields in [
        json!(["plain", "name", "nl^2", "en"]),
        json!(["en^2", "nl", "name", "plain"]),
    ] {
        search(
            &api,
            json!({"multi_match":{"fields":fields,"query":"Voilà Cafe boek run"}}),
            1,
        )
        .await;
        search(
            &api,
            json!({"multi_match":{"fields":fields,"query":"Voila Cafe boek run"}}),
            0,
        )
        .await;
    }
    for query in [
        json!({"match_phrase":{"nl":{"query":"boek plant","slop":1}}}),
        json!({"match_bool_prefix":{"nl":"boek pl"}}),
        json!({"match":{"en":{"query":"run shoe missing","minimum_should_match":2}}}),
        json!({"term":{"nl.keyword":"Boeken planten"}}),
    ] {
        search(&api, query, 1).await;
    }
    search(&api, json!({"term":{"nl.keyword":"boek plant"}}), 0).await;
    let hit=call(&api,"POST","/docs/_search",json!({"query":{"match":{"en":"run"}},"highlight":{"fields":{"en":{}},"encoder":"html","number_of_fragments":0}}),200).await;
    assert_eq!(
        hit["hits"]["hits"][0]["highlight"]["en"][0],
        "<em>Running</em> shoes"
    );
    let suggestion = call(
        &api,
        "POST",
        "/docs/_search",
        json!({"size":0,"suggest":{"s":{"text":"Boeken","term":{"field":"nl"}}}}),
        200,
    )
    .await;
    assert_eq!(suggestion["suggest"]["s"][0]["text"], "boek");
    for (field, analyzer, word, stem) in [
        ("en", "rs_en_stem_v1", "Running", "run"),
        ("nl", "rs_nl_stem_v1", "Boeken", "boek"),
    ] {
        let text = format!("🐱 {word} {} {word}", "x".repeat(40));
        let tokens = call(
            &api,
            "POST",
            "/_analyze",
            json!({"analyzer":analyzer,"text":text}),
            200,
        )
        .await;
        assert_eq!(tokens["tokens"][0]["token"], stem);
        assert_eq!(tokens["tokens"][0]["start_offset"], 3);
        assert_eq!(tokens["tokens"][0]["end_offset"], 3 + word.len());
        assert_eq!(tokens["tokens"][1]["position"], 2);
        assert_eq!(
            call(
                &api,
                "POST",
                "/docs/_analyze",
                json!({"field":field,"text":text}),
                200
            )
            .await,
            tokens
        );
        for spec in [
            json!({"type":analyzer}),
            json!({"type":"keyword","analyzer":analyzer}),
            json!({"type":"text","search_analyzer":analyzer}),
        ] {
            call(
                &api,
                "PUT",
                "/bad",
                json!({"mappings":{"properties":{"test":spec}}}),
                400,
            )
            .await;
        }
    }
}
#[tokio::test]
async fn language_profiles_survive_replication_restore_and_reindex() {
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
        search(&api, json!({"match":{"nl":"boek"}}), 1).await;
        search(&api, json!({"match":{"en":"run"}}), 1).await;
        assert_eq!(
            call(&api, "GET", "/copy/_mapping", Value::Null, 200).await["copy"]["mappings"],
            mapping()
        );
    }
}
