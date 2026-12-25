#![cfg(unix)]
use std::{
    fs::{self, Permissions},
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::unix::fs::PermissionsExt,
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
fn point_in_time_is_bound_to_the_opening_admin() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("keys");
    let (reader, other, admin) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
    fs::write(
        &file,
        format!("{reader} read:catalog\n{other} admin\n{admin} admin\n"),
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
    let send = |method: &str, path: &str, key: &str, body: &str, status: u16| {
        let mut connection = TcpStream::connect(host).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(connection,"{method} {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        let mut response = String::new();
        connection.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "{method} {path} expected {status}, got {response}"
        );
        response.split_once("\r\n\r\n").unwrap().1.to_owned()
    };
    send("PUT", "/catalog/_doc/a", &admin, r#"{"n":1}"#, 201);
    let path = "/catalog/_search/point_in_time?keep_alive=30s";
    send("POST", path, &reader, "", 403);
    let response: serde_json::Value =
        serde_json::from_str(&send("POST", path, &admin, "", 200)).unwrap();
    let id = &response["pit_id"];
    let page = serde_json::json!({"pit":{"id":id},"sort":[{"n":"asc"},{"_id":"asc"}]}).to_string();
    let close = serde_json::json!({"pit_id":[id]}).to_string();
    for (key, code) in [(&reader, 403), (&other, 404)] {
        send("POST", "/_search", key, &page, code);
        send("DELETE", "/_search/point_in_time", key, &close, code);
    }
    send("POST", "/_search", &admin, &page, 200);
    // Everyone sees and closes only what they opened themselves.
    let all = "/_search/point_in_time/_all";
    let parse = |text: String| serde_json::from_str::<serde_json::Value>(&text).unwrap();
    let none = serde_json::json!({"pits":[]});
    for method in ["GET", "DELETE"] {
        send(method, all, &reader, "", 403);
        assert_eq!(parse(send(method, all, &other, "", 200)), none);
    }
    let pit = serde_json::json!({"pit_id":id,"creation_time":response["creation_time"],"keep_alive":30000});
    assert_eq!(
        parse(send("GET", all, &admin, "", 200)),
        serde_json::json!({"pits":[pit]})
    );
    send("POST", "/_search", &admin, &page, 200);
    send("DELETE", all, &admin, "{}", 400);
    send("DELETE", "/_search/point_in_time", &admin, &close, 200);
    assert_eq!(parse(send("GET", all, &admin, "", 200)), none);
    // A scroll is another kind of session.
    let mut open = Vec::new();
    for _ in 0..2 {
        let opened = parse(send("POST", path, &admin, "", 200));
        open.push(opened["pit_id"].as_str().unwrap().to_owned());
    }
    let closed = parse(send("DELETE", all, &admin, "", 200));
    let mut ids: Vec<_> = closed["pits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pit| {
            assert_eq!(pit["successful"], true);
            pit["pit_id"].as_str().unwrap().to_owned()
        })
        .collect();
    ids.sort();
    open.sort();
    assert_eq!(ids, open);
    for id in &open {
        let page =
            serde_json::json!({"pit":{"id":id},"sort":[{"n":"asc"},{"_id":"asc"}]}).to_string();
        send("POST", "/_search", &admin, &page, 404);
    }

    let start = "/catalog/_search?scroll=30s";
    let search = r#"{"sort":[{"n":"asc"},{"_id":"asc"}]}"#;
    send("POST", start, &reader, search, 403);
    send("GET", "/catalog/_search?scr%6Fll=30s", &reader, search, 403);
    let response: serde_json::Value =
        serde_json::from_str(&send("POST", start, &admin, search, 200)).unwrap();
    assert_eq!(parse(send("DELETE", all, &admin, "", 200)), none);
    let id = &response["_scroll_id"];
    let next = "/_search/scroll";
    let page = serde_json::json!({"scroll_id":id}).to_string();
    let close = serde_json::json!({"scroll_id":[id]}).to_string();
    for (key, code) in [(&reader, 403), (&other, 404)] {
        send("GET", next, key, &page, code);
        send("POST", next, key, &page, code);
        send("DELETE", next, key, &close, code);
    }
    let empty: serde_json::Value =
        serde_json::from_str(&send("GET", next, &admin, &page, 200)).unwrap();
    assert_eq!(empty["hits"]["hits"], serde_json::json!([]));
    let clear = serde_json::json!({"scroll_id":[empty["_scroll_id"]]}).to_string();
    send("DELETE", next, &admin, &clear, 200);
}
