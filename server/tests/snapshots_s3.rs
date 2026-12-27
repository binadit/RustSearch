//! Snapshots in a bucket, against a store inside this process.
#![cfg(unix)]
// The ring provider, as in the server.
#![allow(deprecated)]
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use rustsearch_server::{BackupPlaces, backup_app};
use serde_json::{Value, json};
use std::{fs, sync::Arc};
use tower::ServiceExt;

#[path = "support/s3.rs"]
mod fake;
use fake::{Fault, Store};

async fn call(app: &Router, method: &str, path: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 24).await.unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains(fake::SECRET) && !text.contains(fake::KEY));
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn ok(app: &Router, method: &str, path: &str, body: &str) -> Value {
    let (status, value) = call(app, method, path, body).await;
    assert!(status.is_success(), "{method} {path}: {status} {value}");
    value
}

async fn refused(app: &Router, method: &str, path: &str, body: &str, status: u16, kind: &str) {
    let (got, value) = call(app, method, path, body).await;
    assert_eq!(
        (got.as_u16(), value["error"]["type"].as_str()),
        (status, Some(kind)),
        "{method} {path} {body}: {value}"
    );
}

const REPO: &str = r#"{"type":"s3","settings":{"bucket":"backups","base_path":"daily"}}"#;
const BACK: &str = r#"{"rename_pattern":"(.+)","rename_replacement":"$1-back"}"#;

struct Place {
    dir: tempfile::TempDir,
    store: Store,
}

impl Place {
    fn new() -> Self {
        let (dir, store) = (tempfile::tempdir().unwrap(), Store::start(None));
        store.file(dir.path(), "s3.json", None);
        Self { dir, store }
    }
    fn server(&self, data: &str) -> Router {
        let places = BackupPlaces {
            root: None,
            s3: Some(self.dir.path().join("s3.json")),
        };
        backup_app(&self.dir.path().join(data), &places, false).unwrap()
    }
    fn stored(&self) -> usize {
        let keys = self.store.keys();
        keys.iter().filter(|key| key.contains("/files/")).count()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_server_gets_everything_back_with_reading_rights() {
    let place = Place::new();
    let app = place.server("one");
    for id in 0..5 {
        let doc = json!({"name":format!("lamp {id}"),"stock":id}).to_string();
        ok(&app, "PUT", &format!("/items/_doc/{id}"), &doc).await;
    }
    ok(&app, "DELETE", "/items/_doc/4", "").await;
    ok(&app, "PUT", "/items/_doc/0", r#"{"name":"new","stock":9}"#).await;
    ok(&app, "PUT", "/_snapshot/far", REPO).await;
    let shown = ok(&app, "GET", "/_snapshot/far", "").await;
    assert_eq!(
        shown,
        json!({"far": serde_json::from_str::<Value>(REPO).unwrap()})
    );
    let table = ok(&app, "GET", "/_cat/repositories?format=json", "").await;
    assert_eq!(table, json!([{"id":"far","type":"s3"}]));
    let path = "/_snapshot/far/one?wait_for_completion=true";
    let made = ok(&app, "PUT", path, "").await;
    assert_eq!(made["snapshot"]["state"], "SUCCESS");
    let before = ok(&app, "GET", "/items/_doc/0", "").await;
    // Everything lies below the prefix.
    let keys = place.store.keys();
    assert!(
        keys.iter().all(|key| key.starts_with("servers/one/daily/")),
        "{keys:?}"
    );
    // The first server is lost, with its disk.
    drop(app);
    fs::remove_dir_all(place.dir.path().join("one")).unwrap();
    place.store.state.lock().unwrap().read_only = true;
    let app = place.server("two");
    ok(&app, "PUT", "/_snapshot/any", REPO).await;
    ok(&app, "POST", "/_snapshot/any/one/_restore", "").await;
    assert_eq!(ok(&app, "GET", "/items/_doc/0", "").await, before);
    assert_eq!(ok(&app, "GET", "/items/_count", "").await["count"], 4);
    // Reading rights do not make a snapshot, and the answer says why.
    let (status, reply) = call(&app, "PUT", "/_snapshot/any/two", "").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let reason = reply["error"]["reason"].as_str().unwrap();
    assert!(reason.contains("403 AccessDenied"), "{reason}");
    // The registration and the restored index survive a restart.
    drop(app);
    let app = place.server("two");
    assert_eq!(ok(&app, "GET", "/items/_doc/0", "").await, before);
    let listed = ok(&app, "GET", "/_snapshot/any/_all", "").await;
    assert_eq!(listed["snapshots"][0]["snapshot"], "one");
}

#[tokio::test(flavor = "multi_thread")]
async fn later_snapshots_send_only_what_is_new() {
    let place = Place::new();
    let app = place.server("data");
    ok(&app, "PUT", "/_snapshot/far", REPO).await;
    for index in ["still", "busy"] {
        ok(&app, "PUT", &format!("/{index}/_doc/1"), r#"{"n":1}"#).await;
    }
    ok(&app, "PUT", "/_snapshot/far/one", "").await;
    let first = place.stored();
    assert!(first > 3, "the list must take several pages");
    let sent = place.store.sent("PUT /backups/servers/one/daily/files/");
    ok(&app, "PUT", "/_snapshot/far/same", "").await;
    assert_eq!(
        place.store.sent("PUT /backups/servers/one/daily/files/"),
        sent
    );
    let status = ok(&app, "GET", "/_snapshot/far/same/_status", "").await;
    let stats = &status["snapshots"][0]["stats"];
    assert_eq!(stats["incremental"]["file_count"], 0);
    assert!(stats["total"]["size_in_bytes"].as_u64() > Some(0));
    ok(&app, "PUT", "/busy/_doc/2", r#"{"n":2}"#).await;
    ok(&app, "PUT", "/_snapshot/far/two", "").await;
    assert!(place.stored() > first);
    let body = r#"{"indices":"still"}"#;
    ok(&app, "PUT", "/_snapshot/far/two/_clone/part", body).await;
    let taken = "invalid_snapshot_name_exception";
    refused(&app, "PUT", "/_snapshot/far/two", "", 400, taken).await;
    // Files that another snapshot needs stay.
    for name in ["one", "same", "part"] {
        ok(&app, "DELETE", &format!("/_snapshot/far/{name}"), "").await;
    }
    let missing = "snapshot_missing_exception";
    refused(&app, "DELETE", "/_snapshot/far/one", "", 404, missing).await;
    ok(&app, "POST", "/_snapshot/far/_verify", "").await;
    ok(&app, "POST", "/_snapshot/far/two/_restore", BACK).await;
    let count = ok(&app, "GET", "/busy-back/_count", "").await;
    assert_eq!(count["count"], 2);
    ok(&app, "DELETE", "/_snapshot/far/two", "").await;
    assert_eq!(
        place.store.keys(),
        ["lock", "rustsearch-repository"].map(|name| format!("servers/one/daily/{name}.json"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_snapshot_does_not_exist_and_can_be_repeated() {
    let place = Place::new();
    let app = place.server("data");
    ok(&app, "PUT", "/_snapshot/far", REPO).await;
    ok(&app, "PUT", "/items/_doc/1", r#"{"n":1}"#).await;
    // The store refuses halfway.
    let denied = Fault::Status(403, "AccessDenied");
    place.store.fail("PUT", "/files/", 2, 1, denied);
    let kind = "repository_exception";
    refused(&app, "PUT", "/_snapshot/far/one", "", 500, kind).await;
    assert_eq!(place.stored(), 2);
    let none = ok(&app, "GET", "/_snapshot/far/_all", "").await;
    assert_eq!(none["snapshots"], json!([]));
    assert_eq!(
        ok(&app, "GET", "/_snapshot/_status", "").await["snapshots"],
        json!([])
    );
    // The next attempt goes on with what arrived. The answer to its last
    // request gets lost, which must not look like a taken name.
    place.store.fail("PUT", "/snapshots/", 0, 1, Fault::After);
    ok(&app, "PUT", "/_snapshot/far/one", "").await;
    let status = ok(&app, "GET", "/_snapshot/far/one/_status", "").await;
    let stats = &status["snapshots"][0]["stats"];
    let files = |kind: &str| stats[kind]["file_count"].as_u64().unwrap();
    assert_eq!(files("incremental") + 2, files("total"));
    // The lost request could still arrive, so the lock has to go stale.
    let kind = "concurrent_snapshot_execution_exception";
    refused(&app, "POST", "/_snapshot/far/_cleanup", "", 503, kind).await;
    place.store.state.lock().unwrap().ahead = 601;
    // Left behind by a snapshot that never came.
    let orphan = format!("servers/one/daily/files/{}", "a".repeat(64));
    let object = fake::Object {
        body: b"lost".to_vec(),
        etag: "\"x\"".into(),
        modified: 0,
    };
    let state = place.store.state.clone();
    state.lock().unwrap().objects.insert(orphan, object);
    let swept = ok(&app, "POST", "/_snapshot/far/_cleanup", "").await;
    assert_eq!(
        swept["results"],
        json!({"deleted_bytes":4,"deleted_blobs":1})
    );
    // A restore that is cut off for good publishes nothing.
    let kind = "repository_exception";
    place.store.fail("GET", "/files/", 1, 1, denied);
    refused(&app, "POST", "/_snapshot/far/one/_restore", BACK, 500, kind).await;
    assert_eq!(call(&app, "GET", "/items-back", "").await.0, 404);
    // One that only stumbles succeeds.
    place.store.fail("GET", "/files/", 0, 2, Fault::Half);
    ok(&app, "POST", "/_snapshot/far/one/_restore", BACK).await;
    assert_eq!(place.store.heal(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_object_is_never_restored() {
    let place = Place::new();
    let app = place.server("data");
    ok(&app, "PUT", "/_snapshot/far", REPO).await;
    ok(&app, "PUT", "/items/_doc/1", r#"{"text":"first"}"#).await;
    ok(&app, "PUT", "/_snapshot/far/one", "").await;
    let state = place.store.state.clone();
    let key = place
        .store
        .keys()
        .into_iter()
        .find(|key| key.contains("/files/"))
        .unwrap();
    let flip = |key: &str| state.lock().unwrap().objects.get_mut(key).unwrap().body[0] ^= 1;
    let kind = "repository_exception";
    let restore = "/_snapshot/far/one/_restore";
    flip(&key);
    refused(&app, "POST", restore, BACK, 500, kind).await;
    flip(&key);
    let good = state.lock().unwrap().objects.remove(&key).unwrap();
    refused(&app, "POST", restore, BACK, 500, kind).await;
    state.lock().unwrap().objects.insert(key, good);
    let manifest = "servers/one/daily/snapshots/one.json";
    flip(manifest);
    refused(&app, "POST", restore, BACK, 500, kind).await;
    // Without a readable description nothing is known to be unused.
    let before = place.stored();
    refused(&app, "POST", "/_snapshot/far/_cleanup", "", 500, kind).await;
    assert_eq!(place.stored(), before);
    flip(manifest);
    ok(&app, "POST", restore, BACK).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_place_of_the_operator_is_used() {
    let place = Place::new();
    let app = place.server("data");
    let bad = "illegal_argument_exception";
    for settings in [
        r#"{"bucket":"backups"}"#,
        r#"{"base_path":"daily"}"#,
        r#"{"bucket":"backups","base_path":"../x"}"#,
        r#"{"bucket":"backups","base_path":"a/b"}"#,
        r#"{"bucket":"backups","base_path":"daily","endpoint":"http://127.0.0.1"}"#,
        r#"{"location":"daily"}"#,
    ] {
        let body = format!(r#"{{"type":"s3","settings":{settings}}}"#);
        refused(&app, "PUT", "/_snapshot/far", &body, 400, bad).await;
    }
    let kind = "repository_exception";
    let other = r#"{"type":"s3","settings":{"bucket":"other","base_path":"daily"}}"#;
    refused(&app, "PUT", "/_snapshot/far", other, 400, kind).await;
    // A directory needs its own permission.
    let disk = r#"{"type":"fs","settings":{"location":"daily"}}"#;
    refused(&app, "PUT", "/_snapshot/far", disk, 400, kind).await;
    assert_eq!(place.store.sent(""), 0);
    // Objects of somebody else are left alone.
    let object = fake::Object {
        body: b"cat".to_vec(),
        etag: "\"x\"".into(),
        modified: 0,
    };
    let state = place.store.state.clone();
    let photo = "servers/one/daily/cat.jpg".to_owned();
    state.lock().unwrap().objects.insert(photo.clone(), object);
    refused(&app, "PUT", "/_snapshot/far", REPO, 400, kind).await;
    assert_eq!(place.store.keys(), [photo]);
    // New keys in the file count from the next request on.
    state.lock().unwrap().objects.clear();
    ok(&app, "PUT", "/_snapshot/far", REPO).await;
    let path = place.dir.path().join("s3.json");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace(fake::SECRET, "wrong")).unwrap();
    refused(&app, "GET", "/_snapshot/far/_all", "", 500, kind).await;
    fs::write(&path, text).unwrap();
    ok(&app, "GET", "/_snapshot/far/_all", "").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn https_needs_a_certificate_of_the_named_authority() {
    use tokio_rustls::rustls::{
        ServerConfig,
        crypto::ring::default_provider,
        pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    };
    let dir = tempfile::tempdir().unwrap();
    let authority = |name: &str| {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let cert = params.self_signed(&key).unwrap();
        fs::write(dir.path().join(name), cert.pem()).unwrap();
        rcgen::Issuer::new(params, key)
    };
    let issuer = authority("ca.pem");
    authority("other.pem");
    let key = rcgen::KeyPair::generate().unwrap();
    let params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
    let cert = params.signed_by(&key, &issuer).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
    let store = Store::start(Some(Arc::new(config)));
    let server = |data: &str, ca: &str| {
        let places = BackupPlaces {
            root: None,
            s3: Some(store.file(dir.path(), &format!("{data}.json"), Some(ca))),
        };
        backup_app(&dir.path().join(data), &places, false).unwrap()
    };
    let app = server("one", "other.pem");
    let (status, reply) = call(&app, "PUT", "/_snapshot/far", REPO).await;
    assert_eq!(status, 500);
    let reason = reply["error"]["reason"].as_str().unwrap();
    assert!(reason.contains("certificate is not trusted"), "{reason}");
    assert_eq!(store.sent(""), 0);
    let app = server("two", "ca.pem");
    ok(&app, "PUT", "/items/_doc/1", r#"{"n":1}"#).await;
    ok(&app, "PUT", "/_snapshot/far", REPO).await;
    ok(&app, "PUT", "/_snapshot/far/one", "").await;
    ok(&app, "POST", "/_snapshot/far/one/_restore", BACK).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leader_stores_the_indexes_of_its_group() {
    use std::{net::TcpListener, os::unix::fs::PermissionsExt, time::Duration};
    let place = Place::new();
    let free = || TcpListener::bind("127.0.0.1:0").unwrap();
    let ports = [free(), free()].map(|listener| listener.local_addr().unwrap());
    let group = json!({"group":"ab".repeat(16),"id":1,"secret":"s".repeat(32),
        "members":[{"id":1,"peer":ports[0],"http":ports[1]}]});
    let file = place.dir.path().join("group.json");
    fs::write(&file, group.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let places = BackupPlaces {
        root: None,
        s3: Some(place.dir.path().join("s3.json")),
    };
    let data = place.dir.path().join("member");
    let member = rustsearch_server::backup_cluster_app(&data, &file, None, false, &places).unwrap();
    let mut tries = 0;
    let mapping = r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#;
    while !call(&member, "PUT", "/items", mapping).await.0.is_success() {
        tries += 1;
        assert!(tries < 100, "no leader");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    ok(&member, "PUT", "/items/_doc/1", r#"{"n":1}"#).await;
    ok(&member, "PUT", "/_snapshot/far", REPO).await;
    ok(&member, "PUT", "/_snapshot/far/one", "").await;
    let alone = place.server("alone");
    ok(&alone, "PUT", "/_snapshot/far", REPO).await;
    ok(&alone, "POST", "/_snapshot/far/one/_restore", "").await;
    assert_eq!(ok(&alone, "GET", "/items/_count", "").await["count"], 1);
}

/// The program itself, with keys from its environment.
#[test]
fn the_program_takes_its_keys_from_the_environment() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpStream,
        process::{Command, Stdio},
    };
    let place = Place::new();
    let path = place.dir.path().join("s3.json");
    let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for name in ["access_key_id", "secret_access_key"] {
        file.as_object_mut().unwrap().remove(name);
    }
    fs::write(&path, file.to_string()).unwrap();
    let start = |more: &[&str], secret: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rustsearch"));
        command
            .args(["--bind", "127.0.0.1:0", "--data"])
            .arg(place.dir.path().join("data"))
            .arg("--backup-s3")
            .arg(&path)
            .args(more)
            .env_remove("AWS_SESSION_TOKEN")
            .env_remove("AWS_SECRET_ACCESS_KEY")
            .env("AWS_ACCESS_KEY_ID", fake::KEY)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(secret) = secret {
            command.env("AWS_SECRET_ACCESS_KEY", secret);
        }
        command.spawn().unwrap()
    };
    for (more, secret) in [
        (&[][..], None),
        (&["--failover"], Some(fake::SECRET)),
        (&["--follow", "feed"], Some(fake::SECRET)),
    ] {
        let out = start(more, secret).wait_with_output().unwrap();
        assert!(!out.status.success(), "{more:?}");
        assert!(!String::from_utf8_lossy(&out.stderr).contains(fake::SECRET));
    }
    let mut child = start(&[], Some(fake::SECRET));
    let mut line = String::new();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut line).unwrap();
    let address = line.trim().rsplit('/').next().unwrap().to_owned();
    let send = |method: &str, path: &str, body: &str| {
        let mut stream = TcpStream::connect(&address).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    };
    let replies = [
        send("PUT", "/items/_doc/1", r#"{"n":1}"#),
        send("PUT", "/_snapshot/far", REPO),
        send("PUT", "/_snapshot/far/one?wait_for_completion=true", ""),
        send("POST", "/_snapshot/far/one/_restore", BACK),
        send("GET", "/items-back/_doc/1", ""),
    ];
    child.kill().unwrap();
    let mut errors = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut errors)
        .unwrap();
    child.wait().unwrap();
    for reply in &replies {
        assert!(reply.starts_with("HTTP/1.1 20"), "{reply}");
        assert!(!reply.contains(fake::SECRET) && !reply.contains(fake::KEY));
    }
    assert!(replies[4].contains(r#""n":1"#));
    assert_eq!(errors, "");
}

/// A store that takes connections and never answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_store_does_not_stop_document_writes() {
    let place = Place::new();
    let app = place.server("data");
    ok(&app, "PUT", "/_snapshot/far", REPO).await;
    // Hold the state, so that every answer waits.
    let state = place.store.state.clone();
    let (sender, stop) = std::sync::mpsc::channel::<()>();
    let (ready, held) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _held = state.lock().unwrap();
        ready.send(()).unwrap();
        let _ = stop.recv();
    });
    held.recv().unwrap();
    let mut waiting = Vec::new();
    for _ in 0..20 {
        let app = app.clone();
        let task = async move { call(&app, "GET", "/_snapshot/far/_all", "").await.0 };
        waiting.push(tokio::spawn(task));
    }
    // Four wait for the store, and the others are refused at once.
    for _ in 0..200 {
        if waiting.iter().filter(|task| task.is_finished()).count() == 16 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    ok(&app, "PUT", "/items/_doc/1", r#"{"n":1}"#).await;
    ok(&app, "GET", "/_cat/repositories?format=json", "").await;
    drop(sender);
    holder.join().unwrap();
    let mut answers = Vec::new();
    for task in waiting {
        answers.push(task.await.unwrap().as_u16());
    }
    answers.sort_unstable();
    assert_eq!(answers[..4], [200; 4]);
    assert_eq!(answers[4..], [429; 16]);
}
