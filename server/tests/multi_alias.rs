use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use std::fs;
use tower::ServiceExt;

async fn call(api: &Router, method: &str, url: &str, body: impl ToString, status: u16) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(url)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let code = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(code, status, "{method} {url}: {value}");
    value
}
async fn get(api: &Router, url: &str) -> Value {
    call(api, "GET", url, "", 200).await
}
fn add(names: &[&str]) -> Value {
    json!({"add":{"alias":"orders","indices":names,"is_write_index":false}})
}
fn remove(names: &[&str]) -> Value {
    json!({"remove":{"alias":"orders","indices":names}})
}
async fn batch(api: &Router, actions: Vec<Value>, code: u16) {
    call(api, "POST", "/_aliases", json!({"actions":actions}), code).await;
}
async fn fixture(api: &Router) {
    for name in ["jan", "feb", "mar"] {
        let mut schema = json!({"price":{"type":"long"},"label":{"type":"keyword"}});
        if name == "feb" {
            schema["extra"] = json!({"type":"text"});
        }
        call(
            api,
            "PUT",
            &format!("/{name}"),
            json!({"mappings":{"properties":schema}}),
            200,
        )
        .await;
        call(
            api,
            "PUT",
            &format!("/{name}/_doc/a"),
            json!({"price":4,"label":"blue"}),
            201,
        )
        .await;
    }
    batch(api, vec![add(&["jan", "feb"])], 200).await;
}
fn query() -> Value {
    json!({"query":{"term":{"label":"blue"}},"sort":[{"price":"asc"},{"_id":"asc"},{"_index":"asc"}]})
}
#[tokio::test]
async fn complete_reads_survive_restart_and_atomic_switch() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(get(&api, "/orders/_count").await["count"], 2);
    let rows = call(&api, "POST", "/orders/_search", query(), 200).await;
    assert_eq!(rows["hits"]["total"]["value"], 2);
    assert_eq!(rows["hits"]["hits"][0]["sort"], json!([4, "a", "feb"]));
    assert_eq!(rows["hits"]["hits"][1]["sort"], json!([4, "a", "jan"]));
    for url in [
        "/orders",
        "/orders/_mapping",
        "/orders/_mappings",
        "/_alias/orders",
        "/orders/_alias",
    ] {
        let data = get(&api, url).await;
        assert_eq!(data.as_object().unwrap().len(), 2);
        assert!(data.get("jan").is_some() && data.get("feb").is_some());
    }
    assert_eq!(
        get(&api, "/orders/_stats/docs").await["_all"]["total"]["docs"]["count"],
        2
    );
    assert_eq!(
        get(&api, "/_cat/count/orders?format=json&h=count").await,
        json!([{"count":"2"}])
    );
    assert_eq!(
        get(&api, "/_cat/indices/orders?format=json&h=i").await,
        json!([{"i":"feb"},{"i":"jan"}])
    );
    assert_eq!(
        get(&api, "/_cat/aliases/orders?format=json&h=i,w").await,
        json!([{"i":"feb","w":"false"},{"i":"jan","w":"false"}])
    );
    let switch = vec![remove(&["feb", "jan"]), add(&["feb", "mar"])];
    batch(&api, switch.clone(), 200).await;
    batch(&api, switch, 400).await;
    assert_eq!(
        get(&api, "/_cat/indices/orders?format=json&h=i").await,
        json!([{"i":"feb"},{"i":"mar"}])
    );
    batch(
        &api,
        vec![remove(&["feb", "mar"]), add(&["feb", "jan"])],
        200,
    )
    .await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        get(&api, "/_cat/indices/orders?format=json&h=i").await,
        json!([{"i":"feb"},{"i":"jan"}])
    );
}
#[tokio::test]
async fn reject_ambiguous_routes_and_all_writes() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    for (method, path, body) in [
        ("PUT", "/orders/_doc/id", "{}"),
        ("POST", "/orders/_doc", "{}"),
        ("POST", "/orders/_update/a", r#"{"doc":{"price":9}}"#),
        ("POST", "/orders/_bulk", "{\"index\":{\"_id\":\"b\"}}\n{}\n"),
        ("DELETE", "/orders/_doc/a", ""),
        ("DELETE", "/jan", ""),
        ("DELETE", "/feb", ""),
        ("PUT", "/jan/_alias/orders", ""),
        ("DELETE", "/jan/_alias/orders", ""),
        ("GET", "/orders/_doc/a", ""),
        ("GET", "/orders/_source/a", ""),
        (
            "POST",
            "/orders/_analyze",
            r#"{"field":"label","text":"blue"}"#,
        ),
        (
            "POST",
            "/_mget",
            r#"{"docs":[{"_index":"orders","_id":"a"}]}"#,
        ),
        ("POST", "/orders/_msearch", "{}\n{}\n"),
        ("POST", "/orders/_search", "{}"),
        ("POST", "/orders/_rollover?dry_run=true", "{}"),
        ("POST", "/orders/_refresh", ""),
        ("GET", "/orders/_explain/a", r#"{"query":{"match_all":{}}}"#),
    ] {
        call(&api, method, path, body, 400).await;
    }
    assert!(!dir.path().join("index-orders").exists());
    for bad in [
        add(&["jan", "feb", "mar"]),
        add(&["jan", "jan"]),
        add(&["mar"]),
        add(&["jan", "absent"]),
        json!({"add":{"alias":"unsafe","indices":["jan","feb"]}}),
        json!({"add":{"alias":"unsafe","indices":["jan","feb"],"is_write_index":true}}),
        json!({"add":{"alias":"unsafe","indices":["jan","orders"],"is_write_index":false}}),
    ] {
        batch(&api, vec![bad], 400).await;
    }
    batch(
        &api,
        vec![remove(&["jan", "feb"]), add(&["jan", "missing"])],
        400,
    )
    .await;
    assert_eq!(get(&api, "/orders/_count").await["count"], 2);
    drop(api);
    let path = dir.path().join(".aliases.json");
    let mut invalid: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    invalid["orders"]["is_write_index"] = json!(true);
    fs::write(path, invalid.to_string()).unwrap();
    assert!(app(dir.path()).is_err());
}

#[tokio::test]
async fn switch_pins_whole_membership() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    tokio::join!(
        async {
            for _ in 0..5 {
                batch(
                    &api,
                    vec![remove(&["jan", "feb"]), add(&["feb", "mar"])],
                    200,
                )
                .await;
                batch(
                    &api,
                    vec![remove(&["feb", "mar"]), add(&["jan", "feb"])],
                    200,
                )
                .await;
            }
        },
        async {
            for _ in 0..20 {
                let hits = call(&api, "POST", "/orders/_search", query(), 200).await;
                let rows = hits["hits"]["hits"].as_array().unwrap();
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0]["_index"], "feb");
                assert!(matches!(rows[1]["_index"].as_str(), Some("jan" | "mar")));
            }
        }
    );
}

#[tokio::test]
async fn snapshot_has_physical_targets_only() {
    use rustsearch_server::{replicated_app, restore_snapshot};
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let source = base.join("primary");
    let feed = base.join("feed");
    let api = app(&source).unwrap();
    fixture(&api).await;
    drop(api);
    let primary = replicated_app(&source, Some(feed.clone()), None).unwrap();
    assert_eq!(get(&primary, "/orders/_count").await["count"], 2);
    let restored = base.join("restored");
    restore_snapshot(&feed.join("current.rsnap"), &restored).unwrap();
    let restored = app(&restored).unwrap();
    let follower = replicated_app(&base.join("reader"), None, Some(feed)).unwrap();
    for target in [&follower, &restored] {
        assert_eq!(get(target, "/jan/_count").await["count"], 1);
        call(target, "GET", "/orders/_count", "", 404).await;
    }
    batch(&follower, vec![add(&["jan", "feb"])], 403).await;
}
