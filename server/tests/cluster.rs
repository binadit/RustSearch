#![cfg(unix)]
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{app, cluster_app};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

struct Group {
    root: tempfile::TempDir,
    http: Vec<u16>,
    apps: Vec<Option<Router>>,
}

impl Group {
    fn data(&self, member: usize) -> PathBuf {
        self.root.path().join(format!("data-{member}"))
    }
    fn file(&self, member: usize) -> PathBuf {
        self.root.path().join(format!("member-{member}.json"))
    }

    fn new(size: usize) -> Self {
        // Reserve distinct loopback ports, then release them for the members.
        let sockets: Vec<_> = (0..2 * size)
            .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
            .collect();
        let ports: Vec<u16> = sockets
            .iter()
            .map(|socket| socket.local_addr().unwrap().port())
            .collect();
        drop(sockets);
        let members: Vec<_> = (0..size)
            .map(|i| {
                json!({"id":i+1,"peer":format!("127.0.0.1:{}",ports[2*i]),"http":format!("127.0.0.1:{}",ports[2*i+1])})
            })
            .collect();
        let group = Self {
            root: tempfile::tempdir().unwrap(),
            http: (0..size).map(|i| ports[2 * i + 1]).collect(),
            apps: (0..size).map(|_| None).collect(),
        };
        for member in 0..size {
            let config = json!({"group":"00112233445566778899aabbccddeeff","id":member+1,
                "secret":"a shared secret of at least thirty-two bytes","members":members});
            write_private(&group.file(member), &config.to_string());
        }
        group
    }

    fn start(&mut self, member: usize) {
        // The previous owner releases its peer port asynchronously.
        for attempt in 0.. {
            match cluster_app(&self.data(member), &self.file(member), None) {
                Ok(app) => {
                    self.apps[member] = Some(app);
                    return;
                }
                Err(error) if attempt == 100 => panic!("member {member}: {error}"),
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    fn api(&self, member: usize) -> &Router {
        self.apps[member].as_ref().unwrap()
    }

    async fn status(&self, member: usize) -> Value {
        call(self.api(member), "GET", "/_rustsearch/replication", "")
            .await
            .1
    }

    /// The one running member that leads, once every running member agrees.
    async fn leader(&self) -> usize {
        for _ in 0..200 {
            let mut leaders = Vec::new();
            let mut named = Vec::new();
            for member in (0..self.apps.len()).filter(|m| self.apps[*m].is_some()) {
                let status = self.status(member).await;
                if status["role"] == "leader" {
                    leaders.push(member);
                }
                named.push(status["leader"].clone());
            }
            if let [leader] = leaders[..] {
                let address = json!(format!("http://127.0.0.1:{}", self.http[leader]));
                if named.iter().all(|name| *name == address) {
                    return leader;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut seen = Vec::new();
        for member in (0..self.apps.len()).filter(|m| self.apps[*m].is_some()) {
            seen.push(self.status(member).await.to_string());
        }
        panic!("no stable leader: {seen:?}");
    }

    /// Wait until every running member applied what the leader committed.
    async fn settled(&self) {
        let leader = self.leader().await;
        for _ in 0..200 {
            let target = self.status(leader).await;
            let mut equal = target["applied"] == target["last"];
            for member in (0..self.apps.len()).filter(|m| self.apps[*m].is_some()) {
                equal &= self.status(member).await["applied"] == target["last"];
            }
            if equal {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("members did not converge");
    }
}

fn write_private(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

const MAPPING: &str =
    r#"{"mappings":{"properties":{"n":{"type":"long"},"label":{"type":"text"}}}}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_members_agree_and_survive_losing_the_leader() {
    let mut group = Group::new(3);
    for member in 0..3 {
        group.start(member);
    }
    let first = group.leader().await;
    let other = (first + 1) % 3;
    // Only the leader orders writes. Others name it without redirecting.
    let (status, refused) = call(group.api(other), "PUT", "/items", MAPPING).await;
    assert_eq!(status, 503);
    assert_eq!(refused["error"]["type"], "cluster_not_leader");
    let hint = format!("http://127.0.0.1:{}", group.http[first]);
    assert!(
        refused["error"]["reason"]
            .as_str()
            .unwrap()
            .ends_with(&hint)
    );
    let api = group.api(first);
    assert_eq!(call(api, "PUT", "/items", MAPPING).await.0, 200);
    assert_eq!(call(api, "PUT", "/items", MAPPING).await.0, 400);
    assert_eq!(
        call(api, "PUT", "/items/_doc/a", r#"{"n":1,"label":"one"}"#)
            .await
            .0,
        201
    );
    let bulk = concat!(
        "{\"index\":{\"_id\":\"a\"}}\n{\"n\":2,\"label\":\"two\"}\n",
        "{\"create\":{\"_id\":\"b\"}}\n{\"n\":3,\"label\":\"three\"}\n",
        "{\"index\":{\"_id\":\"bad\"}}\n{\"n\":\"text\"}\n",
        "{\"create\":{\"_id\":\"c\"}}\n{\"n\":4,\"label\":\"four\"}\n"
    );
    let (status, reply) = call(api, "POST", "/items/_bulk", bulk).await;
    assert_eq!(status, 200, "{reply}");
    let codes: Vec<_> = reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_object().unwrap().values().next().unwrap()["status"].clone())
        .collect();
    assert_eq!(codes, [json!(200), json!(201), json!(400), json!(201)]);
    let (status, a) = call(api, "GET", "/items/_doc/a", "").await;
    assert_eq!((status, &a["_version"]), (200, &json!(2)));
    let patch = format!(
        "/items/_update/b?if_seq_no={}&if_primary_term={}",
        reply["items"][1]["create"]["_seq_no"], reply["items"][1]["create"]["_primary_term"]
    );
    assert_eq!(
        call(api, "POST", &patch, r#"{"doc":{"label":"patched"}}"#)
            .await
            .0,
        200
    );
    assert_eq!(
        call(api, "POST", &patch, r#"{"doc":{"label":"stale"}}"#)
            .await
            .0,
        409
    );
    assert_eq!(call(api, "DELETE", "/items/_doc/c", "").await.0, 200);
    // What a group cannot order stays unavailable on every member.
    assert_eq!(call(api, "PUT", "/auto/_doc/1", r#"{"n":1}"#).await.0, 400);
    let alias = r#"{"actions":[{"add":{"index":"items","alias":"live"}}]}"#;
    assert_eq!(call(api, "POST", "/_aliases", alias).await.0, 400);
    let copy = r#"{"source":{"index":"items"},"dest":{"index":"copy"}}"#;
    assert_eq!(call(api, "POST", "/_reindex", copy).await.0, 400);
    assert_eq!(call(api, "PUT", "/scratch", MAPPING).await.0, 200);
    assert_eq!(call(api, "DELETE", "/scratch", "").await.0, 200);
    assert_eq!(call(api, "DELETE", "/scratch", "").await.0, 404);
    group.settled().await;
    // Every copy answers with the same documents and revision tokens.
    let expected = call(
        api,
        "POST",
        "/items/_mget",
        r#"{"ids":["a","b","c","bad"]}"#,
    )
    .await
    .1;
    assert_eq!(expected["docs"][1]["_source"]["label"], "patched");
    assert_eq!(expected["docs"][2]["found"], false);
    for member in 0..3 {
        let api = group.api(member);
        let got = call(
            api,
            "POST",
            "/items/_mget",
            r#"{"ids":["a","b","c","bad"]}"#,
        )
        .await
        .1;
        assert_eq!(got, expected, "member {member}");
        assert_eq!(call(api, "GET", "/items/_count", "").await.1["count"], 2);
        assert_eq!(call(api, "GET", "/scratch/_count", "").await.0, 404);
        let search = call(
            api,
            "POST",
            "/items/_search",
            r#"{"query":{"match":{"label":"patched"}}}"#,
        )
        .await
        .1;
        assert_eq!(search["hits"]["hits"][0]["_id"], "b");
    }
    // Lose the leader. The remaining majority elects another and continues.
    group.apps[first] = None;
    let second = group.leader().await;
    assert_ne!(second, first);
    let api = group.api(second);
    let (status, d) = call(api, "PUT", "/items/_doc/d", r#"{"n":5,"label":"after"}"#).await;
    assert_eq!(status, 201, "{d}");
    assert_eq!(
        call(api, "POST", &patch, r#"{"doc":{"label":"stale"}}"#)
            .await
            .0,
        409
    );
    // A member cannot leave its group or lose its log position silently.
    assert!(app(&group.data(first)).is_err());
    group.start(first);
    group.settled().await;
    for member in 0..3 {
        let api = group.api(member);
        assert_eq!(call(api, "GET", "/items/_count", "").await.1["count"], 3);
        let got = call(api, "GET", "/items/_doc/d", "").await.1;
        assert_eq!(got["_seq_no"], d["_seq_no"], "member {member}");
        assert_eq!(got["_primary_term"], d["_primary_term"]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuse_unsafe_configuration_and_foreign_directories() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("member.json");
    let data = root.path().join("data");
    let member = |id: u8, peer: &str, http: &str| json!({"id":id,"peer":peer,"http":http});
    let config = |group: &str, secret: &str, members: Vec<Value>| {
        json!({"group":group,"id":1,"secret":secret,"members":members}).to_string()
    };
    let group = "00112233445566778899aabbccddeeff";
    let secret = "a shared secret of at least thirty-two bytes";
    let one = vec![member(1, "127.0.0.1:1", "127.0.0.1:2")];
    let bad = [
        config(group, "short", one.clone()),
        config("00", secret, one.clone()),
        config(&"0".repeat(32), secret, one.clone()),
        config(group, secret, vec![member(2, "127.0.0.1:1", "127.0.0.1:2")]),
        config(group, secret, vec![member(1, "10.0.0.1:1", "127.0.0.1:2")]),
        config(group, secret, vec![member(1, "127.0.0.1:1", "127.0.0.1:1")]),
        config(
            group,
            secret,
            vec![
                member(1, "127.0.0.1:1", "127.0.0.1:2"),
                member(2, "127.0.0.1:3", "127.0.0.1:4"),
            ],
        ),
        "{}".into(),
    ];
    for text in bad {
        write_private(&file, &text);
        assert!(cluster_app(&data, &file, None).is_err(), "{text}");
        assert!(!data.join(".consensus").exists());
    }
    // A readable secret is refused before anything is created.
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let peer = socket.local_addr().unwrap().to_string();
    drop(socket);
    let good = config(group, secret, vec![member(1, &peer, "127.0.0.1:2")]);
    fs::write(&file, &good).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(cluster_app(&data, &file, None).is_err());
    // Existing indexes cannot join a group, because copies must start equal.
    let plain = app(&data).unwrap();
    assert_eq!(
        call(&plain, "PUT", "/items/_doc/a", r#"{"n":1}"#).await.0,
        201
    );
    drop(plain);
    write_private(&file, &good);
    assert!(cluster_app(&data, &file, None).is_err());
    // A single member is its own majority.
    let fresh = root.path().join("fresh");
    let api = cluster_app(&fresh, &file, None).unwrap();
    for _ in 0..100 {
        if call(&api, "GET", "/_rustsearch/replication", "").await.1["role"] == "leader" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(call(&api, "PUT", "/items", MAPPING).await.0, 200);
    assert_eq!(
        call(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#).await.0,
        201
    );
    drop(api);
    // The advertised address must be the one the process serves.
    assert!(cluster_app(&fresh, &file, Some("127.0.0.1:3".parse().unwrap())).is_err());
    // Another group or member ID cannot open this directory.
    let other = config(
        "ffeeddccbbaa99887766554433221100",
        secret,
        vec![member(1, &peer, "127.0.0.1:2")],
    );
    write_private(&file, &other);
    assert!(cluster_app(&fresh, &file, None).is_err());
    write_private(&file, &good);
    let mut reopened = None;
    for _ in 0..100 {
        reopened = cluster_app(&fresh, &file, None).ok();
        if reopened.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let api = reopened.expect("member reopens");
    assert_eq!(call(&api, "GET", "/items/_count", "").await.1["count"], 1);
}
