use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn request(api: &Router, method: &str, uri: &str, body: impl ToString, code: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let data = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        status,
        code,
        "{} {uri}: {}",
        method,
        String::from_utf8_lossy(&data)
    );
    serde_json::from_slice(&data).unwrap()
}

fn mappings() -> Value {
    json!({"mappings":{"properties":{
        "name":{"type":"text"}, "ean":{"type":"keyword"}, "color":{"type":"keyword"},
        "size":{"type":"long"}, "price":{"type":"long"}, "product":{"type":"keyword"}
    }}})
}

#[tokio::test]
async fn catalog_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert!(app(dir.path()).is_err());
    request(&api, "PUT", "/shoes", mappings(), 200).await;
    request(&api, "PUT", "/shoes", mappings(), 400).await;
    let bulk = r#"{"index":{"_id":"a"}}
{"name":"work shoe","ean":"0042","color":"black","size":42,"price":90,"product":"shoe"}
{"index":{"_id":"b"}}
{"name":"work shoe","ean":"0043","color":"white","size":43,"price":80,"product":"shoe"}
"#;
    let result = request(&api, "POST", "/shoes/_bulk?refresh=true", bulk, 200).await;
    assert_eq!(result["errors"], false);
    assert_eq!(result["items"][0]["index"]["status"], 201);
    let search = json!({"query":{"bool":{"must":{"match":{"name":"shoe"}},"filter":[
        {"term":{"color":"black"}},{"term":{"size":43}}
    ]}}});
    assert_eq!(
        request(&api, "POST", "/shoes/_search", &search, 200).await["hits"]["total"]["value"],
        0
    );
    let sorted = json!({"query":{"range":{"price":{"lte":90}}},"size":1,"sort":[{"price":"asc"}],
        "aggs":{"colors":{"terms":{"field":"color"}}}});
    let result = request(&api, "POST", "/shoes/_search", sorted, 200).await;
    assert_eq!(result["hits"]["hits"][0]["_id"], "b");
    assert_eq!(
        result["aggregations"]["colors"]["buckets"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        request(&api, "GET", "/shoes/_doc/a", "", 200).await["_source"]["ean"],
        "0042"
    );
    let ean = json!({"query":{"term":{"ean":"0043"}}});
    assert_eq!(
        request(&api, "POST", "/shoes/_count", &ean, 200).await["count"],
        1
    );
    request(&api, "DELETE", "/shoes/_doc/b", "", 200).await;
    assert_eq!(
        request(&api, "POST", "/shoes/_count", ean, 200).await["count"],
        0
    );
    request(&api, "DELETE", "/shoes", "", 200).await;
    request(&api, "GET", "/shoes", "", 404).await;
}

#[tokio::test]
async fn rejects_unsupported_options_and_reports_partial_bulk_errors() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    request(&api, "PUT", "/illegal%2Fname", mappings(), 400).await;
    request(
        &api,
        "PUT",
        "/shoes",
        json!({"mappings":{"properties":{"name":{"type":"text","analyzer":"invalid"}}}}),
        400,
    )
    .await;
    request(&api, "PUT", "/shoes", mappings(), 200).await;
    request(
        &api,
        "POST",
        "/shoes/_search",
        json!({"query":{"bool":{"should":[]}}}),
        400,
    )
    .await;
    request(&api, "POST", "/shoes/_search?unknown=true", "{}", 400).await;
    request(
        &api,
        "POST",
        "/shoes/_search",
        json!({"query":{"range":{"price":{"bogus":99}}}}),
        400,
    )
    .await;
    let bulk = r#"{"index":{"_id":"a"}}
{"name":"test"}
{"index":{"_id":"b"}}
{"price":"invalid"}
"#;
    let result = request(&api, "POST", "/shoes/_bulk", bulk, 200).await;
    assert_eq!(result["errors"], true);
    assert_eq!(result["items"][0]["index"]["status"], 201);
    assert_eq!(result["items"][1]["index"]["status"], 400);
    request(&api, "GET", "/shoes/_doc/b", "", 404).await;
    request(&api, "GET", "/shoes/_doc/a", "", 200).await;
    request(&api, "PUT", "/shoes/_doc/a", json!({"name":"updated"}), 200).await;
    request(
        &api,
        "POST",
        "/shoes/_update/a",
        json!({"doc":{"price":10}}),
        200,
    )
    .await;
    let hit = request(&api, "GET", "/shoes/_doc/a", "", 200).await;
    assert_eq!(hit["_source"], json!({"name":"updated","price":10}));
}

#[tokio::test]
async fn head_checks_existence_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    request(&api, "PUT", "/shoes", mappings(), 200).await;
    request(
        &api,
        "PUT",
        "/shoes/_doc/a",
        json!({"name":"original"}),
        201,
    )
    .await;
    for (uri, expected) in [("/shoes/_doc/a", 200), ("/shoes/_doc/missing", 404)] {
        let probe = Request::builder()
            .method("HEAD")
            .uri(uri)
            .body(Body::from(r#"{"name":"never write"}"#))
            .unwrap();
        assert_eq!(api.clone().oneshot(probe).await.unwrap().status(), expected);
    }
    assert_eq!(
        request(&api, "GET", "/shoes/_doc/a", "", 200).await["_source"]["name"],
        "original"
    );
}

#[tokio::test]
async fn distinguish_products_from_variants_before_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    request(&api, "PUT", "/shoes", mappings(), 200).await;
    let bulk = r#"{"index":{"_id":"a"}}
{"color":["black","black"],"size":42,"product":"shoe"}
{"index":{"_id":"b"}}
{"color":"black","size":43,"product":"shoe"}
{"index":{"_id":"c"}}
{"color":"white","size":42,"product":"shoe"}
{"index":{"_id":"d"}}
{"color":"white","size":43,"product":"boot"}
"#;
    request(&api, "POST", "/shoes/_bulk", bulk, 200).await;
    let terms = json!({"terms":{"field":"color"}});
    {
        let body = json!({"distinct_by":"product","size":1,"aggs":{"colors":terms}});
        let result = request(&api, "POST", "/shoes/_search", body, 200).await;
        assert_eq!(result["hits"]["total"]["value"], 4);
        assert_eq!(result["hits"]["hits"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["aggregations"]["colors"]["buckets"],
            json!([
                {"key":"white","doc_count":2},{"key":"black","doc_count":1}
            ])
        );
    }
    let nested =
        json!({"terms":{"field":"color"},"aggs":{"products":{"cardinality":{"field":"product"}}}});
    let body = json!({"size":0,"aggs":{"colors":nested,"regular":terms}});
    let result = request(&api, "POST", "/shoes/_search", &body, 200).await;
    assert_eq!(
        result["aggregations"]["colors"]["buckets"],
        json!([
            {"key":"black","doc_count":2,"products":{"value":1}},
            {"key":"white","doc_count":2,"products":{"value":2}}
        ])
    );
    assert_eq!(
        result["aggregations"]["regular"]["buckets"][0],
        json!({"key":"black","doc_count":2})
    );
    for invalid in [
        json!({"distinct_by":"product","distinct_field":"product","aggs":{"colors":terms}}),
        json!({"distinct_by":"name","aggs":{"colors":terms}}),
        json!({"distinct_by":"product","aggs":{"colors":nested}}),
        json!({"aggs":{"x":nested,"y":{"terms":{"field":"size"},"aggs":{"products":{"cardinality":{"field":"color"}}}}}}),
        json!({"aggs":{"x":{"terms":{"field":"color"},"aggs":{"doc_count":{"cardinality":{"field":"product"}}}}}}),
    ] {
        request(&api, "POST", "/shoes/_search", invalid, 400).await;
    }
}

#[tokio::test]
async fn cardinality_skips_missing_keys_and_deduplicates_keyword_lists() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    request(&api, "PUT", "/shoes", mappings(), 200).await;
    let bulk = r#"{"index":{"_id":"a"}}
{"color":"black","product":["shoe","boot","shoe"]}
{"index":{"_id":"b"}}
{"color":"black","product":"shoe"}
{"index":{"_id":"c"}}
{"color":"black"}
{"index":{"_id":"d"}}
{"color":"white","product":null}
"#;
    request(&api, "POST", "/shoes/_bulk", bulk, 200).await;
    let aggregation = json!({"terms":{"field":"color"},"aggregations":{"products":{"cardinality":{"field":"product"}}}});
    let mut body = json!({"size":0,"aggregations":{"colors":aggregation}});
    let result = request(&api, "POST", "/shoes/_search", &body, 200).await;
    assert_eq!(
        result["aggregations"]["colors"]["buckets"],
        json!([
            {"key":"black","doc_count":3,"products":{"value":2}},
            {"key":"white","doc_count":1,"products":{"value":0}}
        ])
    );
    let child = &mut body["aggregations"]["colors"]["aggregations"]["products"]["cardinality"];
    child["rustsearch_values"] = json!(true);
    let result = request(&api, "POST", "/shoes/_search", &body, 200).await;
    let buckets = &result["aggregations"]["colors"]["buckets"];
    let listed = buckets[0]["products"]["values"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(Value::is_string));
    assert_eq!(buckets[1]["products"], json!({"value":0,"values":[]}));
    let child = &mut body["aggregations"]["colors"]["aggregations"]["products"]["cardinality"];
    child["rustsearch_values"] = json!("yes");
    request(&api, "POST", "/shoes/_search", &body, 400).await;
    let child = &mut body["aggregations"]["colors"]["aggregations"]["products"]["cardinality"];
    *child = json!({"field":"absent"});
    request(&api, "POST", "/shoes/_search", &body, 400).await;
}

#[tokio::test]
async fn infer_first_document_with_virtual_keywords_and_nested_fields() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let doc = json!({"title":"Red shoe", "active":true, "sizes":[40,41], "offers":[
        {"color":"Bright Red","price":23.50},{"color":"White","price":20}
    ]});
    request(&api, "PUT", "/catalog/_doc/a", &doc, 201).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        request(&api, "GET", "/catalog/_doc/a", "", 200).await["_source"],
        doc
    );
    let result = request(&api, "GET", "/catalog/_mapping", "", 200).await;
    let fields = &result["catalog"]["mappings"]["properties"];
    for (field, kind) in [
        ("active", "boolean"),
        ("sizes", "long"),
        ("offers/properties/color", "text"),
        ("offers/properties/color/fields/keyword", "keyword"),
        ("offers/properties/price", "double"),
    ] {
        assert_eq!(fields.pointer(&format!("/{field}/type")).unwrap(), kind);
    }
    let body = json!({"query":{"bool":{"must":{"match":{"title":"shoe"}},"filter":[
        {"term":{"offers.color.keyword":"Bright Red"}},{"term":{"sizes":41}},{"term":{"active":true}}
    ]}}});
    assert_eq!(
        request(&api, "POST", "/catalog/_count", body, 200).await["count"],
        1
    );
    request(
        &api,
        "PUT",
        "/catalog/_doc/b",
        json!({"offers":{"unknown":true}}),
        201,
    )
    .await;
    request(
        &api,
        "PUT",
        "/catalog/_doc/b",
        json!({"title.keyword":"override"}),
        400,
    )
    .await;
    request(
        &api,
        "PUT",
        "/catalog/_doc/b",
        json!({"offers.price":42.0}),
        200,
    )
    .await;
}

#[tokio::test]
async fn infer_batch_union_promotes_numbers_and_keeps_existing_types_fixed() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let data = r#"{"index":{"_id":"a"}}
{"price":10,"tags":null}
{"index":{"_id":"b"}}
{"price":12.5,"tags":["one","two"],"extra":true}
"#;
    let response = request(&api, "POST", "/catalog/_bulk", data, 200).await;
    assert_eq!(response["errors"], false);
    let result = request(&api, "GET", "/catalog/_mapping", "", 200).await;
    let fields = &result["catalog"]["mappings"]["properties"];
    assert_eq!(fields["price"]["type"], "double");
    assert_eq!(fields["tags"]["fields"]["keyword"]["type"], "keyword");
    assert_eq!(fields["extra"]["type"], "boolean");
    let bad = r#"{"index":{"_id":"c"}}
{"price":"wrong","new":1}
"#;
    assert_eq!(
        request(&api, "POST", "/catalog/_bulk", bad, 200).await["errors"],
        true
    );
    assert_eq!(
        request(&api, "GET", "/catalog/_count", "", 200).await["count"],
        2
    );
}

#[tokio::test]
async fn invalid_first_write_never_publishes_an_index() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for doc in [
        json!({"value":[1,"two"]}),
        json!({"a":"x","a.keyword":"y"}),
        json!({"a":null}),
        json!([]),
    ] {
        request(&api, "PUT", "/catalog/_doc/a", doc, 400).await;
        request(&api, "GET", "/catalog", "", 404).await;
    }
    let mixed = r#"{"index":{"_id":"a"}}
{"brand":"one"}
{"index":{"_id":"b"}}
{"brand":false}
"#;
    request(&api, "POST", "/catalog/_bulk", mixed, 400).await;
    request(
        &api,
        "POST",
        "/catalog/_bulk",
        r#"{"delete":{"_id":"a"}}"#,
        404,
    )
    .await;
    request(&api, "GET", "/catalog", "", 404).await;
    assert!(!dir.path().join("index-catalog").exists());
}

#[tokio::test]
async fn simultaneous_first_writes_share_one_created_index() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    tokio::join!(
        request(&api, "PUT", "/catalog/_doc/1", json!({"price":1}), 201),
        request(&api, "PUT", "/catalog/_doc/2", json!({"price":2}), 201)
    );
    assert_eq!(
        request(&api, "GET", "/catalog/_count", "", 200).await["count"],
        2
    );
}

#[tokio::test]
async fn put_bulk_can_create_a_mapping_and_staging_rolls_back_on_invalid_id() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let action = |id: &str| {
        format!(
            "{}\n{}\n",
            json!({"index":{"_id":id}}),
            json!({"sku":"001"})
        )
    };
    request(&api, "PUT", "/catalog/_bulk", action(&"x".repeat(513)), 400).await;
    request(&api, "GET", "/catalog", "", 404).await;
    request(&api, "PUT", "/catalog/_bulk?refresh=true", action("1"), 200).await;
    assert_eq!(
        request(
            &api,
            "POST",
            "/catalog/_count",
            json!({"query":{"term":{"sku.keyword":"001"}}}),
            200
        )
        .await["count"],
        1
    );
}

#[tokio::test]
async fn explicit_objects_and_keyword_fields_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mapping = json!({"properties":{
        "author":{"properties":{"name":{"type":"text","fields":{"keyword":{"type":"keyword"}}}}},
        "year":{"type":"long"}
    }});
    request(&api, "PUT", "/library", json!({"mappings":mapping}), 200).await;
    let read = request(&api, "GET", "/library/_mapping", "", 200).await;
    assert_eq!(read["library"]["mappings"], mapping);
    request(
        &api,
        "PUT",
        "/library/_doc/a",
        json!({"author":{"name":"J. Smith"},"year":2024}),
        201,
    )
    .await;
    let count = request(
        &api,
        "POST",
        "/library/_count",
        json!({"query":{"term":{"author.name.keyword":"J. Smith"}}}),
        200,
    )
    .await;
    assert_eq!(count["count"], 1);
    for fields in [
        json!({"author":{"type":"nested","properties":{"name":{"type":"text"}}}}),
        json!({"author":{"properties":{"name":{"type":"text"}}},"author.name":{"type":"text"}}),
        json!({"title":{"type":"text","fields":{"keyword":{"type":"long"}}}}),
    ] {
        request(
            &api,
            "PUT",
            "/invalid",
            json!({"mappings":{"properties":fields}}),
            400,
        )
        .await;
    }
}

#[tokio::test]
async fn dynamic_growth_preserves_only_live_rows_and_keeps_explicit_indexes_strict() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    request(&api, "PUT", "/shoes", mappings(), 200).await;
    for id in ["a", "b", "gone"] {
        request(
            &api,
            "PUT",
            &format!("/items/_doc/{id}"),
            json!({"n":1}),
            201,
        )
        .await;
    }
    request(&api, "DELETE", "/items/_doc/gone", "", 200).await;
    request(&api, "PUT", "/items/_doc/a", json!({"n":2}), 200).await;
    request(
        &api,
        "POST",
        "/items/_update/b",
        json!({"doc":{"owner":{"city":"Breda"}}}),
        200,
    )
    .await;
    drop(api);
    let api = app(dir.path()).unwrap();
    request(&api, "PUT", "/shoes/_doc/a", json!({"new":true}), 400).await;
    let batch = r#"{"index":{"_id":"a"}}
{"n":"conflict","poison":true}
{"index":{"_id":"c"}}
{"price":10,"new":true}
{"index":{"_id":"d"}}
{"price":20.5,"tags":["a","b"]}
"#;
    let result = request(&api, "POST", "/items/_bulk", batch, 200).await;
    assert_eq!(result["items"][0]["index"]["status"], 400);
    assert_eq!(result["items"][1]["index"]["status"], 201);
    assert_eq!(result["items"][2]["index"]["status"], 201);
    drop(api);
    let api = app(dir.path()).unwrap();
    let mapping = request(&api, "GET", "/items/_mapping", "", 200).await;
    let fields = &mapping["items"]["mappings"]["properties"];
    assert_eq!(fields["price"]["type"], "double");
    assert!(fields.get("poison").is_none());
    assert_eq!(
        request(&api, "GET", "/items/_source/a", "", 200).await,
        json!({"n":2})
    );
    assert_eq!(
        request(&api, "GET", "/items/_source/b", "", 200).await,
        json!({"n":1,"owner":{"city":"Breda"}})
    );
    assert_eq!(
        request(&api, "GET", "/items/_count", "", 200).await["count"],
        4
    );
    for term in [
        json!({"owner.city.keyword":"Breda"}),
        json!({"tags.keyword":"a"}),
        json!({"new":true}),
    ] {
        assert_eq!(
            request(
                &api,
                "POST",
                "/items/_count",
                json!({"query":{"term":term}}),
                200
            )
            .await["count"],
            1
        );
    }
}

#[tokio::test]
async fn concurrent_field_additions_survive_reopen_and_ignore_interrupted_staging() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    request(&api, "PUT", "/items/_doc/a", json!({"n":1}), 201).await;
    tokio::join!(
        request(
            &api,
            "POST",
            "/items/_update/a",
            json!({"doc":{"left":true}}),
            200
        ),
        request(
            &api,
            "POST",
            "/items/_update/a",
            json!({"doc":{"right":true}}),
            200
        )
    );
    request(
        &api,
        "PUT",
        "/items/_doc/a",
        json!({"n":false,"bad":true}),
        400,
    )
    .await;
    drop(api);
    std::fs::create_dir(dir.path().join("index-items/generation-interrupted")).unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(
        request(&api, "GET", "/items/_source/a", "", 200).await,
        json!({"n":1,"left":true,"right":true})
    );
    drop(api);
    std::fs::write(dir.path().join("index-items/CURRENT"), "../other").unwrap();
    assert!(app(dir.path()).is_err());
}

#[tokio::test]
async fn failed_generation_commit_preserves_old_data_and_schema() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    request(&api, "PUT", "/items/_doc/a", json!({"n":1}), 201).await;
    let root = dir.path().join("index-items");
    let marker = root.join("CURRENT");
    let backup = root.join("backup");
    // Make the atomic rename fail after both rebuilding and staging writes.
    fs::rename(&marker, &backup).unwrap();
    fs::create_dir(&marker).unwrap();
    request(
        &api,
        "PUT",
        "/items/_doc/a",
        json!({"n":2,"added":true}),
        500,
    )
    .await;
    fs::remove_dir(&marker).unwrap();
    fs::rename(&backup, &marker).unwrap();
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
    assert_eq!(
        request(&api, "GET", "/items/_source/a", "", 200).await,
        json!({"n":1})
    );
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        request(&api, "GET", "/items/_source/a", "", 200).await,
        json!({"n":1})
    );
    let mapping = request(&api, "GET", "/items/_mapping", "", 200).await;
    assert!(
        mapping["items"]["mappings"]["properties"]
            .get("added")
            .is_none()
    );
    request(
        &api,
        "PUT",
        "/items/_doc/a",
        json!({"n":2,"added":true}),
        200,
    )
    .await;
}
