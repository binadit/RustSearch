use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, data: Value, expected: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(format!("/sales/{path}").trim_end_matches('/'))
        .header("content-type", "application/json")
        .body(Body::from(data.to_string()))
        .unwrap();
    let result = api.clone().oneshot(request).await.unwrap();
    let status = result.status();
    let body = to_bytes(result.into_body(), 1024 * 1024).await.unwrap();
    let data: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, expected, "{data}");
    data
}

fn request(size: usize) -> Value {
    json!({"size":0,"query":{"term":{"group":"a"}},"aggs":{"brands":{"composite":{"size":size,"sources":[{"tag":{"terms":{"field":"label","order":"asc"}}}]}}}})
}
async fn fixture(api: &Router) {
    call(api,"PUT","",json!({"mappings":{"properties":{"label":{"type":"keyword"},"group":{"type":"keyword"},"name":{"type":"text"}}}}),200).await;
    for (id, source) in [
        (
            "1",
            json!({"label":["é","x","x","b","b","a",null],"group":"a"}),
        ),
        ("2", json!({"label":["b","a","A",""],"group":"a"})),
        ("3", json!({"label":null,"group":"a"})),
        ("4", json!({"group":"a"})),
        ("5", json!({"label":"excluded","group":"other"})),
        ("6", json!({"label":"old","group":"a"})),
    ] {
        call(api, "PUT", &format!("_doc/{id}"), source, 201).await;
    }
    call(api, "PUT", "_doc/6", json!({"label":"é","group":"a"}), 200).await;
}
#[tokio::test]
async fn exact_pages_and_exclusive_after() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let mut body = request(2);
    body["size"] = json!(1);
    body["from"] = json!(1);
    let mut actual = vec![];
    for key in ["A", "b", "é"] {
        let result = call(&api, "POST", "_search?typed_keys=true", body.clone(), 200).await;
        assert_eq!(result["hits"]["total"]["value"], 5);
        assert_eq!(result["hits"]["hits"].as_array().unwrap().len(), 1);
        let page = &result["aggregations"]["composite#brands"];
        assert_eq!(page["after_key"], json!({"tag":key}));
        body["aggs"]["brands"]["composite"]["after"] = page["after_key"].clone();
        for row in page["buckets"].as_array().unwrap() {
            actual.push(row.clone());
        }
    }
    let expected: Vec<_> = [("", 1), ("A", 1), ("a", 2), ("b", 2), ("x", 1), ("é", 2)]
        .map(|(key, n)| json!({"key":{"tag":key},"doc_count":n}))
        .into();
    assert_eq!(actual, expected);
    let empty = call(&api, "GET", "_search", body.clone(), 200).await;
    assert_eq!(empty["aggregations"]["brands"], json!({"buckets":[]}));
    for (after, key) in [("", "A"), ("aa", "b"), ("x", "é")] {
        body["aggs"]["brands"]["composite"]["after"] = json!({"tag":after});
        let result = call(&api, "POST", "_search", body.clone(), 200).await;
        let page = &result["aggregations"]["brands"];
        assert_eq!(page["buckets"][0]["key"]["tag"], key);
        if after == "x" {
            assert_eq!(page["after_key"], json!({"tag":"é"}));
        }
    }
    let all = json!({"size":0,"query":{"term":{"group":"a"}},"aggregations":{"brands":{"composite":{"sources":[{"tag":{"terms":{"field":"label"}}}]}}}});
    let response = call(&api, "POST", "_search", all, 200).await;
    assert_eq!(
        response["aggregations"]["brands"]["buckets"],
        json!(expected)
    );
}

#[tokio::test]
async fn unsupported_shapes_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    for (path, value) in [
        ("/aggs/brands/composite/size", json!(0)),
        ("/aggs/brands/composite/size", json!(1001)),
        ("/aggs/brands/composite/sources", json!([])),
        (
            "/aggs/brands/composite/sources",
            json!([{"x":{"terms":{"field":"label"}}},{"y":{"terms":{"field":"group"}}}]),
        ),
        (
            "/aggs/brands/composite/sources/0/tag/terms/order",
            json!("desc"),
        ),
        (
            "/aggs/brands/composite/sources/0/tag/terms/field",
            json!("name"),
        ),
        (
            "/aggs/brands/composite/sources/0/tag/terms/field",
            json!("unknown"),
        ),
        (
            "/aggs/brands/composite/sources/0/tag/terms",
            json!({"field":"group","missing_bucket":true}),
        ),
    ] {
        let mut body = request(2);
        *body.pointer_mut(path).unwrap() = value;
        call(&api, "POST", "_search", body, 400).await;
    }
    for after in [
        json!({"tag":null}),
        json!({"wrong":"a"}),
        json!({"tag":1}),
        json!({"tag":"a","x":"b"}),
        json!({"tag":"x".repeat(8193)}),
    ] {
        let mut body = request(2);
        body["aggs"]["brands"]["composite"]["after"] = after;
        call(&api, "POST", "_search", body, 400).await;
    }
    for path in ["distinct_by", "sibling", "child"] {
        let mut body = request(2);
        match path {
            "distinct_by" => body["distinct_by"] = json!("label"),
            "sibling" => body["aggs"]["other"] = json!({"terms":{"field":"group"}}),
            _ => body["aggs"]["brands"]["aggs"] = json!({"other":{"terms":{"field":"group"}}}),
        }
        call(&api, "POST", "_search", body, 400).await;
    }
}

#[tokio::test]
async fn virtual_keywords_and_empty_sets() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "_doc/a",
        json!({"product":{"brand":"BLUE"}}),
        201,
    )
    .await;
    call(
        &api,
        "PUT",
        "_doc/b",
        json!({"product":{"brand":["blue","BLUE"]}}),
        201,
    )
    .await;
    let mut body = json!({"size":0,"aggs":{"brands":{"composite":{"sources":[{"tag":{"terms":{"field":"product.brand.keyword"}}}]}}}});
    let result = call(&api, "GET", "_search", body.clone(), 200).await;
    assert_eq!(
        result["aggregations"]["brands"]["buckets"],
        json!([{"key":{"tag":"BLUE"},"doc_count":2},{"key":{"tag":"blue"},"doc_count":1}])
    );
    body["query"] = json!({"term":{"product.brand.keyword":"excluded"}});
    let result = call(&api, "GET", "_search", body, 200).await;
    assert_eq!(result["aggregations"]["brands"], json!({"buckets":[]}));
}

#[tokio::test]
async fn escaped_output_is_bounded_even_for_one_document() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let values: Vec<_> = (0..40)
        .map(|i| format!("{i:02}{}", "\u{1}".repeat(6000)))
        .collect();
    call(
        &api,
        "PUT",
        "",
        json!({"mappings":{"properties":{"label":{"type":"keyword"},"group":{"type":"keyword"}}}}),
        200,
    )
    .await;
    call(
        &api,
        "PUT",
        "_doc/1",
        json!({"label":values,"group":"a"}),
        201,
    )
    .await;
    let result = call(&api, "POST", "_search", request(40), 400).await;
    assert!(result.get("aggregations").is_none());
    let small = call(&api, "POST", "_search", request(2), 200).await;
    assert_eq!(
        small["aggregations"]["brands"]["buckets"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn multi_search_shares_the_parser_and_isolates_candidate_errors() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let valid = request(1);
    let mut invalid = valid.clone();
    invalid["query"] = json!({"fuzzy":{"name":{"value":"boat","fuzziness":1}}});
    let body = format!("{{}}\n{invalid}\n{{}}\n{valid}\n");
    let req = Request::post("/sales/_msearch")
        .header("content-type", "application/x-ndjson")
        .body(Body::from(body))
        .unwrap();
    let response = api.oneshot(req).await.unwrap();
    assert_eq!(response.status(), 200);
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    let result: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(result["responses"][0]["status"], 400);
    assert_eq!(
        result["responses"][1]["aggregations"]["brands"]["after_key"],
        json!({"tag":""})
    );
}
