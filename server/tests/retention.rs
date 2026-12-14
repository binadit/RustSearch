use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use std::fs;
use tower::ServiceExt;

const KEEP: &str = "/_rustsearch/streams/events/retention";
const ROLL: &str = "/events/_rollover";
const META: &str = "/_data_stream/events";
const FILE: &str = "index-.ds-events-000001/manifest.json";

async fn request(
    api: &Router,
    method: &str,
    url: &str,
    body: Value,
    uuid: Option<&str>,
    code: u16,
) -> Value {
    let mut r = Request::builder()
        .method(method)
        .uri(url)
        .header("content-type", "application/json");
    if let Some(id) = uuid {
        r = r.header("if-match", format!("\"{id}\"")).header(
            if url == ROLL {
                "x-rustsearch-stream-rollover"
            } else {
                "x-rustsearch-stream-retention"
            },
            "true",
        );
    }
    let body = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let res = api.clone().oneshot(r.body(body).unwrap()).await.unwrap();
    assert_eq!(res.status(), code, "{method} {url}");
    serde_json::from_slice(&to_bytes(res.into_body(), 65536).await.unwrap()).unwrap()
}
async fn setup(api: &Router) -> String {
    let template = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"}}}}});
    request(api, "PUT", "/_index_template/t", template, None, 200).await;
    request(api, "PUT", META, Value::Null, None, 200).await;
    request(
        api,
        "PUT",
        "/events/_create/a",
        json!({"@timestamp":"2001-01-01T00:00:00Z"}),
        None,
        201,
    )
    .await;
    latest(api).await
}
async fn latest(api: &Router) -> String {
    request(api, "GET", META, Value::Null, None, 200).await["data_streams"][0]["indices"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["index_uuid"]
        .as_str()
        .unwrap()
        .into()
}
fn apply(action: &str, candidate: &str) -> Value {
    json!({"dry_run":false,"action":action,"candidate_uuid":candidate,"keep_for_days":1})
}
#[tokio::test]
async fn explicit_retention_preserves_generation_numbers_and_offline_payload() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let first = setup(&api).await;
    let preview = json!({"keep_for_days":1});
    assert_eq!(
        request(&api, "POST", KEEP, preview.clone(), None, 200).await["action"],
        "none"
    );
    request(&api, "POST", ROLL, json!({}), Some(&first), 200).await;
    let second = latest(&api).await;
    request(
        &api,
        "PUT",
        "/events/_create/b",
        json!({"@timestamp":"2022-01-01T00:00:00Z"}),
        None,
        201,
    )
    .await;
    let file = dir.path().join(FILE);
    let bytes = fs::read(&file).unwrap();
    let plan = request(&api, "POST", KEEP, preview.clone(), None, 200).await;
    assert_eq!(plan["action"], "initialize");
    assert_eq!(plan["candidate_uuid"], first);
    assert_eq!(bytes, fs::read(&file).unwrap());
    let start = apply("initialize", &first);
    request(&api, "POST", KEEP, start.clone(), None, 400).await;
    request(&api, "POST", KEEP, start.clone(), Some(&first), 412).await;
    request(
        &api,
        "POST",
        KEEP,
        apply("initialize", &second),
        Some(&second),
        412,
    )
    .await;
    request(&api, "POST", KEEP, start.clone(), Some(&second), 200).await;
    let wait = request(&api, "POST", KEEP, preview.clone(), None, 200).await;
    assert_eq!(wait["action"], "wait");
    assert_eq!(
        wait["eligible_at"].as_u64().unwrap() - wait["sealed_at"].as_u64().unwrap(),
        86400
    );
    let retire = apply("quarantine", &first);
    request(&api, "POST", KEEP, retire.clone(), Some(&second), 412).await;
    drop(api);
    // Only the isolated fixture clock is moved. Old event timestamps do not count.
    let mut m: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    m["retention"]["sealed_at"][0] = json!(1);
    fs::write(&file, m.to_string()).unwrap();
    let api = app(dir.path()).unwrap();
    request(&api, "POST", KEEP, start, Some(&second), 412).await;
    assert_eq!(
        request(&api, "POST", KEEP, preview.clone(), None, 200).await["action"],
        "quarantine"
    );
    request(&api, "POST", KEEP, retire.clone(), Some(&second), 200).await;
    request(&api, "POST", KEEP, retire, Some(&second), 412).await;
    assert!(fs::read_dir(dir.path()).unwrap().flatten().any(|p| {
        p.file_name()
            .to_string_lossy()
            .starts_with(&format!(".retired-generation-{first}-"))
            && p.path().join("payload/meta.json").is_file()
    }));
    assert_eq!(
        request(&api, "GET", "/events/_count", Value::Null, None, 200).await["count"],
        1
    );
    drop(api);
    let api = app(dir.path()).unwrap();
    request(&api, "DELETE", META, Value::Null, None, 400).await;
    request(&api, "POST", "/events/_search", json!({}), None, 400).await;
    let rolled = request(&api, "POST", ROLL, json!({}), Some(&second), 200).await;
    assert_eq!(rolled["new_index"], ".ds-events-000003");
    drop(api);
    let api = app(dir.path()).unwrap();
    let plan = request(&api, "POST", KEEP, preview, None, 200).await;
    assert_eq!(plan["candidate_uuid"], second);
    assert_eq!(plan["action"], "wait");
    let last = latest(&api).await;
    request(&api, "DELETE", META, Value::Null, Some(&last), 200).await;
    assert!(fs::read_dir(dir.path()).unwrap().flatten().any(|p| {
        p.file_name()
            .to_string_lossy()
            .starts_with(&format!(".retired-generation-{first}-"))
            && p.path().join("payload/meta.json").is_file()
    }));
}
