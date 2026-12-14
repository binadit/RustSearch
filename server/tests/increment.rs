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
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

fn condition(row: &Value) -> String {
    format!(
        "?if_seq_no={}&if_primary_term={}",
        row["_seq_no"].as_u64().unwrap(),
        row["_primary_term"].as_u64().unwrap()
    )
}

const DOC: &str = "/inventory/_doc/a";
const UPDATE: &str = "/inventory/_update/a";
fn change(delta: i64) -> String {
    json!({"script":{"source":"ctx._source.stock += params.delta","params":{"delta":delta}}})
        .to_string()
}

#[tokio::test]
async fn increments_are_durable_and_conditional_retries_do_not_double_apply() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let (status, first) = call(&api, "PUT", DOC, r#"{"stock":7,"product":"shoe"}"#).await;
    assert_eq!(status, 201);
    let path = format!("{UPDATE}{}", condition(&first));
    let (status, second) = call(&api, "POST", &path, &change(-2)).await;
    assert_eq!(status, 200, "{second}");
    assert_eq!(second["_version"], 2);
    assert_eq!(second["result"], "updated");
    assert_eq!(call(&api, "POST", &path, &change(-2)).await.0, 409);
    let path = format!("{UPDATE}{}", condition(&second));
    let request = change(3);
    let (left, right) = tokio::join!(
        call(&api, "POST", &path, &request),
        call(&api, "POST", &path, &request)
    );
    let mut codes = [left.0, right.0];
    codes.sort();
    assert_eq!(codes, [200, 409]);
    let (left, right) = tokio::join!(
        call(&api, "POST", UPDATE, &request),
        call(&api, "POST", UPDATE, &request)
    );
    assert_eq!((left.0, right.0), (200, 200));
    let script = r#"{"script":{"source":" ctx._source.stock+=params.delta; ","lang":"painless","params":{"delta":0}}}"#;
    let (status, last) = call(&api, "POST", UPDATE, script).await;
    assert_eq!(status, 200);
    drop(api);
    let api = app(dir.path()).unwrap();
    let (_, read) = call(&api, "GET", DOC, "").await;
    assert_eq!(condition(&read), condition(&last));
    assert_eq!(read["_source"], json!({"stock":14,"product":"shoe"}));
    assert_eq!(read["_version"], 6);
}

#[tokio::test]
async fn reject_unsupported_scripts_and_invalid_inputs_before_commit() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let data = json!({"stock":8,"flag":true,"title":"shoe","units":[2],"other":null,"price":3.5,"obj":{"inner":2}});
    assert_eq!(call(&api, "PUT", DOC, &data.to_string()).await.0, 201);
    let original = call(&api, "GET", DOC, "").await.1;
    let valid = "ctx._source.stock += params.delta";
    let mut invalid = vec![
        json!({"script":valid}),
        json!({"script":{"source":valid,"params":{}}}),
        json!({"script":{"source":valid,"params":{"delta":1,"extra":2}}}),
        json!({"script":{"source":valid,"params":{"delta":1},"other":false}}),
        json!({"script":{"source":valid,"params":{"delta":1},"lang":null}}),
        json!({"script":{"source":valid,"params":{"delta":1},"lang":"other"}}),
        json!({"script":{"source":valid,"params":[1]}}),
        json!({"script":[valid,{"delta":1}]}),
        json!({"script":{"source":valid,"params":{"delta":1}},"doc":{"stock":9}}),
        json!({"script":{"source":valid,"params":{"delta":1}},"upsert":{"stock":9}}),
        json!({"script":{"source":format!("{}{}",valid," ".repeat(256)),"params":{"delta":1}}}),
    ];
    for field in [
        "units",
        "title",
        "flag",
        "price",
        "other",
        "missing",
        "obj.inner",
        "_id",
        "1x",
        "s tock",
        "a-b",
        "å",
    ] {
        invalid.push(json!({"script":{"source":format!("ctx._source.{field} += params.delta"),"params":{"delta":1}}}));
    }
    for source in [
        "ctx._source.stock = params.delta",
        "ctx._source.stock += 2",
        "ctx._source.stock+=params.other",
        "ctx._source.stock+=params.delta;;",
        "ctx._source.stock+=params.delta; ctx._source.stock+=params.delta",
        "ctx._source.stock+=params.delta // comment",
    ] {
        invalid.push(json!({"script":{"source":source,"params":{"delta":1}}}));
    }
    for delta in [
        json!("1"),
        json!(1.0),
        json!(false),
        Value::Null,
        json!([1]),
        json!(u64::MAX),
    ] {
        invalid.push(json!({"script":{"source":valid,"params":{"delta":delta}}}));
    }
    for request in invalid {
        let (status, response) = call(&api, "POST", UPDATE, &request.to_string()).await;
        assert_eq!(status, 400, "{request}: {response}");
        assert!(!response.to_string().contains("ctx._source"));
    }
    let script = r#"{"source":"ctx._source.stock+=params.delta","params":{"delta":1}}"#;
    for raw in [
        format!(r#"{{"script":{script},"script":{script}}}"#),
        format!(r#"{{"script":{script}}}"#).replace(r#""delta":1"#, r#""delta":1,"delta":2"#),
        format!(r#"{{"script":{script}}}"#).replace(r#""source":"#, r#""source":"bad","source":"#),
        format!("{}{}", change(1), " ".repeat(4096)),
    ] {
        assert_eq!(call(&api, "POST", UPDATE, &raw).await.0, 400);
    }
    assert_eq!(
        call(&api, "POST", "/inventory/_update/absent", &change(1))
            .await
            .0,
        404
    );
    assert_eq!(call(&api, "GET", DOC, "").await.1, original);
}

#[tokio::test]
async fn long_boundaries_and_mapping_are_checked_independently_of_json_type() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (stock, delta) in [(i64::MAX, 1), (i64::MIN, -1)] {
        let body = json!({"stock":stock}).to_string();
        let _ = call(&api, "PUT", DOC, &body).await;
        let before = call(&api, "GET", DOC, "").await.1;
        assert_eq!(before["_source"]["stock"], stock);
        assert_eq!(call(&api, "POST", UPDATE, &change(delta)).await.0, 400);
        assert_eq!(call(&api, "GET", DOC, "").await.1, before);
    }
    let map = json!({"mappings":{"properties":{"stock":{"type":"double"}}}});
    assert_eq!(call(&api, "PUT", "/prices", &map.to_string()).await.0, 200);
    assert_eq!(
        call(&api, "PUT", "/prices/_doc/a", r#"{"stock":1}"#)
            .await
            .0,
        201
    );
    assert_eq!(
        call(&api, "POST", "/prices/_update/a", &change(2)).await.0,
        400
    );
}
