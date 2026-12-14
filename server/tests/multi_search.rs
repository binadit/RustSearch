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
    for (name, values) in [
        ("jan", [json!(7), json!([8, -4]), json!(7)]),
        ("feb", [json!(7), json!(5), json!(null)]),
    ] {
        ok(
            api,
            "PUT",
            &format!("/{name}"),
            json!({"mappings":{"properties":{"price":{"type":"long"}}}}),
        )
        .await;
        for (id, price) in ["a", "b", "z"].into_iter().zip(values) {
            assert_eq!(
                call(
                    api,
                    "PUT",
                    &format!("/{name}/_doc/{id}"),
                    json!({"price":price})
                )
                .await
                .0,
                201
            );
        }
    }
}

#[tokio::test]
async fn global_page_has_exact_total_and_deterministic_ties() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let body = json!({"query":{"match_all":{}},"sort":[{"price":"asc"},{"_id":"asc"},{"_index":"asc"}],"from":1,"size":3});
    for (method, path) in [("GET", "/jan,feb/_search"), ("POST", "/feb%2Cjan/_search")] {
        let result = ok(&api, method, path, &body).await;
        assert_eq!(result["hits"]["total"], json!({"value":6,"relation":"eq"}));
        assert_eq!(
            result["_shards"],
            json!({"total":2,"successful":2,"failed":0})
        );
        let hits = result["hits"]["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 3);
        for (hit, (value, id, index)) in
            hits.iter()
                .zip([(5, "b", "feb"), (7, "a", "feb"), (7, "a", "jan")])
        {
            assert_eq!(
                hit,
                &json!({"_index":index,"_id":id,"_source":{"price":value},"_score":null,"sort":[value,id,index]})
            );
        }
    }
}
#[tokio::test]
async fn implicit_ties_descending_missing_and_zero_size() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let result = ok(
        &api,
        "POST",
        "/jan,feb/_search",
        json!({"sort":{"price":"desc"}}),
    )
    .await;
    let hits = result["hits"]["hits"].as_array().unwrap();
    let expected = [
        (8, "b", "jan"),
        (7, "a", "feb"),
        (7, "a", "jan"),
        (7, "z", "jan"),
        (5, "b", "feb"),
        (i64::MIN, "z", "feb"),
    ];
    assert_eq!(hits.len(), 6);
    for (hit, (value, id, index)) in hits.iter().zip(expected) {
        assert_eq!(hit["sort"], json!([value]));
        assert_eq!(hit["_id"], id);
        assert_eq!(hit["_index"], index);
    }
    let result = ok(
        &api,
        "POST",
        "/jan,feb/_search",
        json!({"sort":[{"price":"asc"},{"_id":"asc"}],"size":0}),
    )
    .await;
    assert_eq!(result["hits"]["total"]["value"], 6);
    assert_eq!(result["hits"]["hits"], json!([]));
}

#[tokio::test]
async fn validation_rejects_unsupported_shapes_and_forbids_scoped_readers() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let sorted = json!({"sort":[{"price":"asc"},{"_id":"asc"}]});
    let path = "/jan,feb/_search";
    for body in [
        json!({}),
        json!({"sort":[]}),
        json!({"sort":[{"price":"asc"},{"_id":"desc"}]}),
        json!({"sort":[{"price":"asc"},{"_id":"asc"},{"_index":"desc"}]}),
        json!({"sort":{"price":"asc"},"query":{"match_all":{"boost":2}}}),
        json!({"sort":{"price":"asc"},"query":{"term":{"price":7}}}),
        json!({"sort":{"price":"asc"},"from":1,"size":1000}),
        json!({"sort":{"price":"asc"},"aggs":{}}),
        json!({"sort":[{"price":"asc"},{"_id":"asc"}],"search_after":[7,"a"]}),
    ] {
        let (status, response) = call(&api, "POST", path, &body).await;
        assert_eq!(status, 400, "{body} {response}");
        assert!(response.get("hits").is_none());
    }
    ok(&api, "PUT", "/jan/_alias/current", "").await;
    ok(
        &api,
        "PUT",
        "/strings",
        json!({"mappings":{"properties":{"price":{"type":"keyword"}}}}),
    )
    .await;
    for (uri, expected) in [
        ("/jan,missing/_search", 404),
        ("/jan,current/_search", 404),
        ("/jan,strings/_search", 400),
        ("/jan,jan/_search", 400),
        ("/jan,*/_search", 400),
        ("/jan,feb/_search?typed_keys=true", 400),
    ] {
        assert_eq!(call(&api, "POST", uri, &sorted).await.0, expected, "{uri}");
    }
    for uri in [path, "/jan%2Cfeb/_search"] {
        let request = Request::post(uri)
            .extension(rustsearch_server::ScopedGrant)
            .body(Body::from(sorted.to_string()))
            .unwrap();
        assert_eq!(api.clone().oneshot(request).await.unwrap().status(), 403);
    }
}

#[tokio::test]
async fn filtered_pages_validate_each_mapping_and_count_before_paging() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (name, kind) in [
        ("jan", "keyword"),
        ("feb", "keyword"),
        ("wrong", "text"),
        ("absent", "keyword"),
    ] {
        let mut properties = json!({"price":{"type":"long"}});
        // The same mapped name must resolve to a different Tantivy field ID.
        if name == "feb" {
            properties["earlier"] = json!({"type":"keyword"});
        }
        if name != "absent" {
            properties["label"] = json!({"type":kind});
        }
        ok(
            &api,
            "PUT",
            &format!("/{name}"),
            json!({"mappings":{"properties":properties}}),
        )
        .await;
    }
    for (target, price, label) in [
        ("jan/_doc/a", 7, json!(["red", "red", "blue"])),
        ("jan/_doc/b", 0, json!("RED")),
        ("feb/_doc/a", 7, json!("red")),
        ("feb/_doc/b", 5, json!("red")),
        ("feb/_doc/c", 1, json!("red ")),
    ] {
        assert_eq!(
            call(
                &api,
                "PUT",
                &format!("/{target}"),
                json!({"price":price,"label":label})
            )
            .await
            .0,
            201
        );
    }
    let path = "/jan,feb/_search";
    let mut body = json!({"query":{"term":{"label":"red"}},"sort":[{"price":"asc"},{"_id":"asc"},{"_index":"asc"}],"from":1,"size":2});
    let result = ok(&api, "POST", path, &body).await;
    assert_eq!(result["hits"]["total"], json!({"value":3,"relation":"eq"}));
    assert_eq!(result["hits"]["hits"][0]["sort"], json!([7, "a", "feb"]));
    assert_eq!(result["hits"]["hits"][1]["sort"], json!([7, "a", "jan"]));
    body["size"] = json!(0);
    let count = ok(&api, "GET", path, &body).await;
    assert_eq!(count["hits"]["total"]["value"], 3);
    assert_eq!(count["hits"]["hits"], json!([]));
    for targets in ["/jan,wrong/_search", "/jan,absent/_search"] {
        let (status, result) = call(&api, "POST", targets, &body).await;
        assert_eq!(status, 400);
        assert!(result.get("hits").is_none());
    }
    for invalid in [
        json!({"label":false}),
        json!({"price":"7"}),
        json!({"_id":"a"}),
        json!({"label":"  "}),
        json!({"label":{"value":"red"}}),
        json!({"label":["red"]}),
        json!({"label":"red","price":7}),
        json!({"label":"é".repeat(4097)}),
    ] {
        body["query"]["term"] = invalid;
        let (code, result) = call(&api, "POST", path, &body).await;
        assert_eq!(code, 400);
        assert!(result.get("hits").is_none());
    }
}
