use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::Value;
use tower::ServiceExt;

#[tokio::test]
async fn declared_media_types_are_checked_before_writes() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (index, (media, code)) in [
        ("text/plain", 406),
        ("application/vnd.unknown+json", 406),
        ("application/x-www-form-urlencoded", 406),
        ("application/vnd.elasticsearch+json;compatible-with=7", 406),
        ("application/json; charset=utf-8", 201),
        ("application/vnd.opensearch+json; compatible-with=2", 201),
        ("application/x-ndjson", 201),
        ("application/vnd.opensearch+x-ndjson", 201),
    ]
    .into_iter()
    .enumerate()
    {
        let path = format!("/media/_doc/{index}");
        let res = api
            .clone()
            .oneshot(
                Request::put(&path)
                    .header("content-type", media)
                    .body(Body::from(r#"{"n":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), code, "{media}");
        if code == 406 {
            let data: Value =
                serde_json::from_slice(&to_bytes(res.into_body(), 1024).await.unwrap()).unwrap();
            assert_eq!(data["status"], 406);
            let get = api
                .clone()
                .oneshot(Request::get(&path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(get.status(), 404);
        }
    }
}
