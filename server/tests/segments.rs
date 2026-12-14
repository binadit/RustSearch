use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, req: Request<Body>, code: u16) -> Value {
    let res = api.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), code);
    let bytes = to_bytes(res.into_body(), 65536).await.unwrap();
    if bytes.is_empty() || code == 413 {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

async fn get(api: &Router, url: &str) -> Value {
    call(api, Request::get(url).body(Body::empty()).unwrap(), 200).await
}

async fn put(api: &Router, url: &str, body: Value, code: u16) {
    let text = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    call(api, Request::put(url).body(Body::from(text)).unwrap(), code).await;
}

fn inspect(all: &Value, index: &str, live: u64) {
    let shard = &all["indices"][index]["shards"]["0"][0];
    let segments = shard["segments"].as_object().unwrap();
    assert_eq!(shard["num_search_segments"], segments.len());
    assert!(shard.get("num_committed_segments").is_none());
    assert!(shard.get("routing").is_none());
    let mut docs = 0;
    for (name, row) in segments {
        assert_eq!(name.len(), 32);
        assert!(name.bytes().all(|c| c.is_ascii_hexdigit()));
        docs += row["num_docs"].as_u64().unwrap();
        assert!(row["deleted_docs"].is_u64());
        assert!(row["size_in_bytes"].as_u64().unwrap() > 0);
        assert_eq!(row["search"], true);
        assert_eq!(row.as_object().unwrap().len(), 4);
    }
    assert_eq!(docs, live);
}

#[tokio::test]
async fn inventory_follows_searchable_segments_not_alias_names() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(
        get(&api, "/_segments").await,
        json!({"_shards":{"total":0,"successful":0,"failed":0},"indices":{}})
    );
    let mapping = json!({"mappings":{"properties":{"label":{"type":"keyword"}}}});
    for name in ["jan", "feb"] {
        put(&api, &format!("/{name}"), mapping.clone(), 200).await;
    }
    inspect(&get(&api, "/jan/_segments").await, "jan", 0);
    put(&api, "/jan/_alias/current", Value::Null, 200).await;
    let actions = json!({"actions":[{"add":{"alias":"months","indices":["jan","feb"],"is_write_index":false}}]});
    call(
        &api,
        Request::post("/_aliases")
            .body(Body::from(actions.to_string()))
            .unwrap(),
        200,
    )
    .await;
    let bulk = concat!(
        "{\"index\":{\"_id\":\"a\"}}\n{\"label\":\"first\"}\n",
        "{\"index\":{\"_id\":\"b\"}}\n{\"label\":\"second\"}\n"
    );
    call(
        &api,
        Request::post("/jan/_bulk").body(Body::from(bulk)).unwrap(),
        200,
    )
    .await;
    put(&api, "/jan/_doc/a", json!({"label":"replaced"}), 200).await;
    let all = get(&api, "/_segments").await;
    assert_eq!(all["_shards"], json!({"total":2,"successful":2,"failed":0}));
    assert_eq!(all["indices"].as_object().unwrap().len(), 2);
    inspect(&all, "jan", 2);
    inspect(&all, "feb", 0);
    let deleted: u64 = all["indices"]["jan"]["shards"]["0"][0]["segments"]
        .as_object()
        .unwrap()
        .values()
        .map(|row| row["deleted_docs"].as_u64().unwrap())
        .sum();
    assert_eq!(
        get(&api, "/jan/_stats/docs").await["_all"]["total"]["docs"]["deleted"],
        deleted
    );
    assert_eq!(all, get(&api, "/months/_segments").await);
    assert_eq!(
        get(&api, "/jan/_segments").await,
        get(&api, "/current/_segments").await
    );
    assert!(!all.to_string().contains("replaced"));
    drop(api);
    inspect(
        &get(&app(dir.path()).unwrap(), "/_segments").await,
        "jan",
        2,
    );
}

#[tokio::test]
async fn active_and_sealed_stream_segments() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let template = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"}}}}});
    put(&api, "/_index_template/t", template, 200).await;
    put(&api, "/_data_stream/events", Value::Null, 200).await;
    put(
        &api,
        "/events/_create/a",
        json!({"@timestamp":"2026-01-02T03:04:05Z"}),
        201,
    )
    .await;
    let uuid =
        get(&api, "/_data_stream/events").await["data_streams"][0]["indices"][0]["index_uuid"]
            .to_string();
    let req = Request::post("/events/_rollover")
        .header("if-match", uuid)
        .header("x-rustsearch-stream-rollover", "true")
        .body(Body::empty())
        .unwrap();
    call(&api, req, 200).await;
    let all = get(&api, "/_segments").await;
    assert_eq!(all, get(&api, "/events/_segments").await);
    inspect(&all, ".ds-events-000001", 1);
    inspect(&all, ".ds-events-000002", 0);
    let uuid =
        get(&api, "/_data_stream/events").await["data_streams"][0]["indices"][1]["index_uuid"]
            .to_string();
    call(
        &api,
        Request::delete("/_data_stream/events")
            .header("if-match", uuid)
            .body(Body::empty())
            .unwrap(),
        200,
    )
    .await;
    assert_eq!(get(&api, "/_segments").await["indices"], json!({}));
}

#[tokio::test]
async fn scoped_access_and_bad_inputs_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    put(&api, "/stock/_doc/a", json!({"n":1}), 201).await;
    for path in ["/_segments", "/stock/_segments"] {
        for req in [
            Request::get(format!("{path}?verbose=true"))
                .body(Body::empty())
                .unwrap(),
            Request::get(path).body(Body::from("{}")).unwrap(),
            Request::get(path)
                .header("origin", "http://localhost")
                .body(Body::empty())
                .unwrap(),
            Request::head(path).body(Body::empty()).unwrap(),
        ] {
            assert!(call(&api, req, 400).await.get("indices").is_none());
        }
        call(
            &api,
            Request::get(path)
                .body(Body::from(" ".repeat(1025)))
                .unwrap(),
            413,
        )
        .await;
        call(
            &api,
            Request::get(path)
                .extension(rustsearch_server::ScopedGrant)
                .body(Body::empty())
                .unwrap(),
            403,
        )
        .await;
        call(
            &api,
            Request::get(path)
                .header("x-rustsearch-physical-read", "v1")
                .body(Body::empty())
                .unwrap(),
            403,
        )
        .await;
        call(&api, Request::post(path).body(Body::empty()).unwrap(), 405).await;
    }
    call(
        &api,
        Request::get("/absent/_segments")
            .body(Body::empty())
            .unwrap(),
        404,
    )
    .await;
    for path in ["/stock,other/_segments", "/*/_segments"] {
        call(&api, Request::get(path).body(Body::empty()).unwrap(), 400).await;
    }
}
