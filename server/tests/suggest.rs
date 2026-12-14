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

fn request(text: &str) -> Value {
    json!({"size":0,"suggest":{"typo":{"text":text,"term":{"field":"label"}}}})
}
async fn options(api: &Router, text: &str) -> Value {
    let result = call(api, "POST", "/docs/_search", request(text), 200).await;
    assert_eq!(result["hits"]["total"], json!({"value":0,"relation":"eq"}));
    assert_eq!(result["hits"]["hits"], json!([]));
    result["suggest"]["typo"][0]["options"].clone()
}
#[tokio::test]
async fn suggestions_use_live_document_frequency_without_changing_hits() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (i, label) in ["coffee coffee", "coffee", "coffer"].iter().enumerate() {
        call(
            &api,
            "PUT",
            &format!("/docs/_doc/{i}"),
            json!({"label":label}),
            201,
        )
        .await;
    }
    assert_eq!(
        options(&api, "COFEE").await,
        json!([{"text":"coffee","score":0.8,"freq":2},{"text":"coffer","score":0.6,"freq":1}])
    );
    assert_eq!(options(&api, "coffee").await, json!([]));
    call(&api, "DELETE", "/docs/_doc/0", Value::Null, 200).await;
    assert_eq!(options(&api, "cofee").await[0]["freq"], 1);
    call(&api, "PUT", "/docs/_doc/1", json!({"label":"other"}), 200).await;
    assert_eq!(
        options(&api, "cofee").await,
        json!([{"text":"coffer","score":0.6,"freq":1}])
    );
    assert_eq!(options(&api, "coffee").await[0]["text"], "coffer");
}

#[tokio::test]
async fn folded_terms_limits_and_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api,"PUT","/docs",json!({"mappings":{"properties":{"label":{"type":"text","analyzer":"rs_fold_v1"},"code":{"type":"keyword"}}}}),200).await;
    call(
        &api,
        "PUT",
        "/docs/_doc/1",
        json!({"label":"Café café Caré"}),
        201,
    )
    .await;
    call(&api, "PUT", "/docs/_alias/current", Value::Null, 200).await;
    let result = call(&api, "GET", "/docs/_search", request("CÁFÈ"), 200).await;
    assert_eq!(result["_rustsearch"]["approximate"], true);
    assert_eq!(
        result["suggest"]["typo"][0],
        json!({"text":"cafe","offset":0,"length":4,"options":[]})
    );
    assert_eq!(options(&api, "caa").await, json!([]));
    let mut req = request("CÁFEe");
    req["suggest"]["typo"]["term"] =
        json!({"field":"label","max_edits":1,"size":1,"prefix_length":2,"suggest_mode":"missing"});
    let result = call(&api, "POST", "/docs/_search", req, 200).await;
    assert_eq!(
        result["suggest"]["typo"][0]["options"],
        json!([{"text":"cafe","freq":1,"score":0.75}])
    );
    for (key, value) in [
        ("size", json!(11)),
        ("max_edits", json!(3)),
        ("prefix_length", json!(0)),
        ("field", json!("code")),
        ("suggest_mode", json!("always")),
        ("sort", json!("frequency")),
    ] {
        let mut req = request("cafe");
        req["suggest"]["typo"]["term"][key] = value;
        call(&api, "POST", "/docs/_search", req, 400).await;
    }
    for text in [
        "",
        "two words",
        "word!",
        "1234567890123456789012345678901234567890",
    ] {
        call(&api, "POST", "/docs/_search", request(text), 400).await;
    }
    for uri in ["/current/_search", "/docs/_search?typed_keys=true"] {
        call(&api, "POST", uri, request("cafe"), 400).await;
    }
    let mut req = request("cafe");
    req["query"] = json!({"match_all":{}});
    call(&api, "POST", "/docs/_search", req, 400).await;
    let mut req = request("cafe");
    req["suggest"]["extra"] = req["suggest"]["typo"].clone();
    call(&api, "POST", "/docs/_search", req, 400).await;
    call(
        &api,
        "POST",
        "/docs/_search",
        request(&"a".repeat(4096)),
        400,
    )
    .await;
}
