use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(api: &Router, path: &str, body: String, status: u16) -> Value {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let reply = api.clone().oneshot(request).await.unwrap();
    let code = reply.status();
    let data: Value =
        serde_json::from_slice(&to_bytes(reply.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{data}");
    data
}

#[tokio::test]
async fn bounds_apply_even_to_count_or_a_filtered_page_of_size_zero() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let words = (0..129).map(|i| format!("AB-{i}")).collect::<Vec<_>>();
    let full = "é".repeat(64);
    let long = format!("a{}", "b".repeat(127));
    let payload = json!({"index":{"_id":"a"}}).to_string()
        + "\n"
        + &json!({"word":words}).to_string()
        + "\n"
        + &json!({"index":{"_id":"b"}}).to_string()
        + "\n"
        + &json!({"word":[full,long]}).to_string()
        + "\n";
    assert_eq!(
        send(&api, "/items/_bulk", payload, 200).await["errors"],
        false
    );
    for clause in [
        json!({"prefix":{"word.keyword":"AB-"}}),
        json!({"wildcard":{"word.keyword":"AB-*"}}),
    ] {
        let q = json!({"bool":{"filter":[clause,{"term":{"word.keyword":"absent"}}]}});
        let response = send(
            &api,
            "/items/_search",
            json!({"size":0,"query":q}).to_string(),
            400,
        )
        .await;
        assert!(response.get("hits").is_none());
        let response = send(&api, "/items/_count", json!({"query":q}).to_string(), 400).await;
        assert!(response.get("count").is_none());
    }
    for kind in ["prefix", "wildcard"] {
        let body = |text: &str| json!({"query":{(kind):{"word.keyword":text}}}).to_string();
        assert_eq!(
            send(&api, "/items/_count", body(&full), 200).await["count"],
            1
        );
        send(&api, "/items/_count", body(&format!("{full}a")), 400).await;
    }
    let pattern = format!("a?{}", "b".repeat(126));
    assert_eq!(
        send(
            &api,
            "/items/_count",
            json!({"query":{"wildcard":{"word.keyword":pattern}}}).to_string(),
            200
        )
        .await["count"],
        1
    );
}

#[tokio::test]
async fn a_nearby_code_never_verifies_a_missing_identifier() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let payload = concat!(
        "{\"index\":{\"_id\":\"a\"}}\n{\"ean\":\"00011\"}\n",
        "{\"index\":{\"_id\":\"b\"}}\n{\"ean\":\"00012\"}\n"
    );
    assert_eq!(
        send(&api, "/items/_bulk", payload.into(), 200).await["errors"],
        false
    );
    let near = json!({"fuzzy":{"ean.keyword":{"value":"00013","fuzziness":1}}});
    let autocomplete = json!({"match_bool_prefix":{"ean.keyword":"0001"}});
    let exact = json!({"term":{"ean.keyword":"00011"}});
    let clauses = [
        (near.clone(), true, 2),
        (json!({"term":{"ean.keyword":"00013"}}), false, 0),
        (exact.clone(), false, 1),
        (
            json!({"bool":{"filter":exact,"should":autocomplete}}),
            true,
            1,
        ),
        (json!({"bool":{"must_not":near}}), true, 0),
        (json!({"bool":{"filter":autocomplete}}), true, 2),
        (
            json!({"fuzzy":{"ean.keyword":{"value":"00011","fuzziness":0}}}),
            true,
            1,
        ),
        (json!({"bool":{"must_not":autocomplete}}), true, 0),
    ];
    let body = clauses
        .iter()
        .map(|(q, _, _)| format!("{{}}\n{}\n", json!({"query":q})))
        .collect();
    let result = send(&api, "/items/_msearch", body, 200).await;
    let items = result["responses"].as_array().unwrap();
    assert_eq!(items.len(), clauses.len());
    for (row, (_, approx, n)) in items.iter().zip(clauses) {
        assert_eq!(row["hits"]["total"]["value"], n);
        if approx {
            assert_eq!(row["_rustsearch"]["approximate"], true);
        } else {
            assert!(row.get("_rustsearch").is_none());
        }
    }
    assert_eq!(items[2]["hits"]["hits"][0]["_id"], "a");
}
