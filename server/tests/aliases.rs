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

async fn setup(api: &Router) {
    for index in ["blue", "green"] {
        let path = format!("/{index}/_doc/a");
        assert_eq!(
            call(api, "PUT", &path, json!({"edition":index})).await.0,
            201
        );
    }
    let body = json!({"actions":[{"add":{"index":"blue","alias":"live"}}]});
    assert_eq!(
        ok(api, "POST", "/_aliases", body).await["acknowledged"],
        true
    );
}

async fn verify(api: &Router, index: &str) {
    ok(api, "HEAD", "/_alias/live", "").await;
    let metadata = ok(api, "GET", "/_alias/live", "").await;
    assert_eq!(metadata, json!({(index):{"aliases":{"live":{}}}}));
    let source = json!({"edition":index});
    let doc = ok(api, "GET", "/live/_doc/a", "").await;
    assert_eq!(doc["_index"], index);
    assert_eq!(doc["_source"], source);
    assert_eq!(ok(api, "GET", "/live/_source/a", "").await, source);
    let mapping = ok(api, "GET", "/live/_mapping", "").await;
    assert_eq!(
        mapping[index]["mappings"]["properties"]["edition"]["type"],
        "text"
    );
    let query = json!({"query":{"term":{"edition.keyword":index}}});
    assert_eq!(ok(api, "POST", "/live/_count", &query).await["count"], 1);
    let hits = ok(api, "POST", "/live/_search", query).await;
    assert_eq!(hits["hits"]["total"]["value"], 1);
    assert_eq!(hits["hits"]["hits"][0]["_index"], index);
}

#[tokio::test]
async fn switch_is_atomic_and_alias_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "HEAD", "/_alias/live", "").await.0, 404);
    setup(&api).await;
    verify(&api, "blue").await;
    let swap = |target: &str| {
        json!({"actions":[
            {"remove":{"index":"blue","alias":"live"}},
            {"add":{"index":target,"alias":"live"}}
        ]})
    };
    let failed = call(&api, "POST", "/_aliases", swap("missing")).await;
    assert!(matches!(failed.0, 400 | 404), "{failed:?}");
    verify(&api, "blue").await;
    drop(api);
    let api = app(dir.path()).unwrap();
    verify(&api, "blue").await;
    assert_eq!(
        ok(&api, "POST", "/_aliases", swap("green")).await["acknowledged"],
        true
    );
    verify(&api, "green").await;
    ok(&api, "DELETE", "/blue", "").await;
    drop(api);
    let api = app(dir.path()).unwrap();
    verify(&api, "green").await;
    ok(
        &api,
        "POST",
        "/_aliases",
        json!({"actions":[{"remove":{"index":"green","alias":"live"}}]}),
    )
    .await;
    drop(api);
    let api = app(dir.path()).unwrap();
    for method in ["GET", "HEAD"] {
        assert_eq!(call(&api, method, "/_alias/live", "").await.0, 404);
    }
    assert_eq!(call(&api, "GET", "/live/_doc/a", "").await.0, 404);
    ok(&api, "DELETE", "/green", "").await;
}

#[tokio::test]
async fn writes_and_invalid_alias_operations_cannot_change_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    for (method, path, body) in [
        ("PUT", "/live/_doc/a", r#"{"edition":"bad"}"#),
        ("POST", "/live/_update/a", r#"{"doc":{"edition":"bad"}}"#),
        ("POST", "/live/_doc", r#"{"edition":"bad"}"#),
        ("PUT", "/live/_create/b", r#"{"edition":"bad"}"#),
        ("POST", "/live/_bulk", "{\"delete\":{\"_id\":\"a\"}}\n"),
        ("DELETE", "/live/_doc/a", ""),
        (
            "PUT",
            "/live",
            r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#,
        ),
        ("DELETE", "/live", ""),
        ("DELETE", "/blue", ""),
    ] {
        let (code, result) = call(&api, method, path, body).await;
        assert!(
            matches!(code, 400 | 403 | 409),
            "{method} {path}: {code} {result}"
        );
    }
    for body in [
        json!({"actions":[]}),
        json!({"actions":[{"add":{"index":"blue","alias":"green"}}]}),
        json!({"actions":[{"add":{"index":"green","alias":"live"}}]}),
        json!({"actions":[{"add":{"index":"blue","alias":"../bad"}}]}),
        json!({"actions":[{"add":{"index":"blue","alias":"other","filter":{"term":{"n":2}}}}]}),
        json!({"actions":[{"add":{"index":"blue","alias":"other","is_write_index":"true"}}]}),
        json!({"actions":[{"remove_index":{"index":"blue"}}]}),
        json!({"actions":[{"remove":{"index":"blue","alias":"live"}},{"add":{"index":"green","alias":"live","routing":"unknown"}}]}),
    ] {
        let (code, result) = call(&api, "POST", "/_aliases", &body).await;
        assert!(matches!(code, 400 | 409), "{body}: {code} {result}");
    }
    verify(&api, "blue").await;
    assert_eq!(ok(&api, "POST", "/blue/_count", "{}").await["count"], 1);
    assert_eq!(call(&api, "GET", "/_alias/other", "").await.0, 404);
}

#[tokio::test]
async fn invalid_persisted_aliases_fail_closed_without_rewriting_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "PUT", "/blue/_doc/a", json!({"edition":"blue"}))
            .await
            .0,
        201
    );
    drop(api);
    let path = dir.path().join(".aliases.json");
    for metadata in [
        "{",
        r#"{"live":"missing"}"#,
        r#"{"blue":"blue"}"#,
        r#"{"live":"blue","nested":"live"}"#,
        r#"{"../outside":"blue"}"#,
        r#"{"live":["blue"]}"#,
    ] {
        std::fs::write(&path, metadata).unwrap();
        assert!(app(dir.path()).is_err(), "accepted {metadata}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), metadata);
    }
    std::fs::write(&path, r#"{"live":"blue"}"#).unwrap();
    let api = app(dir.path()).unwrap();
    verify(&api, "blue").await;
}

#[tokio::test]
async fn read_only_follower_refuses_alias_changes_before_target_lookup() {
    use rustsearch_server::replicated_app;
    let data = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let primary = tempfile::tempdir().unwrap();
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    let body = json!({"actions":[{"add":{"index":"absent","alias":"live"}}]});
    let (status, error) = call(&api, "POST", "/_aliases", body).await;
    assert_eq!(status, 403, "{error}");
    assert_eq!(error["error"]["reason"], "read-only replica");
    assert!(!data.path().join(".aliases.json").exists());
}

#[tokio::test]
async fn reindex_cannot_create_a_physical_index_over_an_alias() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let body = json!({"source":{"index":"green"},"dest":{"index":"live"}});
    let (status, error) = call(&api, "POST", "/_reindex", body).await;
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["error"]["type"], "resource_already_exists_exception");
    assert!(!dir.path().join("index-live").exists());
    verify(&api, "blue").await;
}

#[tokio::test]
async fn analyze_and_multi_search_share_the_logical_read_name() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let token = ok(
        &api,
        "POST",
        "/live/_analyze",
        json!({"field":"edition","text":"BLUE"}),
    )
    .await;
    assert_eq!(token["tokens"][0]["token"], "blue");
    let result = ok(
        &api,
        "POST",
        "/live/_msearch",
        "{}\n{}\n{\"index\":\"live\"}\n{}\n",
    )
    .await;
    for hit in result["responses"].as_array().unwrap() {
        assert_eq!(hit["hits"]["hits"][0]["_index"], "blue");
    }
    assert_eq!(
        call(
            &api,
            "POST",
            "/live/_msearch",
            "{\"index\":\"green\"}\n{}\n"
        )
        .await
        .0,
        403
    );
}

fn flag(index: &str, flag: bool) -> Value {
    json!({"actions":[{"add":{"index":index,"alias":"live","is_write_index":flag}}]})
}

#[tokio::test]
async fn explicit_alias_writes_are_pinned_to_a_local_physical_target() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    ok(&api, "POST", "/_aliases", flag("blue", true)).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", "/_alias/live", "").await["blue"]["aliases"]["live"]["is_write_index"],
        true
    );
    let q = "?require_alias=true";
    for (method, path) in [
        ("PUT", "/live/_doc/b"),
        ("POST", "/live/_doc"),
        ("PUT", "/live/_create/c"),
    ] {
        let (status, doc) = call(
            &api,
            method,
            &format!("{path}{q}"),
            json!({"edition":"one"}),
        )
        .await;
        assert_eq!(status, 201);
        assert_eq!(doc["_index"], "blue");
    }
    let previous = ok(
        &api,
        "POST",
        "/live/_update/a?require_alias=true",
        json!({"doc":{"edition":"updated"}}),
    )
    .await;
    assert_eq!(previous["_index"], "blue");
    let bulk = ok(
        &api,
        "POST",
        "/live/_bulk?require_alias=true",
        "{\"index\":{\"_index\":\"live\",\"_id\":\"bulk\"}}\n{\"edition\":\"bulk\"}\n",
    )
    .await;
    assert_eq!(bulk["items"][0]["index"]["_index"], "blue");
    for name in ["blue", "green"] {
        assert_eq!(
            call(
                &api,
                "POST",
                "/live/_bulk",
                format!("{{\"delete\":{{\"_id\":\"a\",\"_index\":\"{name}\"}}}}\n")
            )
            .await
            .0,
            400
        );
    }
    assert_eq!(
        call(
            &api,
            "POST",
            "/_bulk",
            "{\"delete\":{\"_index\":\"live\",\"_id\":\"a\"}}\n"
        )
        .await
        .0,
        400
    );
    assert_eq!(call(&api, "POST", "/live/_refresh", "").await.0, 400);
    assert_eq!(call(&api, "DELETE", "/live", "").await.0, 400);
    assert_eq!(call(&api, "PUT", "/live", "{}").await.0, 400);
    assert_eq!(
        ok(&api, "DELETE", "/live/_doc/c", "").await["_index"],
        "blue"
    );
    let swap = json!({"actions":[{"remove":{"index":"blue","alias":"live"}},{"add":{"index":"green","alias":"live","is_write_index":true}}]});
    ok(&api, "POST", "/_aliases", swap).await;
    let stale = format!(
        "/live/_doc/a?if_seq_no={}&if_primary_term={}&require_alias=true",
        previous["_seq_no"], previous["_primary_term"]
    );
    assert_eq!(
        call(&api, "PUT", &stale, json!({"edition":"wrong"}))
            .await
            .0,
        409
    );
    assert_eq!(
        ok(&api, "GET", "/blue/_doc/a", "").await["_source"]["edition"],
        "updated"
    );
    assert_eq!(
        ok(&api, "GET", "/green/_doc/a", "").await["_source"]["edition"],
        "green"
    );
    ok(&api, "POST", "/_aliases", flag("green", false)).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", "/_alias/live", "").await["green"]["aliases"]["live"]["is_write_index"],
        false
    );
    assert_eq!(call(&api, "DELETE", "/live/_doc/a", "").await.0, 400);
}

#[tokio::test]
async fn required_alias_and_import_guards_cannot_create_or_redirect() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    ok(&api, "POST", "/_aliases", flag("blue", true)).await;
    let marker = "a".repeat(64);
    ok(&api,"PUT","/import",json!({"mappings":{"_meta":{"rustsearch_import_id":marker},"properties":{"edition":{"type":"keyword"}}}})).await;
    assert_eq!(
        call(&api, "POST", "/_aliases", flag("import", true))
            .await
            .0,
        400
    );
    let replace = json!({"actions":[{"remove":{"index":"blue","alias":"live"}},{"add":{"index":"import","alias":"live","is_write_index":true}}]});
    assert_eq!(call(&api, "POST", "/_aliases", replace).await.0, 400);
    for (route, body) in [
        ("/live/_create/x", "{\"edition\":\"no\"}"),
        ("/live/_bulk", "{\"delete\":{\"_id\":\"a\"}}\n"),
    ] {
        let req = Request::post(route)
            .header("x-rustsearch-import-id", &marker)
            .body(Body::from(body))
            .unwrap();
        assert_eq!(api.clone().oneshot(req).await.unwrap().status(), 400);
    }
    assert_eq!(ok(&api, "GET", "/blue/_count", "").await["count"], 1);
    ok(
        &api,
        "POST",
        "/_aliases",
        json!({"actions":[{"remove":{"index":"blue","alias":"live"}}]}),
    )
    .await;
    for name in ["blue", "live"] {
        assert_eq!(
            call(
                &api,
                "PUT",
                &format!("/{name}/_doc/x?require_alias=true"),
                json!({"edition":"no"})
            )
            .await
            .0,
            404
        );
        assert_eq!(
            call(
                &api,
                "POST",
                &format!("/{name}/_bulk?require_alias=true"),
                "{\"index\":{\"_id\":\"x\"}}\n{\"edition\":\"no\"}\n"
            )
            .await
            .0,
            404
        );
    }
    for path in [
        "/live/_doc/x?require_alias=true&require_alias=false",
        "/live/_doc/x?require_alias=2",
    ] {
        assert_eq!(
            call(&api, "PUT", path, json!({"edition":"no"})).await.0,
            400
        );
    }
    assert_eq!(call(&api, "HEAD", "/live", "").await.0, 404);
    assert!(!dir.path().join("index-live").exists());
    drop(api);
    std::fs::write(
        dir.path().join(".aliases.json"),
        r#"{"live":{"index":"import","is_write_index":true}}"#,
    )
    .unwrap();
    assert!(app(dir.path()).is_err());
}

#[tokio::test]
async fn concurrent_switches_and_scoped_bulk_keep_each_batch_on_one_target() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    ok(&api, "POST", "/_aliases", flag("blue", true)).await;
    let writer = api.clone();
    let writes = tokio::spawn(async move {
        let mut results = Vec::new();
        for i in 0..8 {
            let mut batch = String::new();
            for j in 0..3 {
                batch.push_str(&format!("{{\"index\":{{\"_id\":\"{i}-{j}\",\"_index\":\"live\"}}}}\n{{\"edition\":\"x\"}}\n"));
            }
            let result = ok(&writer, "POST", "/live/_bulk?require_alias=true", batch).await;
            assert_eq!(result["errors"], false);
            let name = result["items"][0]["index"]["_index"].as_str().unwrap();
            assert!(matches!(name, "blue" | "green"));
            assert!(
                result["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|v| v["index"]["_index"] == name)
            );
            results.push(name.to_owned());
        }
        results
    });
    let mut previous = "blue";
    for i in 0..16 {
        let next = if i % 2 == 0 { "green" } else { "blue" };
        ok(&api,"POST","/_aliases",json!({"actions":[{"remove":{"index":previous,"alias":"live"}},{"add":{"index":next,"alias":"live","is_write_index":true}}]})).await;
        previous = next;
    }
    for (i, target) in writes.await.unwrap().iter().enumerate() {
        let other = if target == "blue" { "green" } else { "blue" };
        for j in 0..3 {
            let path = format!("/_doc/{i}-{j}");
            assert_eq!(
                call(&api, "GET", &format!("/{target}{path}"), "").await.0,
                200
            );
            assert_eq!(
                call(&api, "GET", &format!("/{other}{path}"), "").await.0,
                404
            );
        }
    }
}

#[tokio::test]
async fn listings_return_every_binding_and_empty_index_without_expanding_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for index in ["/blue", "/green"] {
        ok(
            &api,
            "PUT",
            index,
            json!({"mappings":{"properties":{"sku":{"type":"keyword"}}}}),
        )
        .await;
    }
    ok(
        &api,
        "POST",
        "/_aliases",
        json!({"actions":[
            {"add":{"index":"blue","alias":"a","is_write_index":true}},
            {"add":{"index":"blue","alias":"b","is_write_index":false}}
        ]}),
    )
    .await;
    let both = json!({"aliases":{"a":{"is_write_index":true},"b":{"is_write_index":false}}});
    for path in ["/_alias", "/_aliases"] {
        assert_eq!(
            ok(&api, "GET", path, "").await,
            json!({"blue":both,"green":{"aliases":{}}})
        );
    }
    assert_eq!(
        ok(&api, "GET", "/blue/_alias/a", "").await,
        json!({"blue":{"aliases":{"a":{"is_write_index":true}}}})
    );
    for path in ["/green/_alias/a", "/absent/_alias"] {
        assert_eq!(call(&api, "HEAD", path, "").await.0, 404);
    }
    for path in [
        "/_alias?expand_wildcards=all",
        "/blue/_alias/a*",
        "/blue,green/_alias",
    ] {
        assert_eq!(call(&api, "GET", path, "").await.0, 400);
    }
}

#[tokio::test]
async fn named_alias_methods_share_atomic_updates_and_protect_other_bindings() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    for route in ["_alias", "_aliases"] {
        let path = format!("/blue/{route}/current");
        let wrong = format!("/green/{route}/current");
        assert_eq!(
            ok(&api, "PUT", &path, "").await,
            json!({"acknowledged":true})
        );
        assert_eq!(
            ok(&api, "GET", "/blue/_alias/current", "").await,
            json!({"blue":{"aliases":{"current":{}}}})
        );
        assert_eq!(
            call(
                &api,
                "PUT",
                "/current/_doc/a?require_alias=true",
                json!({"edition":"new"})
            )
            .await
            .0,
            400
        );
        ok(&api, "POST", &path, json!({"is_write_index":true})).await;
        for (method, other, body, expected) in [
            ("POST", wrong.clone(), "{}", 400),
            ("DELETE", wrong, "", 404),
            ("PUT", path.clone(), r#"{"is_write_index":"false"}"#, 400),
            ("PUT", path.clone(), r#"{"index":"green"}"#, 400),
            ("POST", path.clone(), r#"{"alias":"another"}"#, 400),
            ("POST", path.clone(), r#"{"filter":{}}"#, 400),
            ("PUT", format!("{path}?is_write_index=false"), "", 400),
            ("DELETE", path.clone(), "{}", 400),
            ("DELETE", format!("/blue/{route}/*"), "", 400),
            ("POST", format!("/absent/{route}/current"), "{}", 404),
        ] {
            assert_eq!(
                call(&api, method, &other, body).await.0,
                expected,
                "{method} {other}"
            );
        }
        assert_eq!(
            ok(&api, "GET", "/blue/_alias/current", "").await,
            json!({"blue":{"aliases":{"current":{"is_write_index":true}}}})
        );
        ok(&api, "PUT", &path, json!({"is_write_index":false})).await;
        assert_eq!(
            ok(&api, "DELETE", &path, "").await,
            json!({"acknowledged":true})
        );
        let (status, error) = call(&api, "DELETE", &path, "").await;
        assert_eq!(status, 404);
        assert_eq!(error["error"]["type"], "aliases_not_found_exception");
    }
}

#[tokio::test]
async fn the_body_supplies_only_what_the_path_leaves_out() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let (index, alias, both) = (
        json!({"index":"blue"}),
        json!({"alias":"current"}),
        json!({"index":"blue","alias":"current","is_write_index":true}),
    );
    for (method, path, body, writes) in [
        ("PUT", "/_alias", &both, true),
        ("PUT", "/_alias/current", &index, false),
        ("POST", "/_alias/current", &index, false),
        ("PUT", "/_aliases/current", &index, false),
        ("POST", "/_aliases/current", &index, false),
        ("PUT", "/blue/_alias", &alias, false),
        ("PUT", "/blue/_aliases", &alias, false),
    ] {
        assert_eq!(
            ok(&api, method, path, body).await,
            json!({"acknowledged":true})
        );
        let flag = if writes {
            json!({"is_write_index":true})
        } else {
            json!({})
        };
        assert_eq!(
            ok(&api, "GET", "/_alias/current", "").await,
            json!({"blue":{"aliases":{"current":flag}}}),
            "{method} {path}"
        );
        ok(&api, "DELETE", "/blue/_alias/current", "").await;
        // A name is needed once and accepted once. A list of actions belongs
        // to POST /_aliases alone.
        let actions = json!({"actions":[{"add":{"index":"blue","alias":"current"}}]});
        let mut refused = vec![json!({}), actions, json!({"index":"*","alias":"current"})];
        if path != "/_alias" {
            refused.push(both.clone());
        }
        for body in refused {
            let reply = call(&api, method, path, &body).await;
            assert_eq!(reply.0, 400, "{method} {path} {body}");
        }
        assert_eq!(call(&api, "HEAD", "/_alias/current", "").await.0, 404);
    }
    let absent = json!({"index":"absent"});
    assert_eq!(call(&api, "PUT", "/_alias/current", absent).await.0, 404);
}

#[tokio::test]
async fn named_alias_access_and_wire_limits() {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    for path in ["/blue/_alias/current", "/blue/_aliases/current"] {
        for req in [
            Request::put(path).header("origin", "http://localhost"),
            Request::post(path).header("origin", "null"),
            Request::delete(path).header("origin", "http://localhost"),
        ] {
            let response = api
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), 400);
        }
        let req = Request::put(path)
            .extension(rustsearch_server::ScopedGrant)
            .body(Body::empty())
            .unwrap();
        assert_eq!(api.clone().oneshot(req).await.unwrap().status(), 403);
        for (size, level, expected) in [
            (1025, Compression::fast(), 413),
            (1024, Compression::none(), 413),
            (1024, Compression::fast(), 200),
        ] {
            let mut gzip = GzEncoder::new(Vec::new(), level);
            write!(gzip, "{{}}{}", " ".repeat(size - 2)).unwrap();
            let req = Request::put(path)
                .header("content-encoding", "gzip")
                .body(Body::from(gzip.finish().unwrap()))
                .unwrap();
            assert_eq!(api.clone().oneshot(req).await.unwrap().status(), expected);
        }
        assert_eq!(
            call(&api, "POST", path, format!("{{}}{}", " ".repeat(1023)))
                .await
                .0,
            413
        );
        ok(&api, "DELETE", path, "").await;
    }
}

#[tokio::test]
async fn cat_aliases_reports_only_exact_bindings_and_explicit_write_settings() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let all = "/_cat/aliases?format=json";
    assert_eq!(ok(&api, "GET", all, "").await, json!([]));
    setup(&api).await;
    for (name, flag) in [("readonly", false), ("writer", true)] {
        ok(
            &api,
            "PUT",
            &format!("/blue/_alias/{name}"),
            json!({"is_write_index":flag}),
        )
        .await;
    }
    assert_eq!(
        ok(&api, "GET", "/_cat/aliases?format=json&h=a,i,w", "").await,
        json!([{"a":"live","i":"blue","w":"-"},{"a":"readonly","i":"blue","w":"false"},{"a":"writer","i":"blue","w":"true"}])
    );
    let live = "/_cat/aliases/live?format=json";
    assert_eq!(
        ok(&api, "GET", live, "").await,
        json!([{"alias":"live","index":"blue","filter":"-","routing.index":"-","routing.search":"-","is_write_index":"-"}])
    );
    ok(&api,"POST","/_aliases",json!({"actions":[{"remove":{"index":"blue","alias":"live"}},{"add":{"index":"green","alias":"live"}}]})).await;
    assert_eq!(ok(&api, "GET", live, "").await[0]["index"], "green");
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(
            &api,
            "GET",
            "/_cat/aliases/writer?format=json&h=isWriteIndex",
            ""
        )
        .await,
        json!([{"isWriteIndex":"true"}])
    );
    ok(&api, "DELETE", "/green/_alias/live", "").await;
    assert_eq!(ok(&api, "GET", live, "").await, json!([]));
    assert_eq!(
        ok(&api, "GET", "/_cat/aliases/blue?format=json", "").await,
        json!([])
    );
    assert_eq!(call(&api, "GET", all, "{}").await.0, 400);
    for suffix in [
        "",
        "?format=csv",
        "/live,writer?format=json",
        "/*?format=json",
        "?format=json&ts=false",
        "?format=json&h=index,index",
        "?format=json&h=bad",
        "?format=json&h=",
        "?format=json&h=a&h=i",
        "?format=json&format=json",
        "?format=json&s=index",
    ] {
        let path = format!("/_cat/aliases{suffix}");
        assert_eq!(call(&api, "GET", &path, "").await.0, 400, "{path}");
    }
}
