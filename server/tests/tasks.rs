use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{BackupPlaces, ScopedGrant, app, backup_app};
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;

fn request(method: &str, path: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

async fn send(api: &Router, request: Request<Body>) -> (u16, Value) {
    let res = api.clone().oneshot(request).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 1 << 24).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

async fn call(api: &Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    send(api, request(method, path, body)).await
}

/// Start work without waiting and return its task once it has ended.
async fn detached(api: &Router, path: &str, body: &str) -> (String, Value) {
    let (status, reply) = call(api, "POST", path, body).await;
    assert_eq!(status, 200, "{path}: {reply}");
    assert_eq!(reply.as_object().unwrap().len(), 1);
    let id = reply["task"].as_str().unwrap().to_owned();
    for _ in 0..500 {
        let (status, task) = call(api, "GET", &format!("/_tasks/{id}"), "").await;
        assert_eq!(status, 200);
        if task["completed"] == true {
            return (id, task);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{path} did not finish");
}

async fn fill(api: &Router, count: usize) {
    let lines: String = (0..count)
        .map(|n| format!("{{\"index\":{{\"_id\":\"{n}\"}}}}\n{{\"stock\":{n}}}\n"))
        .collect();
    let (status, reply) = call(api, "POST", "/items/_bulk", &lines).await;
    assert_eq!((status, &reply["errors"]), (200, &json!(false)));
}

#[tokio::test]
async fn work_without_a_waiting_client_leaves_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fill(&api, 20).await;

    let body = r#"{"source":{"index":"items"},"dest":{"index":"copy"}}"#;
    let (id, task) = detached(&api, "/_reindex?wait_for_completion=false", body).await;
    assert_eq!(task["response"]["created"], 20);
    assert_eq!(task.get("error"), None);
    assert_eq!(task["task"]["action"], "indices:data/write/reindex");
    assert_eq!(task["task"]["description"], "POST /_reindex");
    assert_eq!(id, format!("local:{}", task["task"]["id"]));
    // The result can be read again.
    assert_eq!(
        call(&api, "GET", &format!("/_tasks/{id}"), "").await.1,
        task
    );
    assert_eq!(call(&api, "GET", "/copy/_count", "").await.1["count"], 20);

    let query = r#"{"query":{"range":{"stock":{"lt":5}}}}"#;
    let path = "/copy/_update_by_query?refresh=true&wait_for_completion=false";
    assert_eq!(
        detached(&api, path, query).await.1["response"]["updated"],
        5
    );
    let path = "/copy/_delete_by_query?wait_for_completion=false&scroll_size=2";
    let gone = detached(&api, path, query).await.1;
    assert_eq!(
        (&gone["response"]["deleted"], &gone["response"]["batches"]),
        (&json!(5), &json!(3))
    );
    assert_eq!(call(&api, "GET", "/copy/_count", "").await.1["count"], 15);

    // A refusal ends in the task and changes nothing.
    let (_, failed) = detached(&api, "/_reindex?wait_for_completion=false", body).await;
    assert_eq!(failed["error"]["type"], "resource_already_exists_exception");
    assert_eq!(failed.get("response"), None);
    assert_eq!(
        call(&api, "GET", "/_tasks", "").await,
        (200, json!({"nodes":{}}))
    );
}

/// More than one check of a worker lies between start and end.
const COPY: &str = r#"{"source":{"index":"items"},"dest":{"index":"copy"}}"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_running_copy_is_listed_and_stops_without_a_new_index() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for part in 0..5 {
        let lines: String = (0..9000)
            .map(|n| format!("{{\"index\":{{\"_id\":\"{part}-{n}\"}}}}\n{{\"stock\":{n}}}\n"))
            .collect();
        assert_eq!(call(&api, "POST", "/items/_bulk", &lines).await.0, 200);
    }
    let (_, reply) = call(&api, "POST", "/_reindex?wait_for_completion=false", COPY).await;
    let id = reply["task"].as_str().unwrap().to_owned();
    let (_, task) = call(&api, "GET", &format!("/_tasks/{id}"), "").await;
    assert_eq!(task["completed"], false);
    let (_, listed) = call(&api, "GET", "/_tasks?actions=*reindex", "").await;
    let row = &listed["nodes"]["local"]["tasks"][&id];
    assert_eq!(row["cancellable"], true);
    assert_eq!(row.get("description"), None);
    let (_, flat) = call(&api, "GET", "/_tasks?group_by=none&detailed=true", "").await;
    assert_eq!(flat["tasks"][0]["description"], "POST /_reindex");
    let (_, other) = call(&api, "GET", "/_tasks?actions=*search,*bulk", "").await;
    assert_eq!(other, json!({"nodes":{}}));
    let (_, rows) = call(&api, "GET", "/_cat/tasks?format=json&h=action,ti,node", "").await;
    assert_eq!(
        rows,
        json!([{"action":"indices:data/write/reindex","ti":id,"node":"RustSearch"}])
    );

    let (status, stopped) = call(&api, "POST", &format!("/_tasks/{id}/_cancel"), "").await;
    assert_eq!(status, 200);
    assert_eq!(stopped["nodes"]["local"]["tasks"][&id]["cancelled"], true);
    for _ in 0..500 {
        let (_, task) = call(&api, "GET", &format!("/_tasks/{id}"), "").await;
        if task["completed"] == true {
            assert_eq!(task["error"]["type"], "task_cancelled_exception");
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The worker frees the name for a next copy, and left nothing behind.
    for round in 0.. {
        let (status, _) = call(&api, "POST", "/_reindex", COPY).await;
        if status == 200 {
            break;
        }
        assert_eq!(status, 429);
        assert!(round < 500);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        call(&api, "GET", "/copy/_count", "").await.1["count"],
        45_000
    );

    // A waiting client hears it too.
    call(&api, "DELETE", "/copy", "").await;
    let waiting = {
        let api = api.clone();
        tokio::spawn(async move { call(&api, "POST", "/_reindex", COPY).await })
    };
    for round in 0.. {
        let (_, stopped) = call(&api, "POST", "/_tasks/_cancel?actions=*reindex", "").await;
        if stopped["nodes"]["local"].is_object() {
            break;
        }
        assert!(round < 5000);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let (status, reply) = waiting.await.unwrap();
    assert_eq!(
        (status, &reply["error"]["type"]),
        (400, &json!("task_cancelled_exception"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_change_by_query_writes_no_further_batch() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let lines: String = (0..5000)
        .map(|n| format!("{{\"index\":{{\"_id\":\"{n}\"}}}}\n{{\"stock\":1}}\n"))
        .collect();
    assert_eq!(call(&api, "POST", "/items/_bulk", &lines).await.0, 200);
    let path = "/items/_update_by_query?wait_for_completion=false&scroll_size=1";
    let body = r#"{"script":{"source":"ctx._source.stock += params.delta","params":{"delta":1}}}"#;
    let (status, reply) = call(&api, "POST", path, body).await;
    assert_eq!(status, 200, "{reply}");
    let id = reply["task"].as_str().unwrap().to_owned();
    let changed = async || {
        let query = r#"{"query":{"term":{"stock":2}}}"#;
        let (_, reply) = call(&api, "POST", "/items/_count", query).await;
        reply["count"].as_u64().unwrap()
    };
    for round in 0.. {
        if changed().await > 0 {
            break;
        }
        assert!(round < 5000);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let stop = format!("/_tasks/{id}/_cancel");
    assert_eq!(call(&api, "POST", &stop, "").await.0, 200);
    // A write waits for the lock that the worker holds until it stops.
    let (status, _) = call(&api, "PUT", "/items/_doc/after", r#"{"stock":0}"#).await;
    assert_eq!(status, 201);
    let after = changed().await;
    assert!((1..5000).contains(&after), "{after} documents changed");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(changed().await, after);
}

#[tokio::test]
async fn unknown_tasks_options_and_grants_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fill(&api, 1).await;
    for (method, path, status, kind) in [
        (
            "GET",
            "/_tasks/local:1",
            404,
            "resource_not_found_exception",
        ),
        (
            "GET",
            "/_tasks/other:1",
            404,
            "resource_not_found_exception",
        ),
        (
            "POST",
            "/_tasks/local:1/_cancel",
            404,
            "resource_not_found_exception",
        ),
        ("GET", "/_tasks/1", 400, "illegal_argument_exception"),
        ("GET", "/_tasks/local:x", 400, "illegal_argument_exception"),
        (
            "GET",
            "/_tasks?group_by=parents",
            400,
            "illegal_argument_exception",
        ),
        ("GET", "/_tasks?nodes=a", 400, "illegal_argument_exception"),
        ("GET", "/_tasks?actions=", 400, "illegal_argument_exception"),
        ("POST", "/_tasks/_cancel", 400, "illegal_argument_exception"),
        ("GET", "/_cat/tasks", 400, "illegal_argument_exception"),
        (
            "POST",
            "/_reindex?wait_for_completion=false&wait_for_completion=true",
            400,
            "illegal_argument_exception",
        ),
        // Other requests have no result to wait for.
        (
            "POST",
            "/items/_search?wait_for_completion=false",
            400,
            "illegal_argument_exception",
        ),
    ] {
        let (got, reply) = call(&api, method, path, "").await;
        assert_eq!(
            (got, reply["error"]["type"].as_str()),
            (status, Some(kind)),
            "{method} {path} {reply}"
        );
    }
    for (method, path) in [
        ("GET", "/_tasks"),
        ("GET", "/_tasks/local:1"),
        ("GET", "/_cat/tasks?format=json"),
        ("POST", "/_tasks/_cancel?actions=*"),
        ("POST", "/items/_update_by_query?wait_for_completion=false"),
    ] {
        let mut scoped = request(method, path, "");
        scoped.extensions_mut().insert(ScopedGrant);
        assert_eq!(send(&api, scoped).await.0, 403, "{method} {path}");
    }
}

#[tokio::test]
async fn tables_of_recovery_stores_and_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("backups")).unwrap();
    let places = BackupPlaces {
        root: Some(dir.path().join("backups")),
        s3: None,
    };
    let api = backup_app(&dir.path().join("data"), &places, false).unwrap();
    fill(&api, 3).await;
    call(&api, "PUT", "/items/_alias/live", "").await;
    let get = async |path: &str| call(&api, "GET", path, "").await;
    let shard =
        json!({"id":0,"stage":"DONE","primary":true,"target":{"id":"local","name":"RustSearch"}});
    let all = json!({"items":{"shards":[shard]}});
    for path in [
        "/_recovery",
        "/items/_recovery?active_only=false",
        "/live/_recovery",
    ] {
        assert_eq!(get(path).await, (200, all.clone()), "{path}");
    }
    assert_eq!(get("/_recovery?active_only=true").await, (200, json!({})));
    assert_eq!(
        get("/_cat/recovery/items?format=json").await.1,
        json!([{"index":"items","shard":"0","stage":"done","target_node":"RustSearch"}])
    );
    assert_eq!(
        get("/items/_shard_stores").await,
        (200, json!({"indices":{}}))
    );
    for path in [
        "/none/_recovery",
        "/none/_shard_stores",
        "/_cat/recovery/none?format=json",
    ] {
        assert_eq!(get(path).await.0, 404, "{path}");
    }

    let whole = get("/_nodes/stats").await.1;
    let part = &whole["nodes"]["local"]["indices"];
    for path in [
        "/_nodes/_local/stats",
        "/_nodes/stats/indices",
        "/_nodes/local/stats/indices",
    ] {
        assert_eq!(
            &get(path).await.1["nodes"]["local"]["indices"],
            part,
            "{path}"
        );
    }
    assert_eq!(
        get("/_nodes/stats/indices/docs").await.1["nodes"]["local"]["indices"],
        json!({"docs":{"count":3,"deleted":0}})
    );
    for path in [
        "/_nodes/other/stats",
        "/_nodes/stats/jvm",
        "/_nodes/stats/indices/get",
    ] {
        assert_eq!(get(path).await.0, 400, "{path}");
    }

    assert_eq!(get("/_cat/repositories?format=json").await.1, json!([]));
    let repo = r#"{"type":"fs","settings":{"location":"daily"}}"#;
    assert_eq!(call(&api, "PUT", "/_snapshot/daily", repo).await.0, 200);
    let made = call(
        &api,
        "PUT",
        "/_snapshot/daily/one?wait_for_completion=true",
        "",
    )
    .await
    .1;
    assert_eq!(
        get("/_cat/repositories?format=json").await.1,
        json!([{"id":"daily","type":"fs"}])
    );
    let rows = get("/_cat/snapshots/daily?format=json&h=id,status,ste,sti,i,ss,fs,ts")
        .await
        .1;
    let start = made["snapshot"]["start_time_in_millis"].as_u64().unwrap() / 1000;
    let clock = &made["snapshot"]["start_time"].as_str().unwrap()[11..19];
    assert_eq!(
        rows,
        json!([{"id":"one","status":"SUCCESS","ste":start.to_string(),"sti":clock,"i":"1","ss":"1","fs":"0","ts":"1"}])
    );
    // Nothing runs now, and one index of a finished snapshot can be asked for.
    for path in ["/_snapshot/_status", "/_snapshot/daily/_status"] {
        assert_eq!(get(path).await, (200, json!({"snapshots":[]})), "{path}");
    }
    let one = get("/_snapshot/daily/one/items/_status").await.1;
    assert_eq!(
        one["snapshots"][0]["indices"]["items"]["shards_stats"]["done"],
        1
    );
    for path in [
        "/_snapshot/none/_status",
        "/_snapshot/daily/one/none/_status",
        "/_cat/snapshots/none?format=json",
    ] {
        assert_eq!(get(path).await.0, 404, "{path}");
    }
}
