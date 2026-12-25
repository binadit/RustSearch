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
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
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

async fn rows(api: &Router, index: &str) -> Vec<Value> {
    let mut rows = vec![];
    for id in 0..6 {
        let (_, mut row) = call(api, "GET", &format!("/{index}/_doc/{id}"), "").await;
        row.as_object_mut().unwrap().remove("_index");
        rows.push(row);
    }
    rows
}

/// One index with a mapping and one inferred from its first document.
async fn fixture(api: &Router) {
    let mapping = json!({"mappings":{"properties":{"n":{"type":"long"}}}});
    ok(api, "PUT", "/fixed", mapping).await;
    for index in ["fixed", "inferred"] {
        for id in [0, 1, 2, 3, 1, 1] {
            let path = format!("/{index}/_doc/{id}");
            assert!(call(api, "PUT", &path, json!({"n":id})).await.0 < 300);
        }
        ok(api, "DELETE", &format!("/{index}/_doc/2"), "").await;
    }
}

const BLOCKED: &str = "cluster_block_exception";

#[tokio::test]
async fn a_block_refuses_every_document_write_until_it_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut api = app(dir.path()).unwrap();
    fixture(&api).await;
    ok(
        &api,
        "PUT",
        "/other",
        json!({"mappings":{"properties":{"n":{"type":"long"}}}}),
    )
    .await;
    for index in ["fixed", "inferred"] {
        let before = rows(&api, index).await;
        assert_eq!(
            ok(&api, "PUT", &format!("/{index}/_block/write"), "").await,
            json!({"acknowledged":true,"shards_acknowledged":true,"indices":[{"name":index,"blocked":true}]})
        );
        // The mark survives a restart.
        drop(api);
        api = app(dir.path()).unwrap();
        let settings = ok(&api, "GET", &format!("/{index}/_settings"), "").await;
        assert_eq!(
            settings[index]["settings"]["index"]["blocks"],
            json!({"write":"true"})
        );
        let selected = ok(&api, "GET", "/_settings/index.blocks.write", "").await;
        assert_eq!(
            selected,
            json!({index:{"settings":{"index":{"blocks":{"write":"true"}}}}})
        );
        let all = json!({"query":{"match_all":{}}}).to_string();
        for (method, path, body) in [
            ("PUT", "_doc/0", r#"{"n":9}"#),
            ("POST", "_doc", r#"{"n":9}"#),
            ("PUT", "_create/9", r#"{"n":9}"#),
            ("POST", "_update/0", r#"{"doc":{"n":9}}"#),
            ("DELETE", "_doc/0", ""),
            ("POST", "_delete_by_query", &all),
            ("POST", "_update_by_query", &all),
        ] {
            let (status, reply) = call(&api, method, &format!("/{index}/{path}"), body).await;
            assert_eq!(
                (status, &reply["error"]["type"]),
                (403, &json!(BLOCKED)),
                "{path}"
            );
        }
        // A bulk request answers per action, and other indexes go on.
        let actions = "{\"index\":{\"_id\":\"0\"}}\n{\"n\":9}\n{\"create\":{\"_id\":\"9\"}}\n{\"n\":9}\n{\"delete\":{\"_id\":\"1\"}}\n{\"update\":{\"_id\":\"3\"}}\n{\"doc\":{\"n\":9}}\n";
        let reply = ok(&api, "POST", &format!("/{index}/_bulk"), actions).await;
        assert_eq!(reply["errors"], true);
        for (at, op) in ["index", "create", "delete", "update"].iter().enumerate() {
            let item = &reply["items"][at][op];
            assert_eq!(
                (&item["status"], &item["error"]["type"]),
                (&json!(403), &json!(BLOCKED)),
                "{op}"
            );
        }
        let mixed = format!(
            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"0\"}}}}\n{{\"n\":9}}\n{{\"index\":{{\"_index\":\"other\",\"_id\":\"{index}\"}}}}\n{{\"n\":9}}\n"
        );
        let reply = ok(&api, "POST", "/_bulk", mixed).await;
        let statuses: Vec<_> = (0..2)
            .map(|at| &reply["items"][at]["index"]["status"])
            .collect();
        assert_eq!(statuses, [403, 201]);
        assert_eq!(rows(&api, index).await, before);
        // Reading and administration are not blocked.
        assert_eq!(
            ok(&api, "GET", &format!("/{index}/_count"), "").await["count"],
            3
        );
        ok(&api, "POST", &format!("/{index}/_refresh"), "").await;
        let field = json!({"properties":{"later":{"type":"keyword"}}});
        ok(&api, "PUT", &format!("/{index}/_mapping"), field).await;
        let path = format!("/{index}/_doc/0");
        assert_eq!(call(&api, "PUT", &path, json!({"n":9})).await.0, 403);
        for value in [json!(false), json!(null)] {
            ok(&api, "PUT", &format!("/{index}/_block/write"), "").await;
            let body = json!({"index":{"blocks":{"write":value}}});
            let reply = ok(&api, "PUT", &format!("/{index}/_settings"), body).await;
            assert_eq!(reply, json!({"acknowledged":true}));
            ok(&api, "PUT", &path, json!({"n":9})).await;
        }
        drop(api);
        api = app(dir.path()).unwrap();
        ok(&api, "PUT", &path, json!({"n":9})).await;
    }
}

#[tokio::test]
async fn unclear_blocks_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    ok(&api, "PUT", "/fixed/_alias/current", "").await;
    for (path, body, expected) in [
        ("/fixed/_block/read", "", 400),
        ("/fixed/_block/read_only", "", 400),
        ("/fixed/_block/write", "{}", 400),
        ("/fixed/_block/write?timeout=1s", "", 400),
        ("/current/_block/write", "", 400),
        ("/fix*/_block/write", "", 404),
        ("/absent/_block/write", "", 404),
        ("/absent/_settings", r#"{"index.blocks.write":true}"#, 404),
        ("/fixed/_settings", "", 400),
        (
            "/fixed/_settings",
            r#"{"index.refresh_interval":"1s"}"#,
            400,
        ),
        (
            "/fixed/_settings",
            r#"{"index.blocks.write":true,"index.number_of_replicas":0}"#,
            400,
        ),
        (
            "/fixed/_settings?preserve_existing=true",
            r#"{"index.blocks.write":true}"#,
            400,
        ),
    ] {
        let (status, reply) = call(&api, "PUT", path, body).await;
        assert_eq!(status, expected, "{path} {body}: {reply}");
    }
    ok(&api, "PUT", "/fixed/_doc/0", json!({"n":1})).await;
}

#[tokio::test]
async fn a_clone_is_an_exact_copy_of_a_blocked_index() {
    let dir = tempfile::tempdir().unwrap();
    let mut api = app(dir.path()).unwrap();
    fixture(&api).await;
    for index in ["fixed", "inferred"] {
        let copy = format!("{index}-copy");
        let path = format!("/{index}/_clone/{copy}");
        let (status, reply) = call(&api, "POST", &path, "").await;
        assert_eq!(
            (status, &reply["error"]["type"]),
            (400, &json!("illegal_state_exception"))
        );
        ok(&api, "PUT", &format!("/{index}/_block/write"), "").await;
        assert_eq!(
            ok(&api, "POST", &path, "").await,
            json!({"acknowledged":true,"shards_acknowledged":true,"index":copy})
        );
        assert_eq!(call(&api, "PUT", &path, "").await.0, 400);
        let free = format!("{index}-free");
        let body = json!({"settings":{"index.blocks.write":null}});
        ok(&api, "PUT", &format!("/{index}/_clone/{free}"), body).await;
        drop(api);
        api = app(dir.path()).unwrap();
        let original = rows(&api, index).await;
        assert_eq!(original[1]["_version"], 3);
        for name in [&copy, &free] {
            assert_eq!(rows(&api, name).await, original);
            assert_eq!(
                ok(&api, "GET", &format!("/{name}/_mapping"), "").await[name],
                ok(&api, "GET", &format!("/{index}/_mapping"), "").await[index]
            );
        }
        // The copy keeps the block unless the request removed it, and a
        // revision of the original still guards a write to the copy.
        let (seq, term) = (&original[1]["_seq_no"], &original[1]["_primary_term"]);
        let guarded = format!("_doc/1?if_seq_no={seq}&if_primary_term={term}");
        assert_eq!(
            call(&api, "PUT", &format!("/{copy}/{guarded}"), json!({"n":5}))
                .await
                .0,
            403
        );
        let done = ok(&api, "PUT", &format!("/{free}/{guarded}"), json!({"n":5})).await;
        assert_eq!(done["_version"], 4);
        assert_eq!(rows(&api, index).await, original);
    }
    for (path, body, expected) in [
        ("/fixed/_clone/fixed", "", 400),
        ("/fixed/_clone/Upper", "", 400),
        ("/absent/_clone/new", "", 404),
        ("/fixed/_clone/new", r#"{"aliases":{"x":{}}}"#, 400),
        (
            "/fixed/_clone/new",
            r#"{"settings":{"index.number_of_shards":2}}"#,
            400,
        ),
        ("/fixed/_clone/new?wait_for_active_shards=1", "", 400),
    ] {
        assert_eq!(
            call(&api, "POST", path, body).await.0,
            expected,
            "{path} {body}"
        );
    }
    assert_eq!(call(&api, "GET", "/new/_settings", "").await.0, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn no_write_lands_after_a_block_was_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    for round in 0..5 {
        let writers: Vec<_> = (0..4)
            .map(|writer| {
                let api = api.clone();
                tokio::spawn(async move {
                    let mut done = 0;
                    for n in 0.. {
                        let path = format!("/fixed/_doc/w{round}-{writer}-{n}");
                        match call(&api, "PUT", &path, json!({"n":n})).await.0 {
                            201 => done += 1,
                            403 => return done,
                            429 => tokio::task::yield_now().await,
                            other => panic!("unexpected {other}"),
                        }
                    }
                    unreachable!()
                })
            })
            .collect();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        while call(&api, "PUT", "/fixed/_block/write", "").await.0 == 429 {}
        let count = async || ok(&api, "GET", "/fixed/_count", "").await["count"].as_u64();
        let frozen = count().await;
        let mut landed = 0;
        for writer in writers {
            // A writer that is never refused must fail this test, not hang it.
            let limit = std::time::Duration::from_secs(20);
            let done = tokio::time::timeout(limit, writer).await;
            landed += done.expect("writes went on after the block").unwrap();
        }
        assert!(landed > 0);
        assert_eq!(count().await, frozen);
        ok(
            &api,
            "PUT",
            "/fixed/_settings",
            json!({"blocks.write":false}),
        )
        .await;
    }
}
