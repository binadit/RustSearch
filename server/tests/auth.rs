#![cfg(unix)]
use std::{
    fs::{self, Permissions},
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::unix::fs::{PermissionsExt, symlink},
    process::{Child, Command, Stdio},
    time::Duration,
};

fn cli(dir: &tempfile::TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rustsearch"));
    cmd.args(["--bind", "127.0.0.1:0", "--data"])
        .arg(dir.path().join("data"))
        .arg("--auth-file")
        .arg(dir.path().join("keys"));
    cmd
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn cli_enforces_bearer_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("keys");
    let (reader, writer, admin) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
    let physical = "d".repeat(64);
    let monitor = "f".repeat(64);
    fs::write(
        &file,
        format!(
            "{reader} read:events read:catalog read:orders\n{writer} write:events write:catalog read:other write:other\n{admin} admin\n{physical} read:events\n{monitor} monitor\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    let mut server = Server(cli(&dir).stdout(Stdio::piped()).spawn().unwrap());
    let mut greeting = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut greeting)
        .unwrap();
    let host = greeting
        .trim()
        .strip_prefix("RustSearch listening on http://")
        .unwrap();
    let send = |method: &str, path: &str, key: &str, headers: &str, body: &str, status: u16| {
        let auth = if key.is_empty() {
            String::new()
        } else {
            format!("Authorization: Bearer {key}\r\n")
        };
        let mut connection = TcpStream::connect(host).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(connection,"{method} {path} HTTP/1.1\r\nHost: {host}\r\n{auth}{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        let mut response = String::new();
        connection.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "{method} {path} expected {status}, got {response}"
        );
        for secret in [&reader, &writer, &admin, &physical, &monitor] {
            assert!(!response.contains(secret));
        }
    };
    for (method, path) in [
        ("POST", "/_rustsearch/streams/events/retention"),
        ("GET", "/_cat/aliases?format=json"),
        ("GET", "/_cat/aliases/events?format=json"),
        ("GET", "/_cat/templates?format=json"),
        ("GET", "/_cat/templates/events?format=json"),
        ("GET", "/_cat/count?format=json"),
        ("GET", "/_cat/count/events?format=json"),
        ("GET", "/_segments"),
        ("GET", "/events/_segments"),
        ("GET", "/_mapping"),
        ("GET", "/_mappings"),
        ("GET", "/_count"),
        ("POST", "/_count"),
        ("GET", "/_flush"),
        ("POST", "/_flush"),
        ("GET", "/events/_flush"),
        ("POST", "/events/_flush"),
        ("GET", "/_refresh"),
        ("POST", "/_refresh"),
        ("GET", "/_data_stream"),
        ("GET", "/_data_stream/_stats"),
        ("GET", "/_data_stream/events/_stats"),
        ("GET", "/_data_stream/events"),
        ("PUT", "/_data_stream/events"),
        ("DELETE", "/_data_stream/events"),
    ] {
        send(method, path, "", "", "", 401);
        send(method, path, &reader, "", "", 403);
        send(method, path, &writer, "", "", 403);
        send(method, path, &monitor, "", "", 403);
    }
    send(
        "PUT",
        "/_index_template/events",
        &admin,
        "",
        r#"{"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"},"rank":{"type":"long"}}}}}"#,
        200,
    );
    send("PUT", "/_data_stream/events", &admin, "", "", 200);
    send("GET", "/_segments", &admin, "", "", 200);
    send("GET", "/events/_segments", &admin, "", "", 200);
    for url in ["/_mapping", "/_mappings"] {
        send("GET", url, &admin, "", "", 200);
    }
    send("GET", "/events/_mappings", &reader, "", "", 200);
    send("GET", "/events/_mappings", &writer, "", "", 403);
    send("GET", "/other/_mappings", &reader, "", "", 403);
    send("GET", "/.ds-events-000001/_mappings", &reader, "", "", 403);
    send("GET", "/events/_settings", &reader, "", "", 200);
    send(
        "PUT",
        "/events/_mapping",
        &writer,
        "",
        r#"{"properties":{"x":{"type":"long"}}}"#,
        403,
    );
    send(
        "PUT",
        "/events/_mapping",
        &reader,
        "",
        r#"{"properties":{"x":{"type":"long"}}}"#,
        403,
    );
    send(
        "PUT",
        "/events/_mappings",
        &writer,
        "",
        r#"{"properties":{"x":{"type":"long"}}}"#,
        403,
    );
    // The grant for the stream covers the indexes behind it and no others.
    send("GET", "/events/_field_caps?fields=*", &reader, "", "", 200);
    send("POST", "/events/_field_caps?fields=*", &reader, "", "", 200);
    for path in [
        "/_field_caps?fields=*",
        "/events,other/_field_caps?fields=*",
    ] {
        send("GET", path, &reader, "", "", 403);
        send("POST", path, &reader, "", "", 403);
    }
    send("GET", "/_field_caps?fields=*", &admin, "", "", 200);
    send("GET", "/events/_field_caps?fields=*", &writer, "", "", 403);
    for method in ["GET", "POST"] {
        send(method, "/events/_validate/query", &reader, "", "", 200);
        send(method, "/events/_validate/query", &writer, "", "", 403);
        send(method, "/_validate/query", &reader, "", "", 403);
        send(method, "/_validate/query", &admin, "", "", 200);
    }
    send("GET", "/events/_settings", &writer, "", "", 403);
    send("GET", "/other/_settings", &reader, "", "", 403);
    send("GET", "/_count", &admin, "", "", 200);
    send("POST", "/_count", &admin, "", "{}", 200);
    #[cfg(unix)]
    for path in ["/_flush", "/events/_flush"] {
        send("GET", path, &admin, "", "", 200);
        send("POST", path, &admin, "", "", 200);
    }
    send("GET", "/_refresh", &admin, "", "", 200);
    send("POST", "/_refresh", &admin, "", "", 200);
    send("GET", "/_data_stream/_stats", &admin, "", "", 200);
    send(
        "POST",
        "/_rustsearch/streams/events/retention",
        &admin,
        "",
        r#"{"keep_for_days":30}"#,
        200,
    );
    send("GET", "/_data_stream/events/_stats", &admin, "", "", 200);
    for path in [
        "/_cat/aliases?format=json",
        "/_cat/aliases/events?format=json",
        "/_cat/count?format=json",
        "/_cat/count/events?format=json",
    ] {
        send("GET", path, &admin, "", "", 200);
        send(
            "GET",
            path,
            &admin,
            "Origin: http://example.invalid\r\n",
            "",
            403,
        );
    }
    let stamp = r#"{"@timestamp":"2026-03-19T13:45:00Z","rank":1}"#;
    send("PUT", "/events/_create/a", &reader, "", stamp, 403);
    send("PUT", "/events/_create/a", &writer, "", stamp, 201);
    send("POST", "/events/_search", &writer, "", "{}", 403);
    send("POST", "/events/_search", &reader, "", "{}", 200);
    send("GET", "/.ds-events-000001/_mapping", &reader, "", "", 403);
    let guard = "x-rustsearch-physical-read: v1\r\n";
    for key in [&admin, &reader, &physical] {
        send("POST", "/events/_count", key, guard, "{}", 403);
    }
    send("POST", "/events/_count", &physical, "", "{}", 200);
    let sort = r#"{"sort":[{"rank":"asc"},{"_id":"asc"},{"_index":"asc"}]}"#;
    send("POST", "/events/_search", &reader, "", sort, 200);
    send("POST", "/events/_search", &writer, "", sort, 403);
    send("POST", "/events,other/_search", &reader, "", sort, 403);
    send("POST", "/events,/_search", &admin, "", sort, 400);
    send("POST", "/.ds-events-000001/_search", &reader, "", sort, 403);
    for key in [&reader, &writer] {
        send("POST", "/events/_rollover?dry_run=true", key, "", "{}", 403);
    }
    send(
        "POST",
        "/events/_rollover?dry_run=true",
        &admin,
        "",
        "{}",
        200,
    );
    send("DELETE", "/_data_stream/events", &admin, "", "", 200);
    send("GET", "/_stats/docs", &reader, "", "", 403);
    let preview = "/_index_template/_simulate_index/catalog";
    send("POST", preview, "", "", "", 401);
    send("POST", preview, &reader, "", "", 403);
    send("POST", preview, &writer, "", "", 403);
    send("POST", preview, &admin, "", "", 200);
    for path in ["/", "/healthz", "/catalog", "/catalog/_search"] {
        send("GET", path, "", "", "", 401);
    }
    send("GET", "/healthz", &"e".repeat(64), "", "", 401);
    send(
        "GET",
        "/healthz",
        &admin,
        &format!("Authorization: Bearer {admin}\r\n"),
        "",
        401,
    );
    send("GET", "/healthz", &admin, "", "", 200);
    for method in ["GET", "POST"] {
        send(method, "/_analyze", "", "", "{}", 401);
        send(method, "/_analyze", &admin, "", r#"{"text":"ok"}"#, 200);
    }
    for token in [&reader, &writer] {
        for method in ["PUT", "POST"] {
            send(method, "/_bulk", token, "", "{}", 403);
        }
        for route in ["/_mget", "/_msearch", "/_analyze"] {
            for method in ["GET", "POST"] {
                send(method, route, token, "", "{}", 403);
            }
        }
    }
    send(
        "PUT",
        "/catalog/_doc/1?%70ipeline=clean",
        &writer,
        "",
        "{}",
        403,
    );
    send(
        "POST",
        "/catalog/_bulk?%70ipeline=clean",
        &writer,
        "Content-Type: application/x-ndjson\r\n",
        "",
        403,
    );
    send("GET", "/_ingest/pipeline/clean", &writer, "", "", 403);
    send("GET", "/_search/pipeline/clean", &reader, "", "", 403);
    send(
        "GET",
        "/catalog/_search?%73earch_pipeline=clean",
        &reader,
        "",
        "",
        403,
    );
    send("GET", "/", &reader, "", "", 403);
    send("GET", "/other", &reader, "", "", 403);
    send("GET", "/other", &writer, "", "", 404);
    send("PUT", "/catalog", &writer, "", "{}", 403);
    send("PUT", "/catalog/_doc/1", &reader, "", "{}", 403);
    send(
        "PUT",
        "/catalog/_doc/1",
        &writer,
        "",
        r#"{"name":"shoe"}"#,
        201,
    );
    send("GET", "/catalog/_doc/1", &writer, "", "", 403);
    send("GET", "/catalog/_doc/1", &reader, "", "", 200);
    send(
        "PUT",
        "/peer",
        &admin,
        "",
        r#"{"mappings":{"properties":{"name":{"type":"text"}}}}"#,
        200,
    );
    send(
        "POST",
        "/_aliases",
        &admin,
        "",
        r#"{"actions":[{"add":{"alias":"orders","indices":["catalog","peer"],"is_write_index":false}}]}"#,
        200,
    );
    send("GET", "/peer/_count", &reader, "", "", 403);
    send("GET", "/orders/_count", &reader, "", "", 200);
    send("GET", "/orders/_count", &reader, guard, "", 403);
    send("GET", "/orders/_count", &writer, "", "", 403);
    send("PUT", "/orders/_doc/id", &admin, "", "{}", 400);
    send(
        "POST",
        "/_aliases",
        &admin,
        "",
        r#"{"actions":[{"remove":{"alias":"orders","indices":["catalog","peer"]}}]}"#,
        200,
    );
    send("DELETE", "/peer", &admin, "", "", 200);
    send("GET", "/%6fther/_search", &reader, "", "", 403);
    send("GET", "/catalog%2Fother/_search", &reader, "", "", 403);
    send("POST", "/catalog/_bulk", &reader, "", "", 403);
    send(
        "POST",
        "/catalog/_search",
        &reader,
        "Origin: http://example.invalid\r\n",
        "{}",
        403,
    );
    send(
        "POST",
        "/catalog/_search",
        &reader,
        &format!("Origin: http://{host}\r\n"),
        "{}",
        200,
    );
    send(
        "POST",
        "/catalog/_update/_search",
        &writer,
        &format!("Origin: http://{host}\r\n"),
        "{}",
        403,
    );
    for asset in ["/_dashboard", "/_dashboard/app.css", "/_dashboard/app.js"] {
        for method in ["GET", "HEAD"] {
            for key in ["", &admin, &reader, &writer] {
                send(method, asset, key, "", "", 200);
            }
            send(method, asset, &monitor, "", "", 403);
        }
        send(
            "GET",
            asset,
            &monitor,
            &format!("Authorization: Bearer {admin}\r\n"),
            "",
            401,
        );
    }
    let report = "/_rustsearch/admission";
    for method in ["GET", "HEAD"] {
        send(
            method,
            report,
            &monitor,
            &format!("Origin: http://{host}\r\n"),
            "",
            200,
        );
        send(
            method,
            report,
            &monitor,
            "Origin: http://example.invalid\r\n",
            "",
            403,
        );
        send(
            method,
            report,
            &monitor,
            "x-rustsearch-physical-read: v1\r\n",
            "",
            403,
        );
        send(
            method,
            report,
            &monitor,
            &format!("Authorization: Bearer {admin}\r\n"),
            "",
            401,
        );
    }
    for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
        send(method, report, &monitor, "", "", 403);
    }
    for path in [
        "/",
        "/healthz",
        "/catalog",
        "/catalog/_search",
        "/catalog/_doc/1",
        "/catalog/_source/1",
        "/catalog/_mapping",
        "/catalog/_count",
        "/catalog/_analyze",
        "/catalog/_stats/docs",
        "/_search",
        "/_search/scroll",
        "/_mget",
        "/_analyze",
        "/_aliases",
        "/_nodes/_local",
        "/_rustsearch/%61dmission",
        "/_rustsearch/admission/",
    ] {
        send("GET", path, &monitor, "", "", 403);
        send("HEAD", path, &monitor, "", "", 403);
    }
    for (method, path) in [
        ("POST", "/catalog/_search"),
        ("POST", "/catalog/_search/point_in_time"),
        ("POST", "/_bulk"),
        ("POST", "/_reindex"),
        ("POST", "/catalog/_doc"),
        ("PUT", "/catalog"),
        ("DELETE", "/catalog"),
        ("PUT", "/catalog/_doc/a"),
        ("DELETE", "/catalog/_doc/a"),
    ] {
        send(method, path, &monitor, "", "{}", 403);
    }
    for route in [
        "/_stats/docs",
        "/_template",
        "/_stats",
        "/_nodes/stats",
        "/_mapping/field/n",
        "/_search/point_in_time/_all",
        "/_cluster/stats",
        "/catalog/_stats",
        "/_search_shards",
        "/catalog/_search_shards",
        "/_cluster/health",
        "/_cluster/health/catalog",
        "/_cat/health?format=json",
        "/_cat/shards?format=json",
        "/_cat/nodes?format=json",
        "/_cat/cluster_manager?format=json",
        "/_cat/master?format=json",
        "/_cat/plugins?format=json",
        "/_cat/pending_tasks?format=json",
        "/_cluster/pending_tasks",
        "/_cluster/settings",
        "/_cat/shards/catalog?format=json",
        "/_cat/segments?format=json",
        "/_cat/segments/catalog?format=json",
        "/_nodes",
        "/_cat/indices?format=json",
        "/_cat/indices/catalog?format=json&h=i,dc",
        "/_rustsearch/replication",
    ] {
        send("GET", route, "", "", "", 401);
        send("GET", route, &reader, "", "", 403);
        send("GET", route, &monitor, "", "", 403);
        send("GET", route, &admin, "", "", 200);
    }
    for (method, path) in [
        ("POST", "/catalog/_doc"),
        ("POST", "/catalog/_create/x"),
        ("PUT", "/catalog/_create/y"),
    ] {
        send(method, path, &reader, "", "{}", 403);
        send(method, path, &writer, "", r#"{"name":"new"}"#, 201);
    }
    let judged = r#"{"requests":[{"id":"q","request":{"query":{"match_all":{}}},"ratings":[]}],"metric":{"recall":{}}}"#;
    for method in ["GET", "POST"] {
        send(method, "/catalog/_rank_eval", &reader, "", judged, 200);
        let terms = "/catalog/_termvectors/none?fields=x";
        send(method, terms, &reader, "", "", 200);
        send(method, terms, &writer, "", "", 403);
        let ids = r#"{"ids":["none"],"parameters":{"fields":["x"]}}"#;
        send(method, "/catalog/_mtermvectors", &reader, "", ids, 200);
        send(method, "/catalog/_mtermvectors", &writer, "", ids, 403);
        send(method, "/other/_mtermvectors", &reader, "", ids, 403);
        send(method, "/_mtermvectors", &reader, "", ids, 403);
        let astray = r#"{"docs":[{"_index":"other","_id":"none","fields":["x"]}]}"#;
        send(method, "/catalog/_mtermvectors", &reader, "", astray, 400);
        let foreign = "/other/_termvectors/none?fields=x";
        send(method, foreign, &reader, "", "", 403);
        send(method, "/catalog/_rank_eval", &writer, "", judged, 403);
        send(method, "/other/_rank_eval", &reader, "", judged, 403);
        let template = r#"{"source":"{}"}"#;
        let several = "{}\n{\"source\":\"{}\"}\n";
        for (route, body) in [
            ("_search/template", template),
            ("_msearch/template", several),
        ] {
            send(method, &format!("/catalog/{route}"), &reader, "", body, 200);
            send(method, &format!("/catalog/{route}"), &writer, "", body, 403);
            send(method, &format!("/other/{route}"), &reader, "", body, 403);
        }
        // Stored templates and rendering belong to the administrator.
        for route in ["/_render/template", "/_render/template/x", "/_scripts/x"] {
            send(method, route, &reader, "", template, 403);
        }
        send(method, "/_msearch/template", &reader, "", several, 403);
        let foreign = "{\"index\":\"other\"}\n{\"source\":\"{}\"}\n";
        send(
            method,
            "/catalog/_msearch/template",
            &reader,
            "",
            foreign,
            403,
        );
        send(method, "/catalog/_msearch", &reader, "", "{}\n{}\n", 200);
        send(method, "/catalog/_msearch", &writer, "", "{}\n{}\n", 403);
        send(
            method,
            "/catalog/_msearch",
            &reader,
            "",
            "{\"index\":\"other\"}\n{}\n",
            403,
        );
    }
    for route in ["/catalog/_alias/other", "/catalog/_aliases/other"] {
        for method in ["PUT", "POST", "DELETE"] {
            send(method, route, &reader, "", "", 403);
            send(method, route, &writer, "", "", 403);
            send(method, route, &admin, "", "", 200);
        }
    }
    let add = r#"{"actions":[{"add":{"index":"catalog","alias":"other"}}]}"#;
    send("POST", "/_aliases", &reader, "", add, 403);
    for (path, body) in [
        ("/_alias", r#"{"index":"catalog","alias":"other"}"#),
        ("/_alias/other", r#"{"index":"catalog"}"#),
        ("/_aliases/other", r#"{"index":"catalog"}"#),
        ("/catalog/_alias", r#"{"alias":"other"}"#),
        ("/catalog/_aliases", r#"{"alias":"other"}"#),
    ] {
        send("PUT", path, &reader, "", body, 403);
        send("PUT", path, &writer, "", body, 403);
    }
    send("POST", "/_aliases", &writer, "", add, 403);
    send("POST", "/_aliases", &admin, "", add, 200);
    let fields = "/catalog/_mapping/field/title%2Cprice";
    send("GET", fields, &reader, "", "", 200);
    send("GET", fields, &writer, "", "", 403);
    send("GET", fields, &admin, "", "", 200);
    send("GET", "/other/_mapping/field/name", &writer, "", "", 404);
    send("GET", "/other/_mapping/field/name", &reader, "", "", 403);
    send(
        "GET",
        "/%63atalog/_mapping/field/name",
        &reader,
        "",
        "",
        403,
    );
    send(
        "GET",
        "/catalog%2Cother/_mapping/field/name",
        &reader,
        "",
        "",
        403,
    );
    send("GET", "/catalog/_mapping/field/a/b", &reader, "", "", 403);
    send("GET", fields, &reader, guard, "", 403);
    for method in ["GET", "HEAD"] {
        send(method, "/catalog/_stats/docs", &reader, "", "", 200);
        send(method, "/other/_stats/docs", &reader, "", "", 403);
        send(method, "/other/_stats/docs", &writer, "", "", 200);
        send(method, "/catalog/_stats/docs", &writer, "", "", 403);
        send(method, "/_stats/docs", &writer, "", "", 403);
        send(method, "/%6fther/_stats/docs", &reader, "", "", 403);
    }
    for route in [
        "/_alias",
        "/_aliases",
        "/_alias/other",
        "/catalog/_alias",
        "/catalog/_alias/other",
    ] {
        send("GET", route, &reader, "", "", 403);
        send("HEAD", route, &writer, "", "", 403);
        send("GET", route, &admin, "", "", 200);
    }
    send("GET", "/other/_doc/1", &reader, "", "", 403);
    send("GET", "/other/_doc/1", &writer, "", "", 200);
    send("GET", "/catalog/_doc/1", &writer, "", "", 403);
    send(
        "POST",
        "/_aliases",
        &admin,
        "",
        r#"{"actions":[{"remove":{"index":"catalog","alias":"other"}}]}"#,
        200,
    );
    send(
        "POST",
        "/other/_rollover?dry_run=true",
        &writer,
        "",
        "{}",
        403,
    );
    send(
        "POST",
        "/other/_rollover/fresh?dry_run=true",
        &writer,
        "",
        "{}",
        403,
    );
    let add = r#"{"actions":[{"add":{"index":"catalog","alias":"other","is_write_index":true}}]}"#;
    send("POST", "/_aliases", &admin, "", add, 200);
    for (method, path, body) in [
        ("PUT", "/other/_doc/new", r#"{"name":"new"}"#),
        (
            "POST",
            "/other/_create/new?require_alias=true",
            r#"{"name":"new"}"#,
        ),
        ("POST", "/other/_update/1", r#"{"doc":{"name":"new"}}"#),
        ("DELETE", "/other/_doc/1", ""),
        ("POST", "/other/_bulk", "{\"delete\":{\"_id\":\"1\"}}\n"),
    ] {
        send(method, path, &writer, "", body, 403);
    }
    send(
        "PUT",
        "/other/_doc/new?require_alias=true",
        &admin,
        "",
        r#"{"name":"new"}"#,
        201,
    );
    send(
        "POST",
        "/_aliases",
        &admin,
        "",
        r#"{"actions":[{"remove":{"index":"catalog","alias":"other"}}]}"#,
        200,
    );
    send(
        "PUT",
        "/other/_doc/new?require_alias=true",
        &writer,
        "",
        r#"{"name":"new"}"#,
        404,
    );
    send("GET", "/other", &admin, "", "", 404);
    send("DELETE", "/catalog", &writer, "", "", 403);
    send("DELETE", "/catalog", &admin, "", "", 200);
}

#[test]
fn invalid_auth_configuration_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("keys");
    let token = "d".repeat(64);
    let check = || {
        let mut server = Server(
            cli(&dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        BufReader::new(server.0.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.is_empty());
        let mut err = String::new();
        server
            .0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        assert!(!server.0.wait().unwrap().success());
        assert!(!err.contains(&token));
        assert!(err.contains("auth file"));
    };
    check();
    fs::write(&file, format!("{token} admin")).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
    check();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    for bad in [
        String::new(),
        "weak admin".to_owned(),
        format!("{token} read:*"),
        format!("{token} source:items:one:label read:items"),
        format!("{token} read:items source:items:one:label"),
        format!("{token} source:items:*:label"),
        format!("{token} source:items:one:label,label"),
        format!("{token} admin\n{token} read:catalog"),
        format!("{token} admin write:x"),
        format!("{token} monitor monitor"),
        format!("{token} monitor admin"),
        format!("{token} admin monitor"),
        format!("{token} monitor read:catalog"),
        format!("{token} write:catalog monitor"),
        format!("{token} monitor:catalog"),
        format!("{token} monitor\n{token} admin"),
        format!("{token} write:a%2fb"),
    ] {
        fs::write(&file, bad).unwrap();
        check();
    }
    fs::rename(&file, dir.path().join("real")).unwrap();
    fs::write(dir.path().join("real"), format!("{token} admin")).unwrap();
    symlink("real", &file).unwrap();
    check();
}

#[test]
fn replication_modes_exclude_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let output = cli(&dir)
        .arg("--publish")
        .arg(dir.path().join("publish"))
        .arg("--follow")
        .arg(dir.path().join("follow"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--publish and --follow"));
}

#[test]
fn version_matches_cargo() {
    let output = Command::new(env!("CARGO_BIN_EXE_rustsearch"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        format!("rustsearch {}", env!("CARGO_PKG_VERSION"))
    );
}
