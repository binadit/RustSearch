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

const NAMED: &str = "/_index_template/orders";

fn template(pattern: &str, priority: u64, kind: &str) -> Value {
    json!({"index_patterns":[pattern],"priority":priority,"template":{"mappings":{"properties":{"code":{"type":kind}}}}})
}

#[tokio::test]
async fn persist_list_match_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", "/_index_template", "").await,
        json!({"index_templates":[]})
    );
    for method in ["GET", "HEAD", "DELETE"] {
        assert_eq!(call(&api, method, NAMED, "").await.0, 404);
    }
    let body = template("orders-*", 5, "keyword");
    assert_eq!(
        ok(&api, "PUT", NAMED, &body).await,
        json!({"acknowledged":true})
    );
    ok(&api, "HEAD", NAMED, "").await;
    drop(api);
    let api = app(dir.path()).unwrap();
    let expected = json!({"index_templates":[{"name":"orders","index_template":body}]});
    assert_eq!(ok(&api, "GET", NAMED, "").await, expected);
    assert_eq!(ok(&api, "GET", "/_index_template", "").await, expected);
    assert_eq!(
        call(&api, "PUT", "/orders-1/_doc/1", json!({"code":"001"}))
            .await
            .0,
        201
    );
    assert_eq!(
        ok(&api, "GET", "/orders-1/_mapping", "").await["orders-1"]["mappings"]["properties"]["code"]
            ["type"],
        "keyword"
    );
    assert_eq!(
        ok(&api, "DELETE", NAMED, "").await,
        json!({"acknowledged":true})
    );
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "GET", NAMED, "").await.0, 404);
    assert_eq!(
        ok(&api, "GET", "/orders-1/_mapping", "").await["orders-1"]["mappings"]["properties"]["code"]
            ["type"],
        "keyword"
    );
}

#[tokio::test]
async fn overlapping_patterns_require_distinct_priorities_and_choose_the_highest() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let fallback = template("*", 1, "long");
    ok(&api, "PUT", "/_index_template/all", fallback).await;
    let mut orders = template("orders-*", 5, "keyword");
    orders["index_patterns"] = json!(["orders-*", "special"]);
    ok(&api, "PUT", NAMED, &orders).await;
    ok(
        &api,
        "PUT",
        "/_index_template/disjoint",
        template("special-*", 5, "boolean"),
    )
    .await;
    for pattern in [
        "orders-*",
        "orders-future",
        "orders-future-*",
        "ord*",
        "*",
        "special",
        "spec*",
    ] {
        assert_eq!(
            call(
                &api,
                "PUT",
                "/_index_template/conflict",
                template(pattern, 5, "boolean")
            )
            .await
            .0,
            400,
            "{pattern}"
        );
    }
    assert_eq!(
        call(&api, "PUT", NAMED, template("other", 1, "boolean"))
            .await
            .0,
        400
    );
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", NAMED, "").await["index_templates"][0]["index_template"],
        orders
    );
    for (name, code, kind) in [
        ("orders-1", json!("007"), "keyword"),
        ("special", json!("1"), "keyword"),
        ("special-2", json!(false), "boolean"),
        ("fallback", json!(42), "long"),
    ] {
        assert_eq!(
            call(
                &api,
                "PUT",
                &format!("/{name}/_doc/1"),
                json!({"code":code})
            )
            .await
            .0,
            201
        );
        assert_eq!(
            ok(&api, "GET", &format!("/{name}/_mapping"), "").await[name]["mappings"]["properties"]
                ["code"]["type"],
            kind
        );
    }
}

#[tokio::test]
async fn reject_unsupported_parameters_invalid_mappings_and_malformed_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mut valid = template("x", 0, "keyword");
    valid.as_object_mut().unwrap().remove("priority");
    ok(&api, "PUT", NAMED, &valid).await;
    for patterns in [
        json!([]),
        json!(["x", "x"]),
        json!([""]),
        json!("x"),
        json!(["X"]),
        json!(["a*b"]),
        json!(["a**"]),
        json!(["../x"]),
        json!([null]),
        json!((0..17).map(|i| i.to_string()).collect::<Vec<_>>()),
    ] {
        let mut bad = valid.clone();
        bad["index_patterns"] = patterns;
        assert_eq!(call(&api, "PUT", NAMED, bad).await.0, 400);
    }
    for (key, value) in [
        ("priority", json!(-1)),
        ("priority", json!(1.5)),
        ("priority", json!(u64::MAX)),
        ("priority", json!(null)),
        ("composed_of", json!([])),
        ("template", json!({"settings":{}})),
        (
            "template",
            json!({"mappings":{"properties":{"_bad":{"type":"keyword"}}}}),
        ),
        ("template", json!({"mappings":{"properties":{}}})),
    ] {
        let mut bad = valid.clone();
        bad[key] = value;
        assert_eq!(call(&api, "PUT", NAMED, bad).await.0, 400);
    }
    for (method, path, body) in [
        ("GET", NAMED, "{}"),
        ("DELETE", NAMED, "{}"),
        ("GET", "/_index_template?pretty", ""),
        ("GET", "/_index_template/invalid*", ""),
        ("PUT", NAMED, "{}"),
        ("PUT", NAMED, ""),
    ] {
        assert_eq!(call(&api, method, path, body).await.0, 400);
    }
    assert_eq!(
        ok(&api, "GET", NAMED, "").await["index_templates"][0]["index_template"]["priority"],
        0
    );
}

#[tokio::test]
async fn refuse_invalid_metadata_and_keep_memory_unchanged_on_failed_rename() {
    let dir = tempfile::tempdir().unwrap();
    let metadata = dir.path().join(".templates.json");
    let api = app(dir.path()).unwrap();
    let original = template("x", 5, "keyword");
    ok(&api, "PUT", NAMED, &original).await;
    std::fs::rename(&metadata, dir.path().join("saved")).unwrap();
    std::fs::create_dir(&metadata).unwrap();
    assert_eq!(
        call(&api, "PUT", NAMED, template("y", 5, "long")).await.0,
        500
    );
    assert_eq!(
        ok(&api, "GET", NAMED, "").await["index_templates"][0]["index_template"],
        original
    );
    drop(api);
    assert!(app(dir.path()).is_err());
    std::fs::remove_dir(&metadata).unwrap();
    for bad in [
        json!(null),
        json!({"bad":{}}),
        json!({"../x":original}),
        json!({"a":original,"b":original}),
    ] {
        let bytes = bad.to_string();
        std::fs::write(&metadata, &bytes).unwrap();
        assert!(app(dir.path()).is_err());
        assert_eq!(std::fs::read_to_string(&metadata).unwrap(), bytes);
    }
}

#[tokio::test]
async fn follower_rejects_all_mutations() {
    use rustsearch_server::replicated_app;
    let data = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let primary = tempfile::tempdir().unwrap();
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    assert_eq!(
        call(&api, "PUT", NAMED, template("*", 0, "long")).await.0,
        403
    );
    assert_eq!(
        call(&api, "POST", NAMED, template("*", 0, "long")).await.0,
        403
    );
    assert_eq!(call(&api, "DELETE", NAMED, "").await.0, 403);
    assert!(!data.path().join(".templates.json").exists());
    for method in ["PUT", "POST", "DELETE"] {
        assert_eq!(
            call(&api, method, "/_component_template/base", "").await.0,
            403
        );
    }
    assert!(!data.path().join(".component-templates.json").exists());
}

#[cfg(unix)]
// Each test file uses part of the CLI access layer.
#[allow(dead_code)]
#[path = "../src/auth.rs"]
mod auth;

#[cfg(unix)]
#[tokio::test]
async fn post_updates_by_name_and_requires_admin() {
    use auth::Access;
    let dir = tempfile::tempdir().unwrap();
    let auth = dir.path().join("test-access");
    let admin = "a".repeat(64);
    let limited = "b".repeat(64);
    std::fs::write(
        &auth,
        format!("{admin} admin\n{limited} read:orders write:orders\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&auth, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", NAMED, template("x", 0, "long")).await;
    let trail = dir.path().join("audit.log");
    let protected = Access::load(Some(&auth))
        .unwrap()
        .audited(auth::trail::Trail::open(&trail, None).unwrap())
        .protect(api.clone(), "127.0.0.1:19264".parse().unwrap(), false);
    for (token, method, path, expected) in [
        (&limited, "GET", "/_index_template", 403),
        (&limited, "GET", NAMED, 403),
        (&limited, "HEAD", NAMED, 403),
        (&limited, "PUT", NAMED, 403),
        (&limited, "POST", NAMED, 403),
        (&limited, "DELETE", NAMED, 403),
        (&limited, "GET", "/_component_template", 403),
        (&limited, "GET", "/_component_template/base", 403),
        (&limited, "HEAD", "/_component_template/base", 403),
        (&limited, "PUT", "/_component_template/base", 403),
        (&limited, "POST", "/_component_template/base", 403),
        (&limited, "DELETE", "/_component_template/base", 403),
        (&admin, "POST", NAMED, 200),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:19264")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(template("y", 1, "keyword").to_string()))
            .unwrap();
        assert_eq!(
            protected
                .clone()
                .oneshot(request)
                .await
                .unwrap()
                .status()
                .as_u16(),
            expected
        );
    }
    assert_eq!(
        ok(&api, "GET", NAMED, "").await["index_templates"][0]["index_template"],
        template("y", 1, "keyword")
    );
    // The trail names each refused caller and brackets the one request that ran.
    let report = auth::trail::verify(&trail, &auth::trail::Demand::default()).unwrap();
    assert_eq!((report.records, report.last_seq, report.torn), (15, 15, 0));
    let text = std::fs::read_to_string(&trail).unwrap();
    assert!(!text.contains(&admin) && !text.contains(&limited) && !text.contains("keyword"));
    let records: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(&line[9..]).unwrap())
        .collect();
    assert_eq!(records[0]["event"], "start");
    for denied in &records[1..13] {
        assert_eq!(denied["event"], "denied");
        assert_eq!(denied["caller"], "line-2");
        assert_eq!(denied["role"], "scoped");
        assert_eq!(denied["status"], 403);
        assert_eq!(denied["index"], Value::Null);
    }
    assert_eq!(records[1]["action"], "_index_template");
    assert_eq!(records[7]["action"], "_component_template");
    assert_eq!(records[13]["event"], "request");
    assert_eq!(records[13]["caller"], "line-1");
    assert_eq!(records[13].get("status"), None);
    assert_eq!(records[14]["event"], "response");
    assert_eq!(records[14]["request"], 14);
    assert_eq!(records[14]["status"], 200);
    assert_eq!(records[14]["role"], "admin");
}

#[tokio::test]
async fn simulate_winning_mapping_without_creating_an_index() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let path = "/_index_template/_simulate_index/orders-1";
    assert_eq!(ok(&api, "POST", path, "").await, json!({}));
    for body in ["{}", "null", r#"{"index_patterns":["*"]}"#] {
        assert_eq!(call(&api, "POST", path, body).await.0, 400);
    }
    for suffix in ["*", "1?create=true", "%2F"] {
        let target = format!("/_index_template/_simulate_index/orders-{suffix}");
        assert_eq!(call(&api, "POST", &target, "").await.0, 400);
    }
    ok(
        &api,
        "PUT",
        "/_component_template/ids",
        json!({
            "template":{"mappings":{"properties":{"sku":{"type":"keyword"},"code":{"type":"long"}}}}
        }),
    )
    .await;
    let mut winner = template("orders-*", 5, "keyword");
    winner["composed_of"] = json!(["ids"]);
    ok(&api, "PUT", NAMED, winner).await;
    let properties = json!({"code":{"type":"keyword"},"sku":{"type":"keyword"}});
    let mut prediction = json!({"template":{"settings":{},"mappings":{"properties":properties},"aliases":{}},"overlapping":[]});
    assert_eq!(ok(&api, "POST", path, "").await, prediction);
    for (name, pattern, priority) in [
        ("low", "ord*", 1),
        ("special", "orders-2", 7),
        ("unrelated", "items-*", 4),
    ] {
        ok(
            &api,
            "PUT",
            &format!("/_index_template/{name}"),
            template(pattern, priority, "long"),
        )
        .await;
    }
    prediction["overlapping"] = json!([{"name":"low","index_patterns":["ord*"]},{"name":"special","index_patterns":["orders-2"]}]);
    let original = ok(&api, "GET", "/_index_template", "").await;
    assert_eq!(ok(&api, "POST", path, "").await, prediction);
    assert_eq!(ok(&api, "GET", "/_index_template", "").await, original);
    assert_eq!(call(&api, "GET", "/orders-1/_mapping", "").await.0, 404);
    ok(&api, "PUT", "/orders-1", "").await;
    let real = ok(&api, "GET", "/orders-1/_mapping", "").await;
    assert_eq!(
        real["orders-1"]["mappings"],
        prediction["template"]["mappings"]
    );
    ok(
        &api,
        "PUT",
        "/_component_template/ids",
        json!({"template":{"mappings":{"properties":{"added":{"type":"boolean"}}}}}),
    )
    .await;
    let changed = ok(&api, "POST", path, "").await;
    assert_eq!(
        changed["template"]["mappings"]["properties"],
        json!({"code":{"type":"keyword"},"added":{"type":"boolean"}})
    );
    assert_eq!(ok(&api, "GET", "/orders-1/_mapping", "").await, real);
}

#[tokio::test]
async fn simulate_a_definition_without_storing_it() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let (free, named) = (
        "/_index_template/_simulate",
        "/_index_template/_simulate/draft",
    );
    let fields = |reply: &Value| reply["template"]["mappings"]["properties"].clone();
    // Neither a name nor a definition, and a name that is not stored.
    assert_eq!(call(&api, "POST", free, "").await.0, 400);
    assert_eq!(call(&api, "POST", named, "").await.0, 400);
    ok(
        &api,
        "PUT",
        "/_component_template/ids",
        json!({"template":{"mappings":{"properties":{"sku":{"type":"keyword"}}}}}),
    )
    .await;
    ok(
        &api,
        "PUT",
        "/_index_template/low",
        template("ord*", 1, "long"),
    )
    .await;
    let before = ok(&api, "GET", "/_index_template", "").await;
    let mut draft = template("orders-*", 5, "keyword");
    draft["composed_of"] = json!(["ids"]);
    let low = json!([{"name":"low","index_patterns":["ord*"]}]);
    for path in [free, named] {
        let reply = ok(&api, "POST", path, draft.clone()).await;
        assert_eq!(
            fields(&reply),
            json!({"code":{"type":"keyword"},"sku":{"type":"keyword"}})
        );
        assert_eq!(reply["overlapping"], low);
        // What storing it would refuse: equal priority and a missing part.
        let equal = template("orders-*", 1, "keyword");
        assert_eq!(call(&api, "POST", path, equal).await.0, 400);
        let mut missing = draft.clone();
        missing["composed_of"] = json!(["absent"]);
        assert_eq!(call(&api, "POST", path, missing).await.0, 400);
        for body in ["{}", "null", "[]", "{"] {
            assert_eq!(call(&api, "POST", path, body).await.0, 400);
        }
        let target = format!("{path}?create=true");
        assert_eq!(call(&api, "POST", &target, draft.clone()).await.0, 400);
    }
    assert_eq!(ok(&api, "GET", "/_index_template", "").await, before);
    // A stored name: its own definition, or the one that would replace it.
    let stored = "/_index_template/_simulate/low";
    let reply = ok(&api, "POST", stored, "").await;
    assert_eq!(fields(&reply), json!({"code":{"type":"long"}}));
    assert_eq!(reply["overlapping"], json!([]));
    let replaced = ok(&api, "POST", stored, template("ord*", 1, "text")).await;
    assert_eq!(fields(&replaced), json!({"code":{"type":"text"}}));
    assert_eq!(replaced["overlapping"], json!([]));
    assert_eq!(ok(&api, "GET", "/_index_template", "").await, before);
    for name in ["*", "Upper", "a%2Fb"] {
        let target = format!("/_index_template/_simulate/{name}");
        assert_eq!(call(&api, "POST", &target, "").await.0, 400);
    }
}

#[tokio::test]
async fn templates_are_listed_as_rows() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let rows = "/_cat/templates?format=json";
    assert_eq!(ok(&api, "GET", rows, "").await, json!([]));
    let component = json!({"template":{"mappings":{"properties":{"code":{"type":"keyword"}}}}});
    for name in ["one", "two"] {
        let path = format!("/_component_template/{name}");
        ok(&api, "PUT", &path, &component).await;
    }
    ok(&api, "PUT", NAMED, template("orders-*", 5, "keyword")).await;
    let composed = json!({"index_patterns":["a*","b"],"composed_of":["one","two"]});
    ok(&api, "PUT", "/_index_template/both", composed).await;
    let both = json!({"name":"both","index_patterns":"[a*, b]","order":"0","version":null,"composed_of":"[one, two]"});
    let orders = json!({"name":"orders","index_patterns":"[orders-*]","order":"5","version":null,"composed_of":"[]"});
    assert_eq!(ok(&api, "GET", rows, "").await, json!([both, orders]));
    assert_eq!(
        ok(&api, "GET", "/_cat/templates/orders?format=json&h=n,p", "").await,
        json!([{"n":"orders","p":"5"}])
    );
    assert_eq!(
        ok(&api, "GET", "/_cat/templates/absent?format=json", "").await,
        json!([])
    );
    for path in [
        "/_cat/templates",
        "/_cat/templates/o*?format=json",
        "/_cat/templates?format=json&h=size",
    ] {
        assert_eq!(call(&api, "GET", path, "").await.0, 400, "{path}");
    }
}

#[tokio::test]
async fn older_templates_stack_below_every_index_template() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let older = |order: i64, pattern: &str, fields: Value| json!({"order":order,"index_patterns":[pattern],"mappings":{"properties":fields}});
    let kind = |name: &str| json!({"type":name});
    for method in ["GET", "HEAD", "DELETE"] {
        assert_eq!(call(&api, method, "/_template/base", "").await.0, 404);
    }
    assert_eq!(call(&api, "GET", "/_template/base", "").await.1, json!({}));
    assert_eq!(ok(&api, "GET", "/_template", "").await, json!({}));
    let base = json!({"index_patterns":["logs-*"],"version":7,"settings":{"number_of_shards":1},"aliases":{},
        "mappings":{"properties":{"code":kind("long"),"host":kind("keyword")}}});
    assert_eq!(
        ok(&api, "PUT", "/_template/base", &base).await,
        json!({"acknowledged":true})
    );
    // The higher order wins, whatever the names and the order of arrival.
    let top = older(
        3,
        "logs-app-*",
        json!({"code":kind("keyword"),"level":kind("keyword")}),
    );
    ok(&api, "POST", "/_template/a-top", &top).await;
    let under = older(-1, "*", json!({"level":kind("long"),"any":kind("boolean")}));
    ok(&api, "PUT", "/_template/z-under", &under).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", "/_template/base", "").await,
        json!({"base":{"order":0,"version":7,"index_patterns":["logs-*"],"settings":{},"aliases":{},"mappings":base["mappings"]}})
    );
    let all = ok(&api, "GET", "/_template", "").await;
    assert_eq!(all.as_object().unwrap().len(), 3);
    ok(&api, "HEAD", "/_template/a-top", "").await;
    assert_eq!(
        ok(&api, "GET", "/_cat/templates/base?format=json", "").await,
        json!([{"name":"base","index_patterns":"[logs-*]","order":"0","version":"7","composed_of":""}])
    );

    let mapping = async |name: &str| {
        let found = ok(&api, "GET", &format!("/{name}/_mapping"), "").await;
        found[name]["mappings"]["properties"].clone()
    };
    let doc = json!({"code":"007","host":"a","level":"x","any":true});
    assert_eq!(call(&api, "PUT", "/logs-app-1/_doc/1", &doc).await.0, 201);
    assert_eq!(
        mapping("logs-app-1").await,
        json!({"code":kind("keyword"),"host":kind("keyword"),"level":kind("keyword"),"any":kind("boolean")})
    );
    ok(&api, "PUT", "/logs-web", "").await;
    assert_eq!(
        mapping("logs-web").await,
        json!({"code":kind("long"),"host":kind("keyword"),"level":kind("long"),"any":kind("boolean")})
    );
    // One matching index template, even an earlier one, replaces them all.
    ok(&api, "PUT", NAMED, template("logs-new-*", 0, "keyword")).await;
    ok(&api, "PUT", "/logs-new-1", "").await;
    assert_eq!(mapping("logs-new-1").await, json!({"code":kind("keyword")}));

    // Equal orders apply by name.
    for (name, field) in [("eq-b", "keyword"), ("eq-a", "long")] {
        let path = format!("/_template/{name}");
        ok(
            &api,
            "PUT",
            &path,
            older(5, "tie", json!({"t":kind(field)})),
        )
        .await;
    }
    ok(&api, "PUT", "/tie", "").await;
    assert_eq!(mapping("tie").await["t"], kind("keyword"));

    // Each is valid alone. Together they have no meaning.
    ok(
        &api,
        "PUT",
        "/_template/flat",
        older(1, "clash", json!({"o":kind("keyword")})),
    )
    .await;
    let nested = json!({"o":{"properties":{"x":kind("long")}}});
    ok(&api, "PUT", "/_template/deep", older(2, "clash", nested)).await;
    assert_eq!(call(&api, "PUT", "/clash", "").await.0, 400);
    assert_eq!(call(&api, "HEAD", "/clash", "").await.0, 404);

    let good = older(1, "x-*", json!({"n":kind("long")}));
    for (field, value) in [
        ("order", json!(1.5)),
        ("order", json!(1_i64 << 31)),
        ("version", json!("7")),
        ("settings", json!({"number_of_replicas":2})),
        ("aliases", json!({"live":{}})),
        ("mappings", json!({})),
        ("index_patterns", json!([])),
        ("index_patterns", json!(["a*b"])),
        ("priority", json!(1)),
        ("template", json!({})),
    ] {
        let mut bad = good.clone();
        bad[field] = value;
        let reply = call(&api, "PUT", "/_template/bad", &bad).await;
        assert_eq!(reply.0, 400, "{field}: {}", reply.1);
    }
    assert_eq!(call(&api, "HEAD", "/_template/bad", "").await.0, 404);
    assert_eq!(
        call(&api, "PUT", "/_template/x?create=true", &good).await.0,
        400
    );
    ok(&api, "DELETE", "/_template/a-top", "").await;
    let gone = call(&api, "DELETE", "/_template/a-top", "").await;
    assert_eq!(gone.1["error"]["type"], "index_template_missing_exception");
    ok(&api, "PUT", "/logs-app-2", "").await;
    assert_eq!(mapping("logs-app-2").await["code"], kind("long"));
    assert_eq!(mapping("logs-app-1").await["code"], kind("keyword"));
    drop(api);
    std::fs::write(dir.path().join(".legacy-templates.json"), b"{}x").unwrap();
    assert!(app(dir.path()).is_err());
}
