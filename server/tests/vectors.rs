use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(api: &Router, method: &str, path: &str, body: impl ToString, status: u16) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let actual = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        actual,
        status,
        "{method} {path}: {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

fn mapping() -> Value {
    json!({"mappings":{"properties":{"point":{"type":"knn_vector","dimension":2},"group":{"type":"keyword"}}}})
}
fn request() -> Value {
    json!({"query":{"knn":{"point":{"vector":[0,0],"k":3}}}})
}
async fn ids(api: &Router, index: &str, q: Value, expected: &[&str]) -> Value {
    let value = send(api, "POST", &format!("/{index}/_search"), q, 200).await;
    let hits = &value["hits"]["hits"];
    assert_eq!(
        hits.as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        expected
    );
    value["hits"].clone()
}
#[tokio::test]
async fn filtered_exact_neighbors_survive_mutations_restart_and_reindex() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    send(&api, "PUT", "/old", mapping(), 200).await;
    for (id, point, group) in [
        ("b", json!([-1, 0]), "a"),
        ("a", json!([1, 0]), "b"),
        ("c", json!([0, 2]), "a"),
        ("d", json!([0, 0]), "b"),
        ("e", Value::Null, "a"),
    ] {
        send(
            &api,
            "PUT",
            &format!("/old/_doc/{id}"),
            json!({"point":point,"group":group}),
            201,
        )
        .await;
    }
    send(&api, "PUT", "/old/_doc/f", json!({"group":"a"}), 201).await;
    let hits = ids(&api, "old", request(), &["d", "a", "b"]).await;
    assert_eq!(hits["total"]["value"], 3);
    assert_eq!(hits["hits"][0]["_score"], 1.0);
    assert_eq!(hits["hits"][1]["_score"], 0.5);
    let mut q = request();
    q["query"]["knn"]["point"]["filter"] = json!({"term":{"group":"a"}});
    ids(&api, "old", q, &["b", "c"]).await;
    send(&api, "DELETE", "/old/_doc/d", "", 200).await;
    send(
        &api,
        "POST",
        "/old/_update/a",
        json!({"doc":{"point":[7,0]}}),
        200,
    )
    .await;
    drop(api);
    let api = app(dir.path()).unwrap();
    ids(&api, "old", request(), &["b", "c", "a"]).await;
    send(
        &api,
        "POST",
        "/_reindex",
        json!({"source":{"index":"old"},"dest":{"index":"new"}}),
        200,
    )
    .await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        send(&api, "GET", "/new/_mapping", "", 200).await["new"],
        mapping()
    );
    ids(&api, "new", request(), &["b", "c", "a"]).await;
    let mut q = request();
    q["size"] = json!(1);
    assert_eq!(ids(&api, "new", q, &["b"]).await["total"]["value"], 3);
}
#[tokio::test]
async fn reject_invalid_mappings_values_and_unsupported_combinations() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for dimension in [json!(0), json!(2049), json!(-1), json!(1.5), Value::Null] {
        let mut bad = mapping();
        bad["mappings"]["properties"]["point"]["dimension"] = dimension;
        send(&api, "PUT", "/old", bad, 400).await;
    }
    send(&api, "PUT", "/old", mapping(), 200).await;
    send(&api, "PUT", "/old/_doc/a", json!({"point":[0,1]}), 201).await;
    for point in [
        json!([1]),
        json!([]),
        json!(1),
        json!([1, null]),
        json!([1, 1e99]),
        json!([[1, 2]]),
        json!([1, 2, 3]),
    ] {
        send(&api, "PUT", "/old/_doc/a", json!({"point":point}), 400).await;
        let mut q = request();
        q["query"]["knn"]["point"]["vector"] = point;
        send(&api, "POST", "/old/_search", q, 400).await;
    }
    for pair in [
        ("k", json!(0)),
        ("k", json!(101)),
        ("k", json!(-1)),
        ("filter", json!({"term":{"group":["a"]}})),
        ("filter", json!({"term":{"point":2}})),
        ("filter", json!({"match_all":{}})),
        ("boost", json!(2)),
    ] {
        let mut q = request();
        q["query"]["knn"]["point"][pair.0] = pair.1;
        send(&api, "POST", "/old/_search", q, 400).await;
    }
    for q in [
        json!({"size":4,"query":request()["query"]}),
        json!({"query":{"term":{"point":1}}}),
        json!({"query":request()["query"],"sort":[]}),
    ] {
        send(&api, "POST", "/old/_search", q, 400).await;
    }
    ids(&api, "old", request(), &["a"]).await;
}

#[tokio::test]
async fn vector_fields_preserve_lexical_queries_and_typed_filters() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mut definition = mapping();
    let fields = &mut definition["mappings"]["properties"];
    fields["other"] = json!({"type":"knn_vector","dimension":1});
    fields["active"] = json!({"type":"boolean"});
    fields["year"] = json!({"type":"long"});
    fields["body"] = json!({"type":"text"});
    send(&api, "PUT", "/old", definition, 200).await;
    send(
        &api,
        "PUT",
        "/old/_doc/1",
        json!({"point":[1,2],"other":[0],"body":"report","active":true,"year":2024}),
        201,
    )
    .await;
    send(
        &api,
        "PUT",
        "/old/_doc/2",
        json!({"point":[0,0],"body":"summary","active":false,"year":2025}),
        201,
    )
    .await;
    for term in [json!({"active":true}), json!({"year":2024})] {
        let mut q = request();
        q["query"]["knn"]["point"]["filter"] = json!({"term":term});
        ids(&api, "old", q, &["1"]).await;
    }
    ids(
        &api,
        "old",
        json!({"query":{"knn":{"other":{"vector":[0],"k":1}}}}),
        &["1"],
    )
    .await;
    ids(
        &api,
        "old",
        json!({"query":{"match":{"body":"report"}}}),
        &["1"],
    )
    .await;
    let mut empty = request();
    empty["size"] = json!(0);
    assert_eq!(ids(&api, "old", empty, &[]).await["total"]["value"], 2);
}

#[tokio::test]
async fn fuse_ranks_on_one_index_with_shared_filter_and_exact_references() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mut schema = mapping();
    schema["mappings"]["properties"]["title"] = json!({"type":"text"});
    schema["mappings"]["properties"]["code"] = json!({"type":"keyword"});
    send(&api, "PUT", "/manuals", schema, 200).await;
    for (id, title, point, group) in [
        ("a", "paper jam", json!([1, 0]), "v1"),
        ("b", "sheet stuck", json!([0, 0]), "v1"),
        ("c", "paper jam", Value::Null, "v1"),
        ("d", "paper jam", json!([0, 0]), "v2"),
    ] {
        send(
            &api,
            "PUT",
            &format!("/manuals/_doc/{id}"),
            json!({"title":title,"point":point,"group":group,"code":id}),
            201,
        )
        .await;
    }
    let q = json!({"query":{"rustsearch_rrf":{"text":{"title":"paper jam"},"knn":{"point":{"vector":[0,0],"k":3,"filter":{"term":{"group":"v1"}}}}}}});
    let hits = ids(&api, "manuals", q.clone(), &["a", "b", "c"]).await;
    assert_eq!(hits["total"]["value"], 3);
    assert!((hits["hits"][0]["_score"].as_f64().unwrap() - (1.0 / 61.0 + 1.0 / 62.0)).abs() < 1e-7);
    let mut one = q.clone();
    one["size"] = json!(1);
    one["query"]["rustsearch_rrf"]["text"] = json!({"code":"a"});
    ids(&api, "manuals", one, &["a"]).await;
    let mut tie = q.clone();
    tie["query"]["rustsearch_rrf"]["text"] = json!({"code":"c"});
    tie["query"]["rustsearch_rrf"]["knn"]["point"]["k"] = json!(1);
    assert_eq!(ids(&api, "manuals", tie, &["b"]).await["total"]["value"], 2);
    for (key, value) in [
        ("text", json!({"title":" "})),
        ("text", json!({"title":"paper","code":"a"})),
        ("text", json!({"unknown":"x"})),
        ("extra", json!(true)),
        ("knn", json!({})),
    ] {
        let mut bad = q.clone();
        bad["query"]["rustsearch_rrf"][key] = value;
        send(&api, "POST", "/manuals/_search", bad, 400).await;
    }
    send(&api, "DELETE", "/manuals/_doc/a", "", 200).await;
    ids(&api, "manuals", q, &["b", "c"]).await;
}
