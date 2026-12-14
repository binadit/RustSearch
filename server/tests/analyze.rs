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
        .body(Body::from(body.to_string()))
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

#[tokio::test]
async fn exposes_index_tokens_with_original_utf16_offsets_and_positions() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let text = "Café 🐱 İ 42";
    call(
        &api,
        "PUT",
        "/docs/_doc/1",
        json!({"subject":text,"n":1}),
        201,
    )
    .await;
    let result = call(
        &api,
        "POST",
        "/docs/_analyze",
        json!({"field":"subject","text":text}),
        200,
    )
    .await;
    assert_eq!(
        result,
        json!({"tokens":[
            {"token":"café","start_offset":0,"end_offset":4,"type":"<ALPHANUM>","position":0},
            {"token":"i\u{307}","start_offset":8,"end_offset":9,"type":"<ALPHANUM>","position":1},
            {"token":"42","start_offset":10,"end_offset":12,"type":"<NUM>","position":2}
        ]})
    );
    for body in [
        json!({"text":text}),
        json!({"analyzer":"default","text":text}),
        json!({"analyzer":"standard","text":text}),
    ] {
        assert_eq!(call(&api, "GET", "/docs/_analyze", body, 200).await, result);
    }
    for body in [
        json!({"field":"subject.keyword","text":text}),
        json!({"analyzer":"keyword","text":text}),
    ] {
        assert_eq!(
            call(&api, "POST", "/docs/_analyze", body, 200).await,
            json!({"tokens":[
                {"token":text,"start_offset":0,"end_offset":12,"type":"word","position":0}
            ]})
        );
    }
    let long = format!("a {} end", "é".repeat(20));
    let tokens = call(&api, "POST", "/docs/_analyze", json!({"text":long}), 200).await;
    assert_eq!(tokens["tokens"].as_array().unwrap().len(), 2);
    assert_eq!(tokens["tokens"][1]["position"], 2);
    assert_eq!(tokens["tokens"][1]["start_offset"], 23);
    let empty = json!({"tokens":[]});
    assert_eq!(
        call(&api, "POST", "/docs/_analyze", json!({"text":""}), 200).await,
        empty
    );
    assert_eq!(
        call(
            &api,
            "POST",
            "/docs/_analyze",
            json!({"text":"x".repeat(8193),"field":"subject.keyword"}),
            200
        )
        .await,
        empty
    );
}

#[tokio::test]
async fn rejects_unknown_fields_options_and_oversize_analysis() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "/docs/_doc/1",
        json!({"subject":"hello","n":1}),
        201,
    )
    .await;
    for body in [
        json!({}),
        json!({"text":["array"]}),
        json!({"text":"x","field":"n"}),
        json!({"text":"x","field":"missing"}),
        json!({"text":"x","analyzer":"english"}),
        json!({"text":"x","field":"subject","analyzer":"keyword"}),
        json!({"text":"x","explain":true}),
        json!({"text":"x","tokenizer":"standard"}),
        json!({"text":"x","filter":["lowercase"]}),
        json!({"text":"x".repeat(16385)}),
        json!({"text":"x ".repeat(4097)}),
        json!({"text":"x".repeat(8193),"analyzer":"keyword"}),
    ] {
        call(&api, "POST", "/docs/_analyze", body, 400).await;
    }
    call(
        &api,
        "POST",
        "/docs/_analyze",
        json!({"text":"x".repeat(65536)}),
        413,
    )
    .await;
    call(
        &api,
        "POST",
        "/docs/_analyze?unknown=true",
        json!({"text":"x"}),
        400,
    )
    .await;
    call(&api, "POST", "/missing/_analyze", json!({"text":"x"}), 404).await;
    let accepted = call(
        &api,
        "POST",
        "/docs/_analyze",
        json!({"text":"x ".repeat(4096)}),
        200,
    )
    .await;
    assert_eq!(accepted["tokens"].as_array().unwrap().len(), 4096);
}
