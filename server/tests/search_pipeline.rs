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
const PATH: &str = "/_search/pipeline/clean";
const SEARCH: &str = "/tickets/_search?search_pipeline=clean";
fn definition(term: Value) -> Value {
    json!({"request_processors":[{"filter_query":{"query":{"term":term}}}]})
}
async fn fixture(api: &Router) {
    ok(api,"PUT","/tickets",json!({"mappings":{"properties":{"team":{"type":"keyword"},"status":{"type":"keyword"},"open":{"type":"boolean"},"year":{"type":"long"},"body":{"type":"text"},"point":{"type":"knn_vector","dimension":2}}}})).await;
    for (id, team, status, open, year) in [
        (1, "a", "new", true, 2025),
        (2, "a", "closed", false, 2024),
        (3, "b", "new", true, 2025),
    ] {
        assert_eq!(
            call(
                api,
                "PUT",
                &format!("/tickets/_doc/{id}"),
                json!({"team":team,"status":status,"open":open,"year":year,"body":"example","point":[id,0]})
            )
            .await
            .0,
            201
        );
    }
}
async fn check(api: &Router, body: Value, ids: &[&str]) {
    let result = ok(api, "POST", SEARCH, body).await;
    let hits = &result["hits"];
    assert_eq!(hits["total"]["value"], ids.len());
    let mut actual = hits["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    actual.sort();
    assert_eq!(actual, ids);
}
#[tokio::test]
async fn separate_local_catalog_survives_replacement_restart_and_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let ingest = json!({"processors":[{"trim":{"field":"team"}}]});
    ok(&api, "PUT", "/_ingest/pipeline/clean", &ingest).await;
    ok(&api, "PUT", PATH, definition(json!({"team":"a"}))).await;
    check(&api, json!({}), &["1", "2"]).await;
    ok(&api, "PUT", PATH, definition(json!({"year":2024}))).await;
    check(&api, json!({}), &["2"]).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", PATH, "").await["clean"],
        definition(json!({"year":2024}))
    );
    assert_eq!(
        ok(&api, "GET", "/_search/pipeline", "").await["clean"],
        definition(json!({"year":2024}))
    );
    check(&api, json!({}), &["2"]).await;
    ok(&api, "DELETE", PATH, "").await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "GET", PATH, "").await.0, 404);
    assert_eq!(call(&api, "GET", SEARCH, "").await.0, 400);
    assert_eq!(
        ok(&api, "GET", "/_ingest/pipeline/clean", "").await["clean"],
        ingest
    );
}
#[tokio::test]
async fn filter_intersects_queries_and_applies_to_aggregations() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    ok(&api, "PUT", PATH, definition(json!({"team":"a"}))).await;
    check(&api, json!({"query":{"term":{"team":"b"}}}), &[]).await;
    check(
        &api,
        json!({"query":{"bool":{"must_not":{"term":{"status":"new"}}}}}),
        &["2"],
    )
    .await;
    for extra in [
        json!({}),
        json!({"minimum_should_match":0}),
        json!({"minimum_should_match":1}),
    ] {
        let mut b = extra;
        b["should"] = json!([{"term":{"status":"new"}}]);
        check(&api, json!({"query":{"bool":b}}), &["1"]).await;
    }
    check(
        &api,
        json!({"query":{"bool":{"must":{"match_all":{}},"should":{"term":{"status":"new"}}}}}),
        &["1", "2"],
    )
    .await;
    let response = ok(
        &api,
        "GET",
        &format!("{SEARCH}&typed_keys=true"),
        json!({"size":0,"aggs":{"years":{"sum":{"field":"year"}}}}),
    )
    .await;
    assert_eq!(response["aggregations"]["sum#years"]["value"], 4049);
    assert_eq!(response["hits"]["total"]["value"], 2);
    assert_eq!(
        ok(&api, "GET", "/tickets/_search", "").await["hits"]["total"]["value"],
        3
    );
    ok(&api, "PUT", PATH, definition(json!({"open":true}))).await;
    check(&api, json!({}), &["1", "3"]).await;
}
#[tokio::test]
async fn invalid_requests_never_fall_back_to_unfiltered_search() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    ok(&api, "PUT", PATH, definition(json!({"team":"a"}))).await;
    for term in [
        json!({}),
        json!({"team":"b","year":2025}),
        json!({"team":["a"]}),
        json!({"team":null}),
        json!({"team":{"value":"a"}}),
        json!({"year":2.5}),
    ] {
        assert_eq!(call(&api, "PUT", PATH, definition(term)).await.0, 400);
    }
    check(&api, json!({}), &["1", "2"]).await;
    for path in [
        "/tickets/_search?search_pipeline=clean&search_pipeline=clean",
        "/tickets/_count?search_pipeline=clean",
        "/tickets/_search?search_pipeline=_none",
        "/tickets/_search?search_pipeline=clean&ignored=x",
    ] {
        assert_eq!(call(&api, "GET", path, "").await.0, 400);
    }
    let nearest = json!({"query":{"knn":{"point":{"k":1,"vector":[3,0]}}}});
    let raw = ok(&api, "POST", "/tickets/_search", &nearest).await;
    assert_eq!(raw["hits"]["hits"][0]["_id"], "3");
    for body in [json!({"query":{}}), nearest, json!({"search_pipeline":{}})] {
        assert_eq!(call(&api, "POST", SEARCH, body).await.0, 400);
    }
    for term in [
        json!({"missing":"a"}),
        json!({"body":"a"}),
        json!({"team":2}),
    ] {
        ok(&api, "PUT", PATH, definition(term)).await;
        assert_eq!(call(&api, "GET", SEARCH, "").await.0, 400);
    }
    drop(api);
    std::fs::write(dir.path().join(".search-pipelines.json"), b"{").unwrap();
    assert!(app(dir.path()).is_err());
}

#[tokio::test]
async fn follower_rejects_changes_to_local_pipeline_definitions() {
    use rustsearch_server::replicated_app;
    let data = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let primary = tempfile::tempdir().unwrap();
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    assert_eq!(
        call(&api, "PUT", PATH, definition(json!({"team":"a"})))
            .await
            .0,
        403
    );
    assert_eq!(call(&api, "DELETE", PATH, "").await.0, 403);
    assert!(!data.path().join(".search-pipelines.json").exists());
}
