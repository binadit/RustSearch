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

async fn fixture(api: &Router) {
    let mapping = json!({"mappings":{"properties":{"team":{"type":"keyword"},"subject":{"type":"text"},"n":{"type":"long"}}}});
    ok(api, "PUT", "/tickets", mapping).await;
    for (id, team, subject) in [
        (1, "west", "printer offline"),
        (2, "west", "printer ready"),
        (3, "east", "printer offline"),
    ] {
        let doc = json!({"team":team,"subject":subject,"n":id});
        let path = format!("/tickets/_doc/{id}");
        assert_eq!(call(api, "PUT", &path, doc).await.0, 201);
    }
}

fn ids(result: &Value) -> Vec<&str> {
    let hits = result["hits"]["hits"].as_array().unwrap();
    hits.iter()
        .map(|hit| hit["_id"].as_str().unwrap())
        .collect()
}

const SOURCE: &str = r#"{"size":{{size}}{{^size}}10{{/size}},"sort":[{"n":"asc"}],"query":{"bool":{
    "must":{"match":{"subject":"{{words}}"}}{{#teams}},"filter":{"terms":{"team":{{#toJson}}teams{{/toJson}}}}{{/teams}}}}}"#;

#[tokio::test]
async fn a_template_answers_like_the_search_it_stands_for() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let stored = json!({"script":{"lang":"mustache","source":SOURCE}});
    for method in ["PUT", "POST"] {
        assert_eq!(
            ok(&api, method, "/_scripts/find", &stored).await,
            json!({"acknowledged":true})
        );
    }
    // Definitions survive a restart.
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", "/_scripts/find", "").await,
        json!({"_id":"find","found":true,"script":stored["script"]})
    );
    // `teams` is both the condition and a list, so one team repeats nothing.
    for (params, expected) in [
        (json!({"words":"printer"}), vec!["1", "2", "3"]),
        (json!({"words":"printer","size":1}), vec!["1"]),
        (json!({"words":"offline","teams":["east"]}), vec!["3"]),
        (json!({"words":"ready\"}}]"}), vec!["2"]),
    ] {
        let plain = ok(
            &api,
            "POST",
            "/_render/template/find",
            json!({ "params": params }),
        )
        .await["template_output"]
            .clone();
        let direct = ok(&api, "POST", "/tickets/_search", &plain).await;
        assert_eq!(ids(&direct), expected, "{params}");
        for request in [
            json!({"id":"find","params":params}),
            json!({"source":SOURCE,"params":params}),
        ] {
            for method in ["GET", "POST"] {
                let found = ok(&api, method, "/tickets/_search/template", &request).await;
                assert_eq!(found["hits"], direct["hits"]);
            }
            assert_eq!(
                ok(&api, "GET", "/_render/template", &request).await["template_output"],
                plain
            );
        }
        let line = json!({"id":"find","params":params});
        for (path, header) in [
            ("/tickets/_msearch/template", "{}"),
            ("/_msearch/template", r#"{"index":"tickets"}"#),
        ] {
            let batch = format!("{header}\n{line}\n{header}\n{line}\n");
            let rows = ok(&api, "POST", path, batch).await;
            for row in rows["responses"].as_array().unwrap() {
                assert_eq!(
                    (&row["status"], &row["hits"]),
                    (&json!(200), &direct["hits"])
                );
            }
        }
    }
    // An object holds its tags in strings, and options stay those of a search.
    let object = json!({"source":{"query":{"term":{"team":"{{team}}"}}},"params":{"team":"west"}});
    let path = "/tickets/_search/template?size=1&from=1";
    assert_eq!(ids(&ok(&api, "POST", path, object).await), ["2"]);
    assert_eq!(
        ok(&api, "DELETE", "/_scripts/find", "").await,
        json!({"acknowledged":true})
    );
    for (method, path) in [("GET", "/_scripts/find"), ("DELETE", "/_scripts/find")] {
        assert_eq!(call(&api, method, path, "").await.0, 404);
    }
    assert_eq!(
        call(&api, "GET", "/_scripts/find", "").await.1,
        json!({"_id":"find","found":false})
    );
    assert_eq!(
        call(
            &api,
            "POST",
            "/tickets/_search/template",
            json!({"id":"find"})
        )
        .await
        .0,
        404
    );
}

#[tokio::test]
async fn unclear_templates_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let good = json!({"source":"{}"});
    ok(&api, "POST", "/tickets/_search/template", &good).await;
    for script in [
        json!({"lang":"painless","source":"1"}),
        json!({"source":"{}"}),
        json!({"lang":"mustache"}),
        json!({"lang":"mustache","source":"{{#a}}"}),
        json!({"lang":"mustache","source":7}),
        json!({"lang":"mustache","source":"{}","options":{}}),
    ] {
        let body = json!({ "script": script });
        assert_eq!(
            call(&api, "PUT", "/_scripts/x", &body).await.0,
            400,
            "{body}"
        );
    }
    assert_eq!(call(&api, "PUT", "/_scripts/x", "{}").await.0, 400);
    assert_eq!(call(&api, "PUT", "/_scripts/X*", &good).await.0, 400);
    for body in [
        json!({}),
        json!({"params":{}}),
        json!({"source":"{}","id":"x"}),
        json!({"source":"{}","params":[]}),
        json!({"source":"{}","explain":true}),
        json!({"source":"[]"}),
        json!({"source":"{\"size\":{{n}}}"}),
        json!({"source":"{\"unknown\":1}"}),
        json!({"source":"{} {}"}),
    ] {
        let reply = call(&api, "POST", "/tickets/_search/template", &body).await;
        assert_eq!(reply.0, 400, "{body}");
    }
    for (path, body) in [
        ("/_render/template/x", json!({"id":"y"}).to_string()),
        ("/_render/template?pretty=true", good.to_string()),
        ("/tickets/_msearch/template", good.to_string()),
        ("/tickets/_msearch/template", "{}\n".into()),
        ("/tickets/_msearch/template", "{}\n".repeat(66)),
        ("/_msearch/template", format!("{{}}\n{good}\n")),
        ("/a,tickets/_search/template", good.to_string()),
    ] {
        assert_eq!(call(&api, "POST", path, body).await.0, 400, "{path}");
    }
    assert_eq!(
        call(&api, "POST", "/absent/_search/template", &good)
            .await
            .0,
        404
    );
    // A damaged file stops the start instead of losing definitions.
    drop(api);
    let file = dir.path().join(".search-templates.json");
    std::fs::write(file, r#"{"x":{"lang":"mustache","source":"{{"}}"#).unwrap();
    assert!(app(dir.path()).is_err());
}
