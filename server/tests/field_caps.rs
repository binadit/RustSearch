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
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

fn cap(kind: &str, searchable: bool, aggregatable: bool) -> Value {
    json!({(kind): {"type": kind, "searchable": searchable, "aggregatable": aggregatable}})
}

#[tokio::test]
async fn reports_leaves_with_their_parents() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mapping = json!({"mappings":{"properties":{
        "k":{"type":"keyword"},"n":{"type":"long"},"d":{"type":"double"},"b":{"type":"boolean"},"w":{"type":"date"},
        "t":{"type":"text","fields":{"keyword":{"type":"keyword"}}},"f":{"type":"text","analyzer":"rs_fold_v1"},
        "a":{"properties":{"b":{"properties":{"c":{"type":"long"}}}}},
        "v":{"type":"nested","properties":{"c":{"type":"keyword"}}}}}});
    assert_eq!(
        call(&api, "PUT", "/items", &mapping.to_string()).await.0,
        200
    );
    let (status, all) = call(&api, "GET", "/items/_field_caps?fields=*", "").await;
    assert_eq!(status, 200, "{all}");
    assert_eq!(
        all,
        json!({"indices":["items"],"fields":{
        "k":cap("keyword",true,true),"n":cap("long",true,true),"d":cap("double",true,true),
        "b":cap("boolean",true,true),"w":cap("date",true,true),"t":cap("text",true,false),
        "t.keyword":cap("keyword",true,true),"f":cap("text",true,false),
        "a":cap("object",false,false),"a.b":cap("object",false,false),"a.b.c":cap("long",true,true),
        "v":cap("nested",false,false),"v.c":cap("keyword",true,true)}})
    );
    let fields = |path: &'static str| {
        let api = api.clone();
        async move {
            let (status, body) = call(&api, "GET", path, "").await;
            assert_eq!(status, 200, "{path}: {body}");
            let mut names: Vec<String> = body["fields"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            names.sort();
            names
        }
    };
    assert_eq!(fields("/items/_field_caps?fields=k,n").await, ["k", "n"]);
    assert_eq!(
        fields("/items/_field_caps?fields=*c").await,
        ["a", "a.b", "a.b.c", "v", "v.c"]
    );
    assert_eq!(
        fields("/items/_field_caps?fields=t*").await,
        ["t", "t.keyword"]
    );
    assert_eq!(
        fields("/items/_field_caps?fields=t.keyword").await,
        ["t.keyword"]
    );
    assert_eq!(
        fields("/items/_field_caps?fields=a.b").await,
        Vec::<String>::new()
    );
    assert_eq!(fields("/items/_field_caps?fields=t,t").await, ["t"]);
    assert_eq!(
        fields("/items/_field_caps?fields=nope").await,
        Vec::<String>::new()
    );
    assert_eq!(
        fields("/items/_field_caps?fields=_id").await,
        Vec::<String>::new()
    );
    assert_eq!(
        fields("/items/_field_caps?fields=a.%2A").await,
        ["a", "a.b", "a.b.c"]
    );
    let (status, post) = call(&api, "POST", "/items/_field_caps?fields=k", "").await;
    assert_eq!(
        (status, post["fields"].clone()),
        (200, json!({"k":cap("keyword",true,true)}))
    );

    for path in [
        "/items/_field_caps",
        "/items/_field_caps?fields=",
        "/items/_field_caps?fields=k,",
        "/items/_field_caps?fields=k&include_unmapped=true",
        "/items/_field_caps?fields=k&fields=n",
        "/items/_field_caps?fields=a%20b",
    ] {
        let (status, body) = call(&api, "GET", path, "").await;
        assert_eq!(status, 400, "{path}: {body}");
    }
    let many = (0..65)
        .map(|n| format!("f{n}"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        call(
            &api,
            "GET",
            &format!("/items/_field_caps?fields={many}"),
            ""
        )
        .await
        .0,
        400
    );
    assert_eq!(
        call(
            &api,
            "POST",
            "/items/_field_caps?fields=k",
            r#"{"index_filter":{}}"#
        )
        .await
        .0,
        400
    );
    let (status, error) = call(&api, "GET", "/absent/_field_caps?fields=k", "").await;
    assert_eq!(
        (status, error["error"]["type"].clone()),
        (404, json!("index_not_found_exception"))
    );
    assert_eq!(call(&api, "PUT", "/items/_alias/current", "").await.0, 200);
    assert_eq!(
        call(&api, "GET", "/current/_field_caps?fields=k", "")
            .await
            .0,
        404
    );
    assert_eq!(
        call(&api, "DELETE", "/items/_field_caps?fields=k", "")
            .await
            .0,
        405
    );

    // _mappings accepts the same additions as _mapping.
    let added = call(
        &api,
        "PUT",
        "/items/_mappings",
        r#"{"properties":{"z":{"type":"long"}}}"#,
    )
    .await;
    assert_eq!(added, (200, json!({"acknowledged":true})));
    assert_eq!(fields("/items/_field_caps?fields=z").await, ["z"]);
}
