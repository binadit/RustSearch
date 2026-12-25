use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;
async fn call(api: &Router, method: &str, url: &str, body: &str, status: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(url)
        .body(Body::from(body.to_owned()))
        .unwrap();
    let result = api.clone().oneshot(request).await.unwrap();
    assert_eq!(result.status(), status, "{method} {url}");
    let bytes = to_bytes(result.into_body(), 65536).await.unwrap();
    if status == 200 && !bytes.is_empty() {
        serde_json::from_slice(&bytes).unwrap()
    } else {
        Value::Null
    }
}
#[tokio::test]
async fn explicit_field_mapping_has_full_path_and_leaf_name() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path()).unwrap();
    let title =
        json!({"type":"text","analyzer":"rs_fold_v1","fields":{"keyword":{"type":"keyword"}}});
    let schema = json!({"mappings":{"properties":{
        "title":title,"obj":{"properties":{"age":{"type":"long"}}},
        "kids":{"type":"nested","properties":{"label":{"type":"keyword"}}},
        "point":{"type":"knn_vector","dimension":2},"één":{"type":"boolean"}
    }}});
    call(&app, "PUT", "/stock", &schema.to_string(), 200).await;
    let result = call(
        &app,
        "GET",
        "/stock/_mapping/field/title,title.keyword,obj.age,kids.label,missing,point,%C3%A9%C3%A9n",
        "",
        200,
    )
    .await;
    assert_eq!(
        result,
        json!({"stock":{"mappings":{
            "title":{"full_name":"title","mapping":{"title":title}},
            "title.keyword":{"full_name":"title.keyword","mapping":{"keyword":{"type":"keyword"}}},
            "obj.age":{"full_name":"obj.age","mapping":{"age":{"type":"long"}}},
            "kids.label":{"full_name":"kids.label","mapping":{"label":{"type":"keyword"}}},
            "point":{"full_name":"point","mapping":{"point":{"type":"knn_vector","dimension":2}}},
            "één":{"full_name":"één","mapping":{"één":{"type":"boolean"}}}
        }}})
    );
    assert_eq!(
        call(
            &app,
            "GET",
            "/stock/_mapping/field/kids,obj,absent",
            "",
            200
        )
        .await,
        json!({"stock":{"mappings":{}}})
    );
    assert_eq!(
        call(&app, "GET", "/_mapping/field/title", "", 200).await["stock"]["mappings"]["title"],
        result["stock"]["mappings"]["title"]
    );
    call(
        &app,
        "PUT",
        "/other",
        r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#,
        200,
    )
    .await;
    let all = call(&app, "GET", "/_mapping/field/obj.age,absent", "", 200).await;
    assert_eq!(
        all,
        json!({"stock":{"mappings":{"obj.age":result["stock"]["mappings"]["obj.age"]}},"other":{"mappings":{}}})
    );
    call(&app, "GET", "/_mapping/field/ti*", "", 400).await;
    call(&app, "GET", "/_mapping/field/title?local=true", "", 400).await;
    call(&app, "PUT", "/stock/_alias/products", "", 200).await;
    call(&app, "GET", "/products/_mapping/field/title", "", 404).await;
    call(&app, "GET", "/unknown/_mapping/field/title", "", 404).await;
}
#[tokio::test]
async fn bounded_explicit_selectors_only() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path()).unwrap();
    call(&app, "PUT", "/stock/_doc/a", r#"{"title":"blue"}"#, 201).await;
    let base = "/stock/_mapping/field/title";
    call(&app, "GET", base, "{}", 400).await;
    call(&app, "GET", "/stock,other/_mapping/field/title", "", 400).await;
    call(
        &app,
        "GET",
        "/stock/_mapping/field/title?include_defaults=true",
        "",
        400,
    )
    .await;
    for name in [
        "*",
        "_id",
        "%2A",
        "n%2Fq",
        "a.",
        "a..b",
        "a,,b",
        "a,",
        "a%2Ca",
        "a%3Fb",
        &"a".repeat(129),
        &["x"; 17].join("."),
    ] {
        call(
            &app,
            "GET",
            &format!("/stock/_mapping/field/{name}"),
            "",
            400,
        )
        .await;
    }
    let names = (0..64)
        .map(|i| format!("f{i}"))
        .collect::<Vec<_>>()
        .join(",");
    call(
        &app,
        "GET",
        &format!("/stock/_mapping/field/{names}"),
        "",
        200,
    )
    .await;
    call(
        &app,
        "GET",
        &format!("/stock/_mapping/field/{names},extra"),
        "",
        400,
    )
    .await;
}
