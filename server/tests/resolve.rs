use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{ScopedGrant, app};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &axum::Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn names_and_patterns_resolve_to_indexes_aliases_and_streams() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mapping = r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#;
    for name in ["one", "two", "other"] {
        assert_eq!(call(&api, "PUT", &format!("/{name}"), mapping).await.0, 200);
    }
    let bind =
        r#"{"actions":[{"add":{"alias":"both","indices":["one","two"],"is_write_index":false}}]}"#;
    assert_eq!(call(&api, "POST", "/_aliases", bind).await.0, 200);
    let one = json!({"name":"one","aliases":["both"],"attributes":["open"]});
    let two = json!({"name":"two","aliases":["both"],"attributes":["open"]});
    let other = json!({"name":"other","attributes":["open"]});
    let both = json!({"name":"both","indices":["one","two"]});
    for (list, indices, aliases) in [
        ("*", json!([one, other, two]), json!([both])),
        ("two,one,one", json!([one, two]), json!([])),
        ("both", json!([]), json!([both])),
        ("b*,o*", json!([one, other]), json!([both])),
        ("absent,other", json!([other]), json!([])),
        ("absent*", json!([]), json!([])),
        ("_all", json!([]), json!([])),
    ] {
        let (status, found) = call(&api, "GET", &format!("/_resolve/index/{list}"), "").await;
        assert_eq!(status, 200, "{list}: {found}");
        assert_eq!(
            found,
            json!({"indices":indices,"aliases":aliases,"data_streams":[]}),
            "{list}"
        );
    }
    let long = vec!["a"; 65].join(",");
    for list in [
        "*,-one",
        "-one",
        ",",
        "o%20ne",
        "one?expand_wildcards=all",
        &long,
    ] {
        let (status, body) = call(&api, "GET", &format!("/_resolve/index/{list}"), "").await;
        assert_eq!(status, 400, "{list}: {body}");
    }
    assert_eq!(call(&api, "GET", "/_resolve/index/one", "{}").await.0, 400);
    assert_eq!(call(&api, "POST", "/_resolve/index/one", "").await.0, 405);
    let mut request = Request::builder()
        .uri("/_resolve/index/one")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(ScopedGrant);
    let refused = api.clone().oneshot(request).await.unwrap();
    assert_eq!(refused.status().as_u16(), 403);
}
