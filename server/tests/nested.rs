use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &Value, expected: u16) -> Value {
    let payload = if method == "GET" {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(payload)
        .unwrap();
    let response = api.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    let result: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, expected, "{method} {path} {body}: {result}");
    result
}

fn mapping() -> Value {
    json!({"mappings":{"properties":{
        "brand":{"type":"keyword"},
        "name":{"type":"text","fields":{"keyword":{"type":"keyword"}}},
        "variants":{"type":"nested","properties":{
            "color":{"type":"keyword"},"size":{"type":"long"},"available":{"type":"boolean"}
        }}
    }}})
}

fn nested(query: Value) -> Value {
    json!({"nested":{"path":"variants","score_mode":"none","query":query}})
}

#[tokio::test]
async fn same_variant_filters_return_each_parent_once_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mapping = mapping();
    call(&api, "PUT", "/shoes", &mapping, 200).await;
    let blue = json!({"color":"blue","size":42,"available":true});
    for (id, brand, variants) in [
        (
            "mixed",
            "A",
            json!([{"color":"blue","size":41,"available":true},{"color":"red","size":42,"available":true}]),
        ),
        ("both", "A", json!([blue, blue])),
        ("other", "B", json!([blue])),
        (
            "sold",
            "A",
            json!([{"color":"blue","size":42,"available":false}]),
        ),
    ] {
        call(
            &api,
            "PUT",
            &format!("/shoes/_doc/{id}"),
            &json!({"brand":brand,"variants":variants}),
            201,
        )
        .await;
    }
    drop(api);
    let api = app(dir.path()).unwrap();
    let retrieved = call(&api, "GET", "/shoes/_mapping", &Value::Null, 200).await;
    assert_eq!(retrieved["shoes"], mapping);
    let query = nested(json!({"bool":{"filter":[
        {"term":{"variants.color":"blue"}},
        {"range":{"variants.size":{"gte":42,"lt":43}}},
        {"term":{"variants.available":true}}
    ]}}));
    let count = call(&api, "POST", "/shoes/_count", &json!({"query":query}), 200).await;
    assert_eq!(count["count"], 2);
    let filtered = json!({"query":{"bool":{"filter":[{"term":{"brand":"A"}},query]}}});
    let result = call(&api, "POST", "/shoes/_search", &filtered, 200).await;
    assert_eq!(result["hits"]["total"]["value"], 1);
    let hit = &result["hits"]["hits"][0];
    assert_eq!(hit["_id"], "both");
    assert_eq!(hit["_source"]["variants"], json!([blue, blue]));
    for (predicate, count) in [
        (json!({"term":{"variants.available":false}}), 1),
        (json!({"range":{"variants.size":{"lt":42}}}), 1),
        (json!({"bool":{"filter":{"term":{"variants.size":42}}}}), 4),
    ] {
        let body = json!({"query":nested(predicate)});
        assert_eq!(
            call(&api, "POST", "/shoes/_count", &body, 200).await["count"],
            count
        );
    }
}

#[tokio::test]
async fn reject_unsupported_nested_forms_and_enforce_caps() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/shoes", &mapping(), 200).await;
    let item = json!({"color":"blue"});
    for (length, status) in [(32, 201), (33, 400)] {
        call(
            &api,
            "PUT",
            "/shoes/_doc/test",
            &json!({"variants":vec![item.clone();length]}),
            status,
        )
        .await;
    }
    let blue = json!({"term":{"variants.color":"blue"}});
    let eight = nested(json!({"bool":{"filter":vec![blue.clone();8]}}));
    let result = call(&api, "POST", "/shoes/_count", &json!({"query":eight}), 200).await;
    assert_eq!(result["count"], 1);
    for query in [
        json!({"nested":{"path":"variants","query":blue}}),
        json!({"nested":{"path":"variants","score_mode":"avg","query":blue}}),
        json!({"nested":{"path":"variants","score_mode":"none","query":blue,"ignore_unmapped":true}}),
        nested(json!({"term":{"brand":"other"}})),
        nested(json!({"term":{"variants.size":42.5}})),
        nested(json!({"term":{"variants.color":true}})),
        nested(json!({"term":{"variants.part.color":"blue"}})),
        nested(json!({"term":{"variants.unknown":"blue"}})),
        nested(json!({"range":{"variants.color":{"gt":1}}})),
        nested(json!({"range":{"variants.size":{"lte":42.5}}})),
        nested(json!({"terms":{"variants.color":["blue"]}})),
        nested(json!({"bool":{"filter":[]}})),
        nested(json!({"bool":{"filter":vec![blue.clone();9]}})),
        nested(json!({"bool":{"filter":blue,"must_not":blue}})),
        nested(nested(blue.clone())),
        json!({"bool":{"must":nested(blue.clone())}}),
    ] {
        call(&api, "POST", "/shoes/_search", &json!({"query":query}), 400).await;
    }
}

#[tokio::test]
async fn nested_mappings_require_explicit_direct_supported_children() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let children = |n: usize| {
        (0..n)
            .map(|i| (format!("field{i}"), json!({"type":"long"})))
            .collect::<serde_json::Map<_, _>>()
    };
    let valid = json!({"type":"nested","properties":{"size":{"type":"long"}}});
    for properties in [
        json!({"v":{"type":"nested"}}),
        json!({"v":{"type":"nested","properties":{}}}),
        json!({"x.v": valid}),
        json!({"v": valid, "v.color":{"type":"keyword"}}),
        json!({"outer":{"properties":{"variants":valid}}}),
        json!({"v":{"type":"nested","properties":{"deep.key":{"type":"keyword"}}}}),
        json!({"v":{"type":"nested","properties":{"obj":{"properties":{"x":{"type":"keyword"}}}}}}),
        json!({"v":{"type":"nested","properties":{"value":{"type":"double"}}}}),
        json!({"v":{"type":"nested","properties":children(17)}}),
        json!({"v":{"type":"nested","properties":children(16)},"extra":valid}),
    ] {
        call(
            &api,
            "PUT",
            "/bad",
            &json!({"mappings":{"properties":properties}}),
            400,
        )
        .await;
    }
    let full = json!({"mappings":{"properties":{"v":{"type":"nested","properties":children(16)}}}});
    call(&api, "PUT", "/full", &full, 200).await;
    assert_eq!(
        call(&api, "GET", "/full/_mapping", &Value::Null, 200).await["full"],
        full
    );
}

#[tokio::test]
async fn nested_terms_count_children_once_per_key_and_validate_before_scanning() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/shoes", &mapping(), 200).await;
    let group = json!({"nested":{"path":"variants"},"aggs":{"colors":{"terms":{"field":"variants.color","size":1}}}});
    let query = json!({"size":0,"aggregations":{"v":group}});
    let result = call(&api, "POST", "/shoes/_search", &query, 200).await;
    assert_eq!(result["aggregations"]["v"]["doc_count"], 0);
    for invalid in [
        json!({"nested":{"path":"brand"}}),
        json!({"nested":{"path":"unknown"}}),
        json!({"nested":{"path":"variants","other":true}}),
        json!({"nested":{"path":"variants"},"aggs":{"x":{"terms":{"field":"brand"}}}}),
        json!({"nested":{"path":"variants"},"aggs":{"x":{"terms":{"field":"variants.size"}}}}),
        json!({"nested":{"path":"variants"},"aggs":{"x":{"terms":{"field":"variants.color","size":0}}}}),
        json!({"nested":{"path":"variants"},"aggs":{"x":{"terms":{"field":"variants.color","size":1001}}}}),
        json!({"nested":{"path":"variants"},"aggs":{"doc_count":{"terms":{"field":"variants.color"}}}}),
        json!({"nested":{"path":"variants"},"aggs":{"x":{"terms":{"field":"variants.color","order":{"_key":"asc"}}}}}),
    ] {
        call(
            &api,
            "POST",
            "/shoes/_search",
            &json!({"aggs":{"v":invalid}}),
            400,
        )
        .await;
    }
    call(
        &api,
        "POST",
        "/shoes/_search",
        &json!({"aggs":{"v":group,"w":group}}),
        400,
    )
    .await;
    let doc = json!({"variants":[{"color":["red","blue","blue",null],"size":42},{"color":"red","size":41},null,{},{"color":[]}]});
    call(&api, "PUT", "/shoes/_doc/a", &doc, 201).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    let result = call(&api, "POST", "/shoes/_search?typed_keys=true", &query, 200).await;
    assert_eq!(
        result["aggregations"],
        json!({"nested#v":{"doc_count":4,"sterms#colors":{
            "buckets":[{"key":"red","doc_count":2}],"sum_other_doc_count":1,"doc_count_error_upper_bound":0
        }}})
    );
    for (size, total) in [(42, 1), (41, 0)] {
        let condition = nested(
            json!({"bool":{"filter":[{"term":{"variants.color":"blue"}},{"term":{"variants.size":size}}]}}),
        );
        let result = call(
            &api,
            "POST",
            "/shoes/_count",
            &json!({"query":condition}),
            200,
        )
        .await;
        assert_eq!(result["count"], total);
    }
}
