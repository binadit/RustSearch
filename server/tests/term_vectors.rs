use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let mut body: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
    if let Some(body) = body.as_object_mut() {
        body.remove("took");
    }
    (status, body)
}

#[tokio::test]
async fn reports_terms_of_stored_and_supplied_documents() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mapping = r#"{"mappings":{"properties":{"t":{"type":"text"},"k":{"type":"keyword"}}}}"#;
    assert_eq!(call(&api, "PUT", "/items", mapping).await.0, 200);
    assert_eq!(
        call(
            &api,
            "PUT",
            "/items/_doc/a%2Fb",
            r#"{"t":"Red bike red","k":"X"}"#
        )
        .await
        .0,
        201
    );
    assert_eq!(call(&api, "PUT", "/items/_alias/live", "").await.0, 200);
    let bike = json!({"term_freq":1,"tokens":[{"position":1,"start_offset":4,"end_offset":8}]});
    let red = json!({"term_freq":2,"tokens":[{"position":0,"start_offset":0,"end_offset":3},{"position":2,"start_offset":9,"end_offset":12}]});
    let statistics = json!({"sum_doc_freq":2,"doc_count":1,"sum_ttf":3});
    let whole = json!({"_index":"items","_id":"a/b","_version":1,"found":true,
        "term_vectors":{"t":{"field_statistics":statistics,"terms":{"bike":bike,"red":red}}}});
    for (method, path, body) in [
        ("GET", "/items/_termvectors/a%2Fb?fields=t", ""),
        ("GET", "/live/_termvectors/a%2Fb?fields=t,absent", ""),
        (
            "POST",
            "/items/_termvectors/a%2Fb",
            r#"{"fields":["t"],"payloads":false}"#,
        ),
    ] {
        assert_eq!(
            call(&api, method, path, body).await,
            (200, whole.clone()),
            "{path}"
        );
    }
    let path = "/items/_termvectors/a%2Fb?fields=t&positions=false&offsets=false&field_statistics=false&term_statistics=true";
    assert_eq!(
        call(&api, "GET", path, "").await.1["term_vectors"]["t"],
        json!({"terms":{"bike":{"doc_freq":1,"ttf":1,"term_freq":1},"red":{"doc_freq":1,"ttf":2,"term_freq":2}}})
    );
    assert_eq!(
        call(&api, "GET", "/items/_termvectors/no?fields=t", "").await,
        (
            200,
            json!({"_index":"items","_id":"no","_version":0,"found":false})
        )
    );
    let supplied = r#"{"doc":{"t":"car"},"fields":["t"],"field_statistics":false,"offsets":false}"#;
    assert_eq!(
        call(&api, "POST", "/items/_termvectors", supplied).await,
        (
            200,
            json!({"_index":"items","_version":0,"found":true,
            "term_vectors":{"t":{"terms":{"car":{"term_freq":1,"tokens":[{"position":0}]}}}}})
        )
    );
    // Nothing was stored or added to the mapping.
    assert_eq!(call(&api, "GET", "/items/_count", "").await.1["count"], 1);

    for (path, body, status) in [
        ("/items/_termvectors/1", "", 400),
        ("/items/_termvectors/1?fields=t*", "", 400),
        ("/items/_termvectors/1?fields=t,", "", 400),
        ("/items/_termvectors/1?fields=t&fields=k", "", 400),
        ("/items/_termvectors/1?fields=t", r#"{"fields":["t"]}"#, 400),
        ("/items/_termvectors/1?fields=t&offsets=1", "", 400),
        ("/items/_termvectors/1?fields=t&routing=x", "", 400),
        (
            "/items/_termvectors/1?fields=t",
            r#"{"doc":{"t":"x"}}"#,
            400,
        ),
        (
            "/items/_termvectors/1?fields=t",
            r#"{"filter":{"max_num_terms":3}}"#,
            400,
        ),
        ("/items/_termvectors?fields=t", "", 400),
        ("/items/_termvectors?fields=t", r#"{"doc":"x"}"#, 400),
        (
            "/items/_termvectors?fields=t",
            r#"{"doc":{"unknown":"x"}}"#,
            400,
        ),
        ("/none/_termvectors/1?fields=t", "", 404),
        ("/items,live/_termvectors/1?fields=t", "", 400),
    ] {
        let reply = call(&api, "POST", path, body).await;
        assert_eq!(reply.0, status, "{path} {body}: {}", reply.1);
    }
}

#[tokio::test]
async fn several_documents_get_the_answers_of_single_requests() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for name in ["items", "more"] {
        let mapping = r#"{"mappings":{"properties":{"t":{"type":"text"},"k":{"type":"keyword"}}}}"#;
        let made = call(&api, "PUT", &format!("/{name}"), mapping).await;
        assert_eq!(made.0, 200);
        let row = format!(r#"{{"t":"red {name} red","k":"X"}}"#);
        let stored = call(&api, "PUT", &format!("/{name}/_doc/1"), &row).await;
        assert_eq!(stored.0, 201);
    }
    assert_eq!(call(&api, "PUT", "/items/_alias/live", "").await.0, 200);
    let single = async |method: &str, path: &str, body: &str| {
        let reply = call(&api, method, path, body).await;
        assert_eq!(reply.0, 200, "{path}");
        reply.1
    };
    let several = async |path: &str, body: Value| {
        let (status, mut reply) = call(&api, "POST", path, &body.to_string()).await;
        for row in reply["docs"].as_array_mut().into_iter().flatten() {
            row.as_object_mut().unwrap().remove("took");
        }
        (status, reply)
    };
    let one = single("GET", "/items/_termvectors/1?fields=t", "").await;
    let none = single("GET", "/items/_termvectors/no?fields=t", "").await;
    let short = "/items/_termvectors/1?fields=k&positions=false&offsets=false";
    let short = single("GET", short, "").await;
    let supplied = single(
        "POST",
        "/items/_termvectors",
        r#"{"doc":{"t":"car"},"fields":["t"]}"#,
    );
    let supplied = supplied.await;
    let more = single("GET", "/more/_termvectors/1?fields=t", "").await;

    let expected = json!({"docs":[one, none, one]});
    for (path, body) in [
        (
            "/items/_mtermvectors?fields=t",
            json!({"ids":["1","no","1"]}),
        ),
        (
            "/live/_mtermvectors",
            json!({"ids":["1","no","1"],"parameters":{"fields":["t"]}}),
        ),
        (
            "/items/_mtermvectors?fields=k",
            json!({"docs":[{"_id":"1","fields":["t"]},{"_index":"items","_id":"no"},{"_id":"1","fields":["t"]}]}),
        ),
    ] {
        assert_eq!(several(path, body).await, (200, expected.clone()), "{path}");
    }
    // An item changes only its own options.
    let body = json!({"docs":[{"_id":"1","fields":["k"],"positions":false,"offsets":false},{"_id":"1"},{"doc":{"t":"car"}}]});
    assert_eq!(
        several("/items/_mtermvectors?fields=t", body).await,
        (200, json!({"docs":[short, one, supplied]}))
    );
    let body = json!({"docs":[{"_index":"more","_id":"1"},{"_index":"live","_id":"1"},{"_index":"gone","_id":"1"}]});
    let (status, reply) = several("/_mtermvectors?fields=t", body).await;
    assert_eq!(
        (status, &reply["docs"][0], &reply["docs"][1]),
        (200, &more, &one)
    );
    assert_eq!(
        reply["docs"][2]["error"]["type"],
        "index_not_found_exception"
    );
    assert!(reply["docs"][2].get("found").is_none());

    let ids = |count: usize| json!({"ids": vec!["1"; count]});
    assert_eq!(
        several("/items/_mtermvectors?fields=t", ids(64)).await.0,
        200
    );
    for (path, body, status) in [
        ("/items/_mtermvectors?fields=t", ids(65), 400),
        ("/items/_mtermvectors?fields=t", ids(0), 400),
        ("/items/_mtermvectors", ids(1), 400),
        ("/items/_mtermvectors?fields=t", json!({"ids":[1]}), 400),
        (
            "/items/_mtermvectors?fields=t",
            json!({"ids":["1"],"docs":[]}),
            400,
        ),
        (
            "/items/_mtermvectors?fields=t",
            json!({"ids":["1"],"parameters":{"fields":["t"]}}),
            400,
        ),
        (
            "/items/_mtermvectors?fields=t",
            json!({"ids":["1"],"parameters":{"routing":"x"}}),
            400,
        ),
        (
            "/items/_mtermvectors?fields=t",
            json!({"docs":[{"_index":"more","_id":"1"}]}),
            400,
        ),
        (
            "/items/_mtermvectors?fields=t",
            json!({"docs":[{"_id":"1","doc":{"t":"x"}}]}),
            400,
        ),
        (
            "/items/_mtermvectors?fields=t",
            json!({"docs":[{"_id":"1"},{"doc":"x"}]}),
            400,
        ),
        (
            "/items/_mtermvectors?fields=t",
            json!({"docs":[{"_id":"1","filter":{}}]}),
            400,
        ),
        (
            "/_mtermvectors?fields=t",
            json!({"docs":[{"_id":"1"}]}),
            400,
        ),
        (
            "/_mtermvectors?fields=t",
            json!({"docs":[{"_index":"items,more","_id":"1"}]}),
            400,
        ),
        ("/none/_mtermvectors?fields=t", ids(1), 404),
    ] {
        let reply = several(path, body.clone()).await;
        assert_eq!(reply.0, status, "{path} {body}: {}", reply.1);
    }
}
