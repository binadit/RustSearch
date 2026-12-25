use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{ScopedGrant, app};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

#[tokio::test]
async fn one_shard_per_index_and_one_row_per_segment() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "GET", "/_cat/shards?format=json", "").await,
        (200, json!([]))
    );
    for (path, body) in [
        ("/b/_doc/1", r#"{"n":1}"#),
        ("/b/_doc/2", r#"{"n":2}"#),
        ("/a/_doc/1", r#"{"n":1}"#),
    ] {
        assert_eq!(call(&api, "PUT", path, body).await.0, 201);
    }
    assert_eq!(call(&api, "PUT", "/b/_alias/live", "").await.0, 200);
    let row = |index: &str, docs: &str| json!({"index":index,"shard":"0","prirep":"p","state":"STARTED","docs":docs,"node":"RustSearch"});
    assert_eq!(
        call(&api, "GET", "/_cat/shards?format=json", "").await,
        (200, json!([row("a", "1"), row("b", "2")]))
    );
    for name in ["b", "live"] {
        let path = format!("/_cat/shards/{name}?format=json&h=i,d,st");
        assert_eq!(
            call(&api, "GET", &path, "").await,
            (200, json!([{"i":"b","d":"2","st":"STARTED"}]))
        );
    }

    // The table and the segment inventory describe the same segments.
    let inventory = call(&api, "GET", "/b/_segments", "").await.1;
    let known = &inventory["indices"]["b"]["shards"]["0"][0]["segments"];
    let (status, rows) = call(&api, "GET", "/_cat/segments/b?format=json&bytes=b", "").await;
    assert_eq!(status, 200);
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), known.as_object().unwrap().len());
    assert!(!rows.is_empty());
    for row in rows {
        let segment = &known[row["segment"].as_str().unwrap()];
        assert_eq!(
            row,
            &json!({"index":"b","shard":"0","prirep":"p","segment":row["segment"],
                "docs.count":segment["num_docs"].to_string(),"docs.deleted":segment["deleted_docs"].to_string(),
                "size":segment["size_in_bytes"].to_string(),"searchable":"true"})
        );
    }
    let short = call(&api, "GET", "/_cat/segments?h=si,index&format=json", "").await;
    assert!(
        short.1.as_array().unwrap().iter().all(|row| {
            let size = row["si"].as_str().unwrap();
            size.ends_with("kb") || size.trim_end_matches('b').parse::<u32>().is_ok()
        }),
        "{short:?}"
    );

    for (path, status) in [
        ("/_cat/health", 400),
        ("/_cat/health?format=json&h=pending_tasks", 400),
        ("/_cat/health?format=json&ts=no", 400),
        ("/_cat/nodes?format=json&h=ip", 400),
        ("/_cat/master", 400),
        ("/_cat/plugins", 400),
        ("/_cat/pending_tasks?format=json&ts=true", 400),
        ("/_cluster/settings?flat_settings=true", 400),
        ("/_cluster/pending_tasks?local=true", 400),
        ("/_cat/health?format=json&ts=false&h=epoch", 400),
        ("/_cat/shards", 400),
        ("/_cat/shards?format=text", 400),
        ("/_cat/shards?format=json&bytes=b", 400),
        ("/_cat/shards?format=json&h=store", 400),
        ("/_cat/shards/a,b?format=json", 400),
        ("/_cat/shards/none?format=json", 404),
        ("/_cat/segments?format=json&bytes=kb", 400),
        ("/_cat/segments?format=json&bytes=b&bytes=b", 400),
        ("/_cat/segments?format=json&bytes=b&bytes=kb", 400),
        ("/_cat/segments/none?format=json", 404),
    ] {
        assert_eq!(call(&api, "GET", path, "").await.0, status, "{path}");
    }
    for path in [
        "/_cat/health?format=json",
        "/_cat/shards?format=json",
        "/_cat/segments/a?format=json",
        "/_cat/nodes?format=json",
        "/_cluster/settings",
    ] {
        assert_eq!(call(&api, "GET", path, "{}").await.0, 400);
        let mut request = Request::get(path).body(Body::empty()).unwrap();
        request.extensions_mut().insert(ScopedGrant);
        let reply = api.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status().as_u16(), 403);
    }
}

#[tokio::test]
async fn health_counts_the_shards_of_one_name() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for name in ["a", "b"] {
        let mapping = r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#;
        assert_eq!(call(&api, "PUT", &format!("/{name}"), mapping).await.0, 200);
    }
    let row = call(&api, "GET", "/_cat/health?format=json&ts=false", "").await;
    assert_eq!(
        row,
        (
            200,
            json!([{"cluster":"rustsearch-local","status":"green","node.total":"1","node.data":"1","shards":"2",
                "pri":"2","relo":"0","init":"0","unassign":"0","active_shards_percent":"100.0%"}])
        )
    );
    let short = call(&api, "GET", "/_cat/health?format=json&h=t,st,sh,p,u", "").await;
    assert_eq!(short.1[0].as_object().unwrap().len(), 5);
    assert!(short.1[0]["t"].as_str().unwrap().parse::<u64>().unwrap() > 1_700_000_000);
    for (path, count) in [
        ("/_cluster/health", 2),
        ("/_cluster/health/a", 1),
        ("/_cluster/health/b?wait_for_status=yellow&timeout=500ms", 1),
        ("/_cluster/health?wait_for_status=green&timeout=60s", 2),
    ] {
        let (status, health) = call(&api, "GET", path, "").await;
        assert_eq!(status, 200, "{path}");
        for field in [
            "number_of_indices",
            "active_primary_shards",
            "active_shards",
        ] {
            assert_eq!(health[field], count, "{path} {field}");
        }
        for field in [
            "relocating_shards",
            "initializing_shards",
            "unassigned_shards",
        ] {
            assert_eq!(health[field], 0, "{path} {field}");
        }
        assert_eq!(health["status"], "green");
        assert_eq!(health["timed_out"], false);
        assert_eq!(health["active_shards_percent_as_number"], 100.0);
    }
    for (path, status) in [
        ("/_cluster/health/none", 404),
        ("/_cluster/health/a,b", 400),
        ("/_cluster/health?wait_for_status=red", 400),
        ("/_cluster/health?wait_for_nodes=2", 400),
        ("/_cluster/health?timeout=1", 400),
        ("/_cluster/health?timeout=1s&timeout=1s", 400),
    ] {
        assert_eq!(call(&api, "GET", path, "").await.0, status, "{path}");
    }
}

#[tokio::test]
async fn statistics_search_targets_and_caches_name_every_index_once() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let none = json!({"total":0,"successful":0,"failed":0});
    assert_eq!(
        call(&api, "GET", "/_stats", "").await,
        (
            200,
            json!({"_shards":none,"_all":{"primaries":{},"total":{}},"indices":{}})
        )
    );
    for path in ["/b/_doc/1", "/b/_doc/2", "/a/_doc/1"] {
        assert_eq!(call(&api, "PUT", path, r#"{"n":1}"#).await.0, 201);
    }
    assert_eq!(call(&api, "DELETE", "/b/_doc/2", "").await.0, 200);
    assert_eq!(call(&api, "PUT", "/b/_alias/live", "").await.0, 200);

    let all = call(&api, "GET", "/_stats", "").await.1;
    let docs = call(&api, "GET", "/_stats/docs", "").await.1;
    let segments = call(&api, "GET", "/_segments", "").await.1;
    let mut sum = 0;
    for name in ["a", "b"] {
        let one = &all["indices"][name];
        assert_eq!(one["primaries"], one["total"]);
        assert_eq!(one["total"]["docs"], docs["indices"][name]["total"]["docs"]);
        let size: u64 = segments["indices"][name]["shards"]["0"][0]["segments"]
            .as_object()
            .unwrap()
            .values()
            .map(|segment| segment["size_in_bytes"].as_u64().unwrap())
            .sum();
        assert!(size > 0);
        assert_eq!(one["total"]["store"], json!({"size_in_bytes":size}));
        sum += size;
    }
    assert_eq!(all["indices"].as_object().unwrap().len(), 2);
    assert_eq!(all["_all"]["total"]["store"]["size_in_bytes"], sum);
    assert_eq!(all["_all"]["total"]["docs"], docs["_all"]["total"]["docs"]);
    let mut node = call(&api, "GET", "/_nodes/stats", "").await.1;
    let mut cluster = call(&api, "GET", "/_cluster/stats", "").await.1;
    for stamp in [
        node["nodes"]["local"]["timestamp"].take(),
        cluster["timestamp"].take(),
    ] {
        assert!(stamp.as_u64().unwrap() > 1_700_000_000_000);
    }
    let one = json!({"total":1,"successful":1,"failed":0});
    let known = call(&api, "GET", "/_nodes", "").await.1;
    assert_eq!(
        node,
        json!({"_nodes":one,"cluster_name":known["cluster_name"],"nodes":{"local":{
            "timestamp":null,"name":known["nodes"]["local"]["name"],"roles":known["nodes"]["local"]["roles"],
            "indices":all["_all"]["total"]}}})
    );
    assert_eq!(
        cluster,
        json!({"_nodes":one,"cluster_name":known["cluster_name"],"timestamp":null,"status":"green",
            "indices":{"count":2,"shards":{"total":2,"primaries":2,"replication":0.0},
                "docs":all["_all"]["total"]["docs"],"store":all["_all"]["total"]["store"]},
            "nodes":{"count":{"total":1},"versions":[known["nodes"]["local"]["version"]]}})
    );
    for path in [
        "/_nodes/stats?level=shards",
        "/_cluster/stats?flat_settings=true",
    ] {
        assert_eq!(call(&api, "GET", path, "").await.0, 400, "{path}");
    }
    for name in ["b", "live"] {
        let one = call(&api, "GET", &format!("/{name}/_stats"), "").await.1;
        assert_eq!(one["indices"], json!({"b":all["indices"]["b"]}));
        assert_eq!(one["_all"], all["indices"]["b"]);
    }

    let shard = |name: &str| json!([{"state":"STARTED","primary":true,"node":"local","relocating_node":null,"shard":0,"index":name}]);
    let nodes = json!({"local":{"name":"RustSearch"}});
    for method in ["GET", "POST"] {
        assert_eq!(
            call(&api, method, "/_search_shards", "").await,
            (
                200,
                json!({"nodes":nodes,"indices":{"a":{},"b":{}},"shards":[shard("a"),shard("b")]})
            )
        );
        assert_eq!(
            call(&api, method, "/live/_search_shards", "").await,
            (
                200,
                json!({"nodes":nodes,"indices":{"b":{}},"shards":[shard("b")]})
            )
        );
    }
    let cleared = |n: u64| {
        (
            200,
            json!({"_shards":{"total":n,"successful":n,"failed":0}}),
        )
    };
    for (path, n) in [
        ("/_cache/clear", 2),
        ("/_cache/clear?query=true&request=false&fielddata=true", 2),
        ("/live/_cache/clear?file=true", 1),
    ] {
        assert_eq!(call(&api, "POST", path, "").await, cleared(n));
    }
    for (method, path, body, status) in [
        ("GET", "/none/_stats", "", 404),
        ("GET", "/none/_search_shards", "", 200),
        ("POST", "/none/_cache/clear", "", 404),
        ("GET", "/a,b/_stats", "", 400),
        ("GET", "/_stats?level=shards", "", 400),
        ("GET", "/_stats?query=true", "", 400),
        ("GET", "/a/_search_shards?routing=x", "", 400),
        (
            "POST",
            "/a/_search_shards",
            r#"{"slice":{"id":0,"max":2}}"#,
            400,
        ),
        ("POST", "/a/_cache/clear?query=yes", "", 400),
        ("POST", "/a/_cache/clear?query=true&query=true", "", 400),
        ("POST", "/a/_cache/clear?fields=n", "", 400),
        ("GET", "/_cache/clear", "", 405),
    ] {
        let reply = call(&api, method, path, body).await;
        assert_eq!(reply.0, status, "{method} {path}");
    }
    for (method, path) in [
        ("GET", "/a/_stats"),
        ("GET", "/_search_shards"),
        ("POST", "/a/_cache/clear"),
    ] {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        request.extensions_mut().insert(ScopedGrant);
        let reply = api.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status().as_u16(), 403);
    }
}
