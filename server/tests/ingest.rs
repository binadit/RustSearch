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
const PATH: &str = "/_ingest/pipeline/clean";
fn pipeline() -> Value {
    json!({"processors":[{"trim":{"field":"name"}},{"lowercase":{"field":"name"}},{"rename":{"field":"name","target_field":"label"}},{"set":{"field":"kind","value":"part"}},{"remove":{"field":"unused","ignore_missing":true}}]})
}

#[tokio::test]
async fn persist_simulate_ingest_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", PATH, pipeline()).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(ok(&api, "GET", PATH, "").await["clean"], pipeline());
    let expected = json!({"label":"café","kind":"part"});
    let docs = json!([{"_source":{"name":" CAFÉ "}},{"_source":{}}]);
    for method in ["GET", "POST"] {
        for (path, body) in [
            (
                "/_ingest/pipeline/_simulate",
                json!({"pipeline":pipeline(),"docs":docs}),
            ),
            ("/_ingest/pipeline/clean/_simulate", json!({"docs":docs})),
        ] {
            let result = ok(&api, method, path, body).await;
            assert!(result.get("pipeline").is_none());
            assert_eq!(result["docs"][0]["doc"]["_source"], expected);
            assert!(result["docs"][1]["error"].is_object());
        }
    }
    let url = "/items/_doc/1?pipeline=clean&refresh=true";
    assert_eq!(
        call(&api, "PUT", url, json!({"name":" CAFÉ ","unused":2}))
            .await
            .0,
        201
    );
    assert_eq!(call(&api, "PUT", url, json!({})).await.0, 400);
    assert_eq!(ok(&api, "GET", "/items/_source/1", "").await, expected);
    ok(&api, "DELETE", PATH, "").await;
    assert_eq!(call(&api, "GET", PATH, "").await.0, 404);
    assert_eq!(call(&api, "PUT", url, json!({"name":"other"})).await.0, 400);
    assert_eq!(ok(&api, "GET", "/items/_source/1", "").await, expected);
}
#[tokio::test]
async fn invalid_changes_never_replace_a_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", PATH, pipeline()).await;
    for processor in [
        json!({"script":{"source":"noop"}}),
        json!({"set":{"field":"_index","value":"other"}}),
        json!({"set":{"field":"id","value":"{{key}}"}}),
        json!({"trim":{"field":"a.b"}}),
        json!({"remove":{"field":"x","if":"true"}}),
    ] {
        assert_eq!(
            call(&api, "PUT", PATH, json!({"processors":[processor]}))
                .await
                .0,
            400
        );
    }
    assert_eq!(
        ok(&api, "GET", "/_ingest/pipeline", "").await["clean"],
        pipeline()
    );
    for url in [
        "/items/_doc/a?pipeline=clean&pipeline=clean",
        "/items/_doc/a?pipeline=clean&bogus=1",
        "/items/_bulk?pipeline=clean",
    ] {
        assert_eq!(call(&api, "PUT", url, json!({"name":"ok"})).await.0, 400);
    }
    assert_eq!(call(&api, "GET", "/items", "").await.0, 404);
}

#[tokio::test]
async fn bulk_transform_is_bounded_and_excludes_failed_items_from_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", PATH, pipeline()).await;
    let url = "/items/_bulk?pipeline=clean";
    let rows = concat!(
        "{\"index\":{\"_id\":\"a\"}}\n{\"name\":\" X \"}\n",
        "{\"create\":{\"_id\":\"b\"}}\n{\"ignored\":true}\n",
        "{\"index\":{\"_id\":\"c\"}}\n{\"name\":\" Y \"}\n",
    );
    assert_eq!(call(&api, "POST", url, rows).await.0, 400);
    assert_eq!(
        call(&api, "PUT", "/items/_doc/start", json!({"kind":"seed"}))
            .await
            .0,
        201
    );
    for suffix in ["&pipeline=clean", "&unknown=1"] {
        assert_eq!(
            call(&api, "POST", &format!("{url}{suffix}"), rows).await.0,
            400
        );
    }
    let body = ok(&api, "PUT", url, rows).await;
    assert_eq!(body["errors"], true);
    let items = &body["items"];
    assert_eq!(items[0]["index"]["status"], 201);
    assert_eq!(items[1]["create"]["status"], 400);
    assert_eq!(
        items[2]["index"]["_seq_no"].as_u64().unwrap(),
        items[0]["index"]["_seq_no"].as_u64().unwrap() + 1
    );
    let mapping = ok(&api, "GET", "/items/_mapping", "").await;
    let props = &mapping["items"]["mappings"]["properties"];
    assert!(props.get("label").is_some());
    assert!(props.get("ignored").is_none() && props.get("name").is_none());
    let steps: Vec<_> = (0..12)
        .map(|i| json!({"set":{"field":format!("x{i}"),"value":"x".repeat(900)}}))
        .collect();
    ok(&api, "PUT", PATH, json!({"processors":steps})).await;
    let large: String = (0..800)
        .map(|i| format!("{{\"index\":{{\"_id\":\"big{i}\"}}}}\n{{}}\n"))
        .collect();
    assert_eq!(call(&api, "POST", url, large).await.0, 413);
    assert_eq!(call(&api, "GET", "/items/_doc/big0", "").await.0, 404);
}
#[tokio::test]
async fn convert_precise_integral_ranges_and_invalid_sources() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (kind, good, expected, bad) in [
        (
            "integer",
            json!(["-2147483648", "+0007", 2147483647]),
            json!([-2147483648_i64, 7, 2147483647]),
            json!([
                "-2147483649",
                "2147483648",
                2147483648_i64,
                true,
                1.0,
                "0xff",
                "٢",
                "2e1",
                " 2",
                "",
                ["+1", "x"]
            ]),
        ),
        (
            "LONG",
            json!(["-9223372036854775808", "9223372036854775807", 42]),
            json!([i64::MIN, i64::MAX, 42]),
            json!([
                "-9223372036854775809",
                "9223372036854775808",
                u64::MAX,
                1.5,
                "1.0",
                false
            ]),
        ),
        (
            "boolean",
            json!(["TRUE", "fAlSe", true]),
            json!([true, false, true]),
            json!(["1", "0", 1, 0, "yes", " true", "false "]),
        ),
        (
            "string",
            json!([true, false, "001", i64::MIN, i64::MAX]),
            json!([
                "true",
                "false",
                "001",
                "-9223372036854775808",
                "9223372036854775807"
            ]),
            json!([1.0, 1.5, u64::MAX, ["a", {}]]),
        ),
    ] {
        let mut docs = vec![json!({"_source":{"x":good}}), json!({"_source":{"x":[]}})];
        for v in bad.as_array().unwrap().iter().chain([
            &Value::Null,
            &json!({}),
            &json!([null]),
            &json!([[]]),
            &json!(vec![true; 1025]),
            &json!("1".repeat(65537)),
        ]) {
            docs.push(json!({"_source":{"x":v}}));
        }
        let req =
            json!({"pipeline":{"processors":[{"convert":{"field":"x","type":kind}}]},"docs":docs});
        let v = ok(&api, "POST", "/_ingest/pipeline/_simulate", req).await;
        assert_eq!(v["docs"][0]["doc"]["_source"]["x"], expected);
        assert_eq!(v["docs"][1]["doc"]["_source"]["x"], json!([]));
        for row in &v["docs"].as_array().unwrap()[2..] {
            assert_eq!(row["error"]["type"], "illegal_argument_exception", "{kind}");
        }
    }
}

#[tokio::test]
async fn convert_targets_missing_inputs_and_invalid_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let processor =
        json!({"field":"raw","target_field":"amount","type":"integer","ignore_missing":true});
    ok(
        &api,
        "PUT",
        PATH,
        json!({"processors":[{"convert":processor}]}),
    )
    .await;
    for patch in [
        json!({"field":"x.y"}),
        json!({"type":"auto"}),
        json!({"type":"float"}),
        json!({"type":null}),
        json!({"target_field":""}),
        json!({"target_field":"x.y"}),
        json!({"ignore_missing":1}),
        json!({"ignore_failure":true}),
    ] {
        let mut config = processor.clone();
        config
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert_eq!(
            call(
                &api,
                "PUT",
                PATH,
                json!({"processors":[{"convert":config}]})
            )
            .await
            .0,
            400
        );
    }
    drop(api);
    let api = app(dir.path()).unwrap();
    let data = json!({"docs":[{"_source":{"raw":"007","amount":42}},{"_source":{"amount":9}},{"_source":{"raw":null,"amount":3}},{"_source":{"raw":"not-a-number"}}]});
    let result = ok(&api, "POST", &format!("{PATH}/_simulate"), data.clone()).await;
    assert_eq!(
        result["docs"][0]["doc"]["_source"],
        json!({"raw":"007","amount":7})
    );
    for n in [1, 2] {
        assert_eq!(
            result["docs"][n]["doc"]["_source"],
            data["docs"][n]["_source"]
        );
    }
    assert!(result["docs"][3]["error"].is_object());
    let url = "/items/_doc/1?pipeline=clean";
    assert_eq!(call(&api, "PUT", url, json!({"raw":"42"})).await.0, 201);
    assert_eq!(call(&api, "PUT", url, json!({"raw":"bad"})).await.0, 400);
    assert_eq!(
        ok(&api, "GET", "/items/_doc/1", "").await["_source"],
        json!({"raw":"42","amount":42})
    );
}

#[tokio::test]
async fn convert_copy_budget_is_shared_across_steps_per_document() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let docs = [
        json!("a".repeat(32768)),
        json!("a".repeat(32769)),
        json!(vec![1; 512]),
        json!(vec![1; 513]),
    ]
    .map(|x| json!({"_source":{"x":x}}));
    let req = json!({"pipeline":{"processors":[
        {"convert":{"field":"x","type":"string","target_field":"a"}},
        {"convert":{"field":"x","type":"string","target_field":"b"}}
    ]},"docs":docs});
    let result = ok(&api, "POST", "/_ingest/pipeline/_simulate", req).await;
    for (i, row) in result["docs"].as_array().unwrap().iter().enumerate() {
        assert_eq!(row["error"].is_object(), i % 2 == 1);
    }
}

#[tokio::test]
async fn timestamp_pipeline_survives_restart_and_validates_the_indexed_date() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let pipeline = json!({"processors":[
        {"rename":{"field":"observed","target_field":"@timestamp"}},
        {"trim":{"field":"@timestamp"}}
    ]});
    ok(&api, "PUT", PATH, &pipeline).await;
    for name in ["@timestamp.child", "@other", "_id", "@timestamp "] {
        let invalid = json!({"processors":[{"trim":{"field":name}}]});
        assert_eq!(call(&api, "PUT", PATH, invalid).await.0, 400);
    }
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(ok(&api, "GET", PATH, "").await["clean"], pipeline);
    ok(
        &api,
        "PUT",
        "/events",
        json!({"mappings":{"properties":{"@timestamp":{"type":"date"}}}}),
    )
    .await;
    let url = "/events/_doc/1?pipeline=clean";
    let at = "2026-03-19T13:45:00+01:00";
    assert_eq!(
        call(&api, "PUT", url, json!({"observed":format!(" {at} ")}))
            .await
            .0,
        201
    );
    for bad in [
        json!({"observed":"bad"}),
        json!({"observed":at,"@timestamp":at}),
    ] {
        assert_eq!(call(&api, "PUT", url, bad).await.0, 400);
    }
    assert_eq!(
        ok(&api, "GET", "/events/_source/1", "").await,
        json!({"@timestamp":at})
    );
}
