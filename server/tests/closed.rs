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

async fn fails(api: &Router, method: &str, path: &str, body: impl ToString, status: u16) -> String {
    let (got, result) = call(api, method, path, body).await;
    assert_eq!(got, status, "{method} {path}: {result}");
    result["error"]["type"].as_str().unwrap_or("").to_owned()
}

const CLOSED: &str = "index_closed_exception";
const MAPPING: &str = r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#;

/// One index with a mapping and one inferred from its first document.
async fn fixture(api: &Router) {
    ok(api, "PUT", "/fixed", MAPPING).await;
    for index in ["fixed", "inferred", "other"] {
        for id in [1, 2, 3, 2] {
            let path = format!("/{index}/_doc/{id}");
            assert!(call(api, "PUT", &path, json!({"n":id})).await.0 < 300);
        }
        ok(api, "DELETE", &format!("/{index}/_doc/3"), "").await;
    }
}

async fn rows(api: &Router, index: &str) -> Value {
    ok(
        api,
        "POST",
        &format!("/{index}/_mget"),
        json!({"ids":["1","2","3"]}),
    )
    .await
}

#[tokio::test]
async fn a_closed_index_refuses_everything_and_opens_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let mut api = app(dir.path()).unwrap();
    fixture(&api).await;
    let all = r#"{"query":{"match_all":{}}}"#;
    for index in ["fixed", "inferred"] {
        let before = rows(&api, index).await;
        let close = format!("/{index}/_close");
        assert_eq!(
            ok(&api, "POST", &close, "").await,
            json!({"acknowledged":true,"shards_acknowledged":true,"indices":{index:{"closed":true}}})
        );
        // Also after a restart, and closing again changes nothing.
        drop(api);
        api = app(dir.path()).unwrap();
        assert_eq!(
            ok(&api, "POST", &close, "").await,
            json!({"acknowledged":true,"shards_acknowledged":false,"indices":{}})
        );
        let bulk = "{\"index\":{\"_id\":\"9\"}}\n{\"n\":9}\n";
        for (method, action, body) in [
            ("GET", "", ""),
            ("GET", "/_mapping", ""),
            ("GET", "/_settings", ""),
            ("PUT", "/_settings", r#"{"index.blocks.write":true}"#),
            ("PUT", "/_block/write", ""),
            (
                "PUT",
                "/_mapping",
                r#"{"properties":{"m":{"type":"long"}}}"#,
            ),
            ("GET", "/_mapping/field/n", ""),
            ("GET", "/_doc/1", ""),
            ("GET", "/_source/1", ""),
            ("PUT", "/_doc/9", r#"{"n":9}"#),
            ("PUT", "/_doc/1?if_seq_no=0&if_primary_term=1", r#"{"n":9}"#),
            ("POST", "/_doc", r#"{"n":9}"#),
            ("PUT", "/_create/9", r#"{"n":9}"#),
            ("POST", "/_update/1", r#"{"doc":{"n":9}}"#),
            ("DELETE", "/_doc/1", ""),
            ("POST", "/_bulk", bulk),
            ("POST", "/_mget", r#"{"ids":["1"]}"#),
            ("POST", "/_search", all),
            ("POST", "/_count", all),
            ("POST", "/_validate/query", all),
            ("POST", "/_explain/1", all),
            ("POST", "/_analyze", r#"{"field":"n","text":"a"}"#),
            ("GET", "/_field_caps?fields=n", ""),
            ("GET", "/_termvectors/1?fields=n", ""),
            ("POST", "/_delete_by_query", all),
            ("POST", "/_update_by_query", all),
            ("GET", "/_stats/docs", ""),
            ("GET", "/_segments", ""),
            ("POST", "/_refresh", ""),
            ("POST", "/_flush", ""),
            ("POST", "/_forcemerge", ""),
            ("GET", "/_alias", ""),
            ("PUT", "/_alias/name", ""),
            ("POST", "/_clone/copy", ""),
            ("POST", "/_search/point_in_time?keep_alive=30s", ""),
        ] {
            let kind = fails(&api, method, &format!("/{index}{action}"), body, 400).await;
            assert_eq!(kind, CLOSED, "{method} {action}");
        }
        for (path, body) in [
            ("/_count", all),
            (
                "/_search",
                r#"{"query":{"match_all":{}},"sort":[{"n":"asc"},{"_id":"asc"},{"_index":"asc"}]}"#,
            ),
        ] {
            let path = format!("/{index},other{path}");
            assert_eq!(fails(&api, "POST", &path, body, 400).await, CLOSED);
        }
        let item = json!({"docs":[{"_index":index,"_id":"1"},{"_index":"other","_id":"1"}]});
        let docs = ok(&api, "POST", "/_mget", item).await;
        assert_eq!(docs["docs"][0]["error"]["type"], CLOSED);
        assert_eq!(docs["docs"][1]["found"], true);
        let searches =
            format!("{{\"index\":\"{index}\"}}\n{all}\n{{\"index\":\"other\"}}\n{all}\n");
        let answers = ok(&api, "POST", "/_msearch", searches).await;
        assert_eq!(answers["responses"][0]["error"]["type"], CLOSED);
        assert_eq!(answers["responses"][1]["status"], 200);
        let global =
            format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"9\"}}}}\n{{\"n\":9}}\n");
        assert_eq!(fails(&api, "POST", "/_bulk", global, 400).await, CLOSED);
        // The name stays taken, for an index, an alias, a copy and a stream.
        assert_eq!(call(&api, "HEAD", &format!("/{index}"), "").await.0, 200);
        let taken = "resource_already_exists_exception";
        assert_eq!(
            fails(&api, "PUT", &format!("/{index}"), MAPPING, 400).await,
            taken
        );
        let copy = json!({"source":{"index":"other"},"dest":{"index":index}});
        assert!(call(&api, "POST", "/_reindex", copy).await.0 >= 400);
        for action in [
            json!({"add":{"index":"other","alias":index}}),
            json!({"add":{"indices":["other"],"alias":index,"is_write_index":false}}),
        ] {
            let actions = json!({"actions":[action]});
            assert_eq!(call(&api, "POST", "/_aliases", actions).await.0, 400);
        }
        let listed = ok(&api, "GET", &format!("/_resolve/index/{index}"), "").await;
        assert_eq!(
            listed["indices"],
            json!([{"name":index,"attributes":["closed"]}])
        );
        // Everything that lists open indexes goes on without it.
        assert_eq!(ok(&api, "GET", "/other/_count", "").await["count"], 2);
        assert!(ok(&api, "GET", "/_mapping", "").await.get(index).is_none());
        for _ in 0..2 {
            assert_eq!(
                ok(&api, "POST", &format!("/{index}/_open"), "").await,
                json!({"acknowledged":true,"shards_acknowledged":true})
            );
        }
        assert_eq!(rows(&api, index).await, before);
        drop(api);
        api = app(dir.path()).unwrap();
        assert_eq!(rows(&api, index).await, before);
        let (status, reply) = call(&api, "PUT", &format!("/{index}/_doc/9"), r#"{"n":9}"#).await;
        assert_eq!((status, reply["_seq_no"].as_u64()), (201, Some(5)));
    }
}

#[tokio::test]
async fn closing_frees_a_place_and_opening_needs_one() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for n in 0..32 {
        ok(&api, "PUT", &format!("/i{n}"), MAPPING).await;
    }
    fails(&api, "PUT", "/extra", MAPPING, 400).await;
    ok(&api, "POST", "/i0/_close", "").await;
    ok(&api, "PUT", "/extra", MAPPING).await;
    fails(&api, "POST", "/i0/_open", "", 400).await;
    assert_eq!(fails(&api, "GET", "/i0/_count", "", 400).await, CLOSED);
    drop(api);
    // 32 open indexes and a closed one start again.
    let api = app(dir.path()).unwrap();
    // A closed index can be removed, and its name is free afterwards.
    ok(&api, "DELETE", "/i0", "").await;
    assert_eq!(call(&api, "HEAD", "/i0", "").await.0, 404);
    fails(&api, "POST", "/i0/_open", "", 404).await;
    ok(&api, "DELETE", "/extra", "").await;
    ok(&api, "PUT", "/i0", MAPPING).await;
    assert_eq!(ok(&api, "GET", "/i0/_count", "").await["count"], 0);
}

#[tokio::test]
async fn names_that_cannot_be_closed_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    ok(&api, "PUT", "/fixed/_alias/name", "").await;
    for path in ["/fixed", "/name"] {
        for action in ["_close", "_open"] {
            // An open index with an alias may be opened again, not closed.
            let expected = if path == "/fixed" && action == "_open" {
                200
            } else {
                400
            };
            let status = call(&api, "POST", &format!("{path}/{action}"), "").await.0;
            assert_eq!(status, expected, "{path}/{action}");
        }
    }
    for action in ["_close", "_open"] {
        fails(&api, "POST", &format!("/absent/{action}"), "", 404).await;
        for path in ["/*", "/fixed,other", "/_all"] {
            assert!(call(&api, "POST", &format!("{path}/{action}"), "").await.0 >= 400);
        }
        let path = format!("/other/{action}");
        assert_eq!(
            call(&api, "POST", &format!("{path}?timeout=1s"), "")
                .await
                .0,
            400
        );
        assert_eq!(call(&api, "POST", &path, "{}").await.0, 400);
    }
    assert_eq!(ok(&api, "GET", "/other/_count", "").await["count"], 2);
}

#[tokio::test]
async fn a_close_ends_points_in_time_and_keeps_the_name_from_streams() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let opened = "/fixed/_search/point_in_time?keep_alive=30s";
    let id = ok(&api, "POST", opened, "").await["pit_id"].clone();
    let page = json!({"size":2,"query":{"match_all":{}},"pit":{"id":id},"sort":[{"n":"asc"},{"_id":"asc"}]});
    ok(&api, "POST", "/_search", &page).await;
    for action in ["_close", "_open"] {
        ok(&api, "POST", &format!("/fixed/{action}"), "").await;
        assert_eq!(
            call(&api, "POST", "/_search", &page).await.0,
            404,
            "{action}"
        );
    }
    ok(&api, "POST", "/fixed/_close", "").await;
    let template = json!({"data_stream":{},"index_patterns":["fixed"],"template":{"mappings":{"properties":{"@timestamp":{"type":"date"}}}}});
    ok(&api, "PUT", "/_index_template/taken", template).await;
    fails(&api, "PUT", "/_data_stream/fixed", "", 400).await;
    ok(&api, "DELETE", "/fixed", "").await;
    ok(&api, "PUT", "/_data_stream/fixed", "").await;
}

#[tokio::test]
async fn damaged_files_leave_the_index_closed() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let before = rows(&api, "fixed").await;
    ok(&api, "POST", "/fixed/_close", "").await;
    let meta = dir.path().join("index-fixed/meta.json");
    let kept = std::fs::read(&meta).unwrap();
    std::fs::write(&meta, "{").unwrap();
    assert!(call(&api, "POST", "/fixed/_open", "").await.0 >= 500);
    assert_eq!(fails(&api, "GET", "/fixed/_count", "", 400).await, CLOSED);
    drop(api);
    // The rest of the catalog still starts.
    let api = app(dir.path()).unwrap();
    assert_eq!(ok(&api, "GET", "/other/_count", "").await["count"], 2);
    std::fs::write(&meta, kept).unwrap();
    ok(&api, "POST", "/fixed/_open", "").await;
    assert_eq!(rows(&api, "fixed").await, before);
}

/// Repeat only what a busy server refuses.
async fn settle(api: &Router, path: &str) {
    loop {
        match call(api, "POST", path, "").await {
            (200, _) => return,
            (429, _) => {}
            (status, error) => panic!("{path} {status}: {error}"),
        }
    }
}

/// Requests that still run finish on the open index, later ones are refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_close_during_writes_keeps_what_was_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", "/busy", MAPPING).await;
    let mut landed = 0;
    for _ in 0..5 {
        let writers: Vec<_> = (0..3)
            .map(|_| {
                let api = api.clone();
                tokio::spawn(async move {
                    let mut landed = 0u64;
                    loop {
                        match call(&api, "POST", "/busy/_doc", r#"{"n":1}"#).await {
                            (201, _) => landed += 1,
                            (429, _) => {}
                            (400, error) => {
                                assert_eq!(error["error"]["type"], CLOSED);
                                return landed;
                            }
                            (status, error) => panic!("{status}: {error}"),
                        }
                    }
                })
            })
            .collect();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        settle(&api, "/busy/_close").await;
        for writer in writers {
            landed += tokio::time::timeout(std::time::Duration::from_secs(20), writer)
                .await
                .expect("a writer was never refused")
                .unwrap();
        }
        settle(&api, "/busy/_open").await;
        let count = ok(&api, "GET", "/busy/_count", "").await["count"].clone();
        assert_eq!(count.as_u64(), Some(landed));
    }
    assert!(landed > 0);
}

#[tokio::test]
async fn a_server_that_others_follow_keeps_its_indexes_open() {
    use rustsearch_server::bound_publisher_app;
    let root = tempfile::tempdir().unwrap();
    let (data, feed) = (root.path().join("data"), root.path().join("feed"));
    let api = bound_publisher_app(&data, feed.clone()).unwrap();
    ok(&api, "PUT", "/shared", MAPPING).await;
    for action in ["_close", "_open"] {
        fails(&api, "POST", &format!("/shared/{action}"), "", 400).await;
    }
    ok(&api, "GET", "/shared/_count", "").await;
    drop(api);
    // Closed before publication started: refuse, instead of publishing a
    // state in which the index seems deleted.
    let alone = root.path().join("alone");
    let api = app(&alone).unwrap();
    ok(&api, "PUT", "/shared", MAPPING).await;
    ok(&api, "POST", "/shared/_close", "").await;
    drop(api);
    assert!(bound_publisher_app(&alone, root.path().join("second")).is_err());
    let api = app(&alone).unwrap();
    ok(&api, "POST", "/shared/_open", "").await;
}
