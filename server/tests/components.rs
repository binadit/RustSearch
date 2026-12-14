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

const BASE: &str = "/_component_template/base";
const INDEX: &str = "/_index_template/orders";
fn component(fields: Value) -> Value {
    json!({"template":{"mappings":{"properties":fields}}})
}
fn template() -> Value {
    json!({"index_patterns":["orders-*"],"priority":50,"composed_of":["base","stock"]})
}
async fn props(api: &Router, index: &str) -> Value {
    ok(api, "GET", &format!("/{index}/_mapping"), "").await[index]["mappings"]["properties"].clone()
}
#[tokio::test]
async fn resolution_restart_durability_and_legacy_templates() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = json!({"index_patterns":["legacy-*"],"priority":1,"template":{"mappings":{"properties":{"old":{"type":"keyword"}}}}});
    let legacy_file = dir.path().join(".templates.json");
    std::fs::write(&legacy_file, json!({"legacy":legacy}).to_string()).unwrap();
    let api = app(dir.path()).unwrap();
    for method in ["GET", "HEAD", "DELETE"] {
        assert_eq!(call(&api, method, BASE, "").await.0, 404);
    }
    let base = component(json!({"code":{"type":"keyword"},"status":{"type":"long"}}));
    ok(&api, "PUT", BASE, &base).await;
    assert_eq!(
        ok(&api, "GET", BASE, "").await,
        json!({"component_templates":[{"name":"base","component_template":base}]})
    );
    ok(&api, "HEAD", BASE, "").await;
    assert_eq!(call(&api, "PUT", INDEX, template()).await.0, 400);
    ok(
        &api,
        "POST",
        "/_component_template/stock",
        component(json!({"status":{"type":"boolean"}})),
    )
    .await;
    ok(&api, "PUT", INDEX, template()).await;
    assert_eq!(call(&api, "DELETE", BASE, "").await.0, 400);
    assert_eq!(
        ok(&api, "GET", INDEX, "").await["index_templates"][0]["index_template"],
        template()
    );
    ok(&api, "PUT", "/orders-old", "").await;
    let expected = json!({"code":{"type":"keyword"},"status":{"type":"boolean"}});
    assert_eq!(props(&api, "orders-old").await, expected);
    ok(
        &api,
        "PUT",
        BASE,
        component(json!({"code":{"type":"long"}})),
    )
    .await;
    let mut parent = template();
    parent["template"] = component(json!({"status":{"type":"text"}}))["template"].clone();
    ok(&api, "POST", INDEX, &parent).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", "/_index_template/legacy", "").await["index_templates"][0]["index_template"],
        legacy
    );
    assert_eq!(
        ok(&api, "GET", "/_component_template", "").await["component_templates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        ok(&api, "GET", INDEX, "").await["index_templates"][0]["index_template"],
        parent
    );
    assert_eq!(props(&api, "orders-old").await, expected);
    assert_eq!(
        call(&api, "PUT", "/orders-new/_doc/1", json!({"code":11}))
            .await
            .0,
        201
    );
    assert_eq!(
        props(&api, "orders-new").await,
        json!({"code":{"type":"long"},"status":{"type":"text"}})
    );
    ok(&api, "DELETE", INDEX, "").await;
    ok(&api, "DELETE", BASE, "").await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "GET", BASE, "").await.0, 404);
}
#[tokio::test]
async fn invalid_changes_never_publish_or_break_existing_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let base = component(json!({"x":{"type":"long"}}));
    for bad in [
        json!({"template":{"settings":{}}}),
        json!({}),
        json!({"composed_of":["base"],"template":base["template"]}),
    ] {
        assert_eq!(call(&api, "PUT", BASE, bad).await.0, 400);
    }
    ok(&api, "PUT", BASE, &base).await;
    ok(
        &api,
        "PUT",
        "/_component_template/stock",
        component(json!({"a":{"type":"long"}})),
    )
    .await;
    ok(&api, "PUT", INDEX, template()).await;
    let path = dir.path().join(".component-templates.json");
    let original = std::fs::read(&path).unwrap();
    let conflict = component(json!({"a.b":{"type":"long"}}));
    assert_eq!(call(&api, "PUT", BASE, conflict).await.0, 400);
    let large: serde_json::Map<String, Value> = (0..256)
        .map(|i| (format!("field{i}"), json!({"type":"long"})))
        .collect();
    assert_eq!(
        call(&api, "PUT", BASE, component(Value::Object(large)))
            .await
            .0,
        400
    );
    for names in [
        json!(["unknown"]),
        json!(["invalid*"]),
        json!([]),
        json!(vec!["base"; 17]),
        json!("base"),
    ] {
        let mut bad = template();
        bad["composed_of"] = names;
        assert_eq!(call(&api, "PUT", INDEX, bad).await.0, 400);
    }
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(
        ok(&api, "GET", BASE, "").await["component_templates"][0]["component_template"],
        base
    );
    drop(api);
    std::fs::write(&path, "{}").unwrap();
    assert!(app(dir.path()).is_err());
    std::fs::write(&path, "{").unwrap();
    assert!(app(dir.path()).is_err());
}

#[tokio::test]
async fn bounded_fanout_is_checked_at_restart_and_before_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let components = dir.path().join(".component-templates.json");
    let references: Vec<_> = (0..16).map(|i| format!("c{i}")).collect();
    let parts: serde_json::Map<String, Value> = (0..64)
        .map(|i| {
            (
                format!("c{i}"),
                component(json!({format!("field{i}"):{"type":"keyword"}})),
            )
        })
        .collect();
    let templates: serde_json::Map<String, Value> = (0..64)
        .map(|i| {
            (
                format!("t{i}"),
                json!({"index_patterns":[format!("daily-{i}")],"composed_of":references}),
            )
        })
        .collect();
    std::fs::write(&components, Value::Object(parts).to_string()).unwrap();
    std::fs::write(
        dir.path().join(".templates.json"),
        Value::Object(templates).to_string(),
    )
    .unwrap();
    let api = app(dir.path()).unwrap();
    let changed = component(json!({"new":{"type":"boolean"}}));
    assert_eq!(call(&api, "PUT", BASE, &changed).await.0, 400);
    ok(&api, "PUT", "/_component_template/c0", &changed).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", "/daily-63", "").await;
    let fields = props(&api, "daily-63").await;
    assert_eq!(fields.as_object().unwrap().len(), 16);
    assert_eq!(fields["new"]["type"], "boolean");
    std::fs::rename(&components, dir.path().join("saved")).unwrap();
    std::fs::create_dir(&components).unwrap();
    assert_eq!(
        call(
            &api,
            "PUT",
            "/_component_template/c0",
            component(json!({"changed":{"type":"long"}}))
        )
        .await
        .0,
        500
    );
    assert_eq!(
        ok(&api, "GET", "/_component_template/c0", "").await["component_templates"][0]["component_template"],
        changed
    );
}
