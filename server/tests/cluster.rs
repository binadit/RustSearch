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
    sync::{Mutex, MutexGuard, PoisonError},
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

/// One group at a time. Elections run on short timers, and several groups
/// on a busy machine take the lead from each other's members. A write then
/// gets the 503 that the contract allows and these tests do not expect.
static TURN: Mutex<()> = Mutex::new(());

struct Group {
    // Fields drop in this order: members stop before their directories go.
    apps: Vec<Option<Router>>,
    http: Vec<u16>,
    root: tempfile::TempDir,
    _turn: MutexGuard<'static, ()>,
}

impl Group {
    fn data(&self, member: usize) -> PathBuf {
        self.root.path().join(format!("data-{member}"))
    }
    fn file(&self, member: usize) -> PathBuf {
        self.root.path().join(format!("member-{member}.json"))
    }

    fn new(size: usize, retain: u64) -> Self {
        Self::with(size, retain, false)
    }

    /// With `tls` every member gets a certificate of one new authority.
    fn with(size: usize, retain: u64, tls: bool) -> Self {
        // A failed test must not fail the ones after it.
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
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
            _turn: turn,
        };
        let authority = tls.then(Authority::new);
        for member in 0..size {
            let mut config = json!({"group":GROUP,"id":member+1,
                "secret":"a shared secret of at least thirty-two bytes","members":members,"retain":retain});
            if let Some(authority) = &authority {
                config["tls"] = authority.issue(group.root.path(), member + 1, GROUP);
            }
            write_private(&group.file(member), &config.to_string());
        }
        group
    }

    /// Reserve addresses and a cluster file for a member that joins later.
    /// Returns its slot and the member as the leader must be told.
    fn joiner(&mut self, id: u8, seeds: &[usize]) -> (usize, Value) {
        let sockets: Vec<_> = (0..2)
            .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
            .collect();
        let ports: Vec<u16> = sockets
            .iter()
            .map(|socket| socket.local_addr().unwrap().port())
            .collect();
        drop(sockets);
        let own = json!({"id":id,"peer":format!("127.0.0.1:{}",ports[0]),"http":format!("127.0.0.1:{}",ports[1])});
        let mut members = vec![own.clone()];
        for seed in seeds {
            let file: Value = serde_json::from_slice(&fs::read(self.file(*seed)).unwrap()).unwrap();
            let known = file["members"].as_array().unwrap();
            members.push(
                known
                    .iter()
                    .find(|m| m["id"] == json!(seed + 1))
                    .unwrap()
                    .clone(),
            );
        }
        let slot = self.apps.len();
        self.http.push(ports[1]);
        self.apps.push(None);
        let config = json!({"group":"00112233445566778899aabbccddeeff","id":id,"join":true,
            "secret":"a shared secret of at least thirty-two bytes","members":members});
        write_private(&self.file(slot), &config.to_string());
        (slot, own)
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

    /// Write through whoever leads. A busy machine can move the lead
    /// between two requests. Its answer says that nothing was applied, so
    /// the new leader may be asked. Any other answer is returned.
    async fn write(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        for _ in 0..50 {
            let reply = call(self.api(self.leader().await), method, path, body).await;
            let kind = reply.1["error"]["type"].as_str().unwrap_or_default();
            if reply.0 != 503 || !["cluster_not_leader", "cluster_write_pending"].contains(&kind) {
                return reply;
            }
            eprintln!("asking again after {kind}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no leader accepted {method} {path}");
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

    /// Wait until every running member recorded the identity of every member.
    async fn seated(&self) {
        for _ in 0..200 {
            let mut all = true;
            for member in (0..self.apps.len()).filter(|m| self.apps[*m].is_some()) {
                let status = self.status(member).await;
                all &= status["members"]
                    .as_array()
                    .is_some_and(|members| members.iter().all(|m| m["seated"] == true));
            }
            if all {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("members were not seated");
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

const GROUP: &str = "00112233445566778899aabbccddeeff";

struct Authority(rcgen::Issuer<'static, rcgen::KeyPair>, String);

impl Authority {
    fn new() -> Self {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let pem = params.self_signed(&key).unwrap().pem();
        Self(rcgen::Issuer::new(params, key), pem)
    }

    /// Write files for one member and return its `tls` setting.
    fn issue(&self, dir: &Path, id: usize, group: &str) -> Value {
        let key = rcgen::KeyPair::generate().unwrap();
        let params =
            rcgen::CertificateParams::new(vec![format!("member-{id}.group-{group}")]).unwrap();
        let cert = params.signed_by(&key, &self.0).unwrap();
        fs::write(dir.join(format!("{id}.crt")), cert.pem()).unwrap();
        fs::write(dir.join(format!("{id}.ca")), &self.1).unwrap();
        write_private(&dir.join(format!("{id}.key")), &key.serialize_pem());
        json!({"cert":format!("{id}.crt"),"key":format!("{id}.key"),"ca":format!("{id}.ca")})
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
    let mut group = Group::new(3, 4096);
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
    // A long merge would hold up the log of a member.
    for path in ["/_forcemerge", "/items/_forcemerge", "/_flush"] {
        assert_eq!(call(api, "POST", path, "").await.0, 400, "{path}");
    }
    // A point in time belongs to the member that opened it.
    let open = "/items/_search/point_in_time?keep_alive=60s";
    let (status, view) = call(api, "POST", open, "").await;
    assert_eq!(status, 200, "{view}");
    let id = &view["pit_id"];
    let page = json!({"pit":{"id":id},"sort":[{"n":"asc"},{"_id":"asc"}]}).to_string();
    let (status, before) = call(api, "POST", "/_search", &page).await;
    assert_eq!(status, 200, "{before}");
    assert_eq!(
        call(api, "PUT", "/items/_doc/later", r#"{"n":1}"#).await.0,
        201
    );
    assert_eq!(call(api, "DELETE", "/items/_doc/later", "").await.0, 200);
    let after = call(api, "POST", "/_search", &page).await.1;
    assert_eq!(after["hits"], before["hits"]);
    let close = json!({"pit_id":[id]}).to_string();
    let point = "/_search/point_in_time";
    assert_eq!(call(api, "DELETE", point, &close).await.0, 200);
    assert_eq!(call(api, "POST", "/_search", &page).await.0, 404);
    let scroll = r#"{"sort":[{"n":"asc"},{"_id":"asc"}]}"#;
    let path = "/items/_search?scroll=30s";
    assert_eq!(call(api, "POST", path, scroll).await.0, 400);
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

/// A member with TLS starts only on files every other member would accept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuse_tls_files_that_do_not_prove_this_member() {
    let group = Group::with(1, 4, true);
    let root = group.root.path();
    let start = |tls: &Value| {
        let mut config: Value = serde_json::from_slice(&fs::read(group.file(0)).unwrap()).unwrap();
        config["tls"] = tls.clone();
        let file = root.join("other.json");
        write_private(&file, &config.to_string());
        cluster_app(&root.join("other"), &file, None).map(drop)
    };
    let authority = Authority::new();
    let own = authority.issue(root, 1, GROUP);
    let second = authority.issue(root, 2, GROUP);
    let foreign = Authority::new().issue(root, 3, GROUP);
    let mix = |key: &str, from: &Value| {
        let mut tls = own.clone();
        tls[key] = from[key].clone();
        tls
    };
    let mut bad = vec![
        ("another member", second.clone()),
        ("another key", mix("key", &second)),
        ("another authority", mix("ca", &foreign)),
        ("a missing file", mix("cert", &json!({"cert":"absent.crt"}))),
        (
            "a key as certificate",
            mix("cert", &json!({"cert":"1.key"})),
        ),
        ("a certificate as key", mix("key", &json!({"key":"1.crt"}))),
        ("no authority", json!({"cert":"1.crt","key":"1.key"})),
    ];
    fs::copy(root.join("1.key"), root.join("open.key")).unwrap();
    fs::set_permissions(root.join("open.key"), fs::Permissions::from_mode(0o640)).unwrap();
    bad.push(("a readable key", mix("key", &json!({"key":"open.key"}))));
    for (name, tls) in &bad {
        assert!(start(tls).is_err(), "{name}");
        assert!(!root.join("other").join(".consensus").exists(), "{name}");
    }
    let elsewhere = authority.issue(root, 1, "ffeeddccbbaa99887766554433221100");
    assert!(start(&elsewhere).is_err(), "another group");
    assert!(start(&authority.issue(root, 1, GROUP)).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_behind_the_retained_log_adopts_the_leaders_state() {
    adopt(Group::new(3, 4)).await;
}

/// The same faults with every connection, state transfers included, on TLS.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_with_tls_replicates_and_transfers_state() {
    adopt(Group::with(3, 4, true)).await;
}

async fn adopt(mut group: Group) {
    for member in 0..3 {
        group.start(member);
    }
    let lead = group.leader().await;
    let api = group.api(lead);
    assert_eq!(call(api, "PUT", "/items", MAPPING).await.0, 200);
    assert_eq!(call(api, "PUT", "/doomed", MAPPING).await.0, 200);
    for n in 0..4 {
        let body = format!(r#"{{"n":{n},"label":"early"}}"#);
        assert_eq!(
            call(api, "PUT", &format!("/items/_doc/early-{n}"), &body)
                .await
                .0,
            201
        );
        assert_eq!(
            call(api, "PUT", &format!("/doomed/_doc/{n}"), &body)
                .await
                .0,
            201
        );
    }
    group.settled().await;
    let behind = (lead + 1) % 3;
    group.apps[behind] = None;
    // Far more than the retained window, across three indexes.
    let lead = group.leader().await;
    let api = group.api(lead);
    let gone = call(api, "DELETE", "/doomed", "").await;
    assert_eq!(gone.0, 200, "{} {}", gone.1, group.status(lead).await);
    assert_eq!(call(api, "PUT", "/late", MAPPING).await.0, 200);
    for n in 0..12 {
        let body = format!(r#"{{"n":{n},"label":"late"}}"#);
        assert_eq!(
            call(api, "PUT", &format!("/items/_doc/late-{n}"), &body)
                .await
                .0,
            201
        );
        assert_eq!(
            call(api, "PUT", &format!("/late/_doc/{n}"), &body).await.0,
            201
        );
    }
    assert_eq!(
        call(
            api,
            "PUT",
            "/items/_doc/early-0",
            r#"{"n":100,"label":"again"}"#
        )
        .await
        .0,
        200
    );
    assert_eq!(call(api, "DELETE", "/items/_doc/early-1", "").await.0, 200);
    assert_eq!(call(api, "DELETE", "/items/_doc/late-3", "").await.0, 200);
    group.settled().await;
    let status = group.status(lead).await;
    assert!(status["base"].as_u64().unwrap() > 20, "{status}");
    assert!(status["last"].as_u64().unwrap() - status["base"].as_u64().unwrap() < 8);
    group.start(behind);
    group.settled().await;
    let status = group.status(behind).await;
    assert_eq!(status["adopted"], 1, "{status}");
    // Two documents did not change while it was away.
    assert_eq!(status["reused"], 2, "{status}");
    assert_eq!(group.status(lead).await["adopted"], 0);
    let ids: Vec<String> = (0..4)
        .map(|n| format!("early-{n}"))
        .chain((0..12).map(|n| format!("late-{n}")))
        .collect();
    let ask = json!({"ids": ids}).to_string();
    let compare = |group: &Group| {
        let ask = ask.clone();
        let apis: Vec<Router> = (0..3).map(|m| group.api(m).clone()).collect();
        async move {
            let expected = call(&apis[0], "POST", "/items/_mget", &ask).await.1;
            for (member, api) in apis.iter().enumerate() {
                assert_eq!(
                    call(api, "POST", "/items/_mget", &ask).await.1,
                    expected,
                    "member {member}"
                );
                assert_eq!(call(api, "GET", "/doomed/_count", "").await.0, 404);
                assert_eq!(call(api, "GET", "/late/_count", "").await.1["count"], 12);
                let found = call(
                    api,
                    "POST",
                    "/items/_search",
                    r#"{"query":{"match":{"label":"again"}}}"#,
                )
                .await
                .1;
                assert_eq!(found["hits"]["hits"][0]["_id"], "early-0");
            }
            expected
        }
    };
    let docs = compare(&group).await;
    assert_eq!(docs["docs"][0]["_version"], 2);
    assert_eq!(docs["docs"][1]["found"], false);
    assert_eq!(
        docs["docs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["found"] == true)
            .count(),
        14
    );
    // The adopted copy leads: a revision read from it guards the next
    // write, and a deleted ID continues its version.
    let other = (0..3).find(|m| *m != behind && *m != lead).unwrap();
    group.apps[lead] = None;
    group.apps[other] = None;
    group.start(other);
    let mut now = group.leader().await;
    for _ in 0..20 {
        if now == behind {
            break;
        }
        group.apps[now] = None;
        group.start(now);
        now = group.leader().await;
    }
    assert_eq!(now, behind, "the adopting member never led");
    // A new leader first confirms the entries it inherited.
    group.settled().await;
    let api = group.api(behind);
    let token = &docs["docs"][0];
    let guarded = format!(
        "/items/_update/early-0?if_seq_no={}&if_primary_term={}",
        token["_seq_no"], token["_primary_term"]
    );
    assert_eq!(
        call(api, "POST", &guarded, r#"{"doc":{"n":101}}"#).await.0,
        200
    );
    assert_eq!(
        call(api, "POST", &guarded, r#"{"doc":{"n":102}}"#).await.0,
        409
    );
    let (status, revived) = call(
        api,
        "PUT",
        "/items/_doc/early-1",
        r#"{"n":7,"label":"back"}"#,
    )
    .await;
    assert_eq!((status, &revived["_version"]), (201, &json!(3)));
    group.start(lead);
    group.settled().await;
    compare(&group).await;
    // Nothing of the installation is left behind, and it survives a restart.
    for entry in fs::read_dir(group.data(behind)).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(
            [
                "index-items",
                "index-late",
                ".cluster-identity",
                ".cluster-members",
                ".consensus",
                ".cluster-applied"
            ]
            .contains(&name.as_str())
                || !name.starts_with(".cluster-")
                    && !name.starts_with(".installing-")
                    && !name.starts_with(".snapshot-")
                    && !name.starts_with("index-"),
            "{name}"
        );
    }
    group.apps[behind] = None;
    group.start(behind);
    group.settled().await;
    compare(&group).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_member_is_replaced_by_a_new_one_that_votes() {
    let mut group = Group::new(3, 4096);
    for member in 0..3 {
        group.start(member);
    }
    assert_eq!(group.write("PUT", "/items", MAPPING).await.0, 200);
    for n in 0..12 {
        let body = json!({"n": n, "label": "before"}).to_string();
        let path = format!("/items/_doc/d{n}");
        let reply = group.write("PUT", &path, &body).await;
        assert_eq!(reply.0, 201, "{}", reply.1);
    }
    let reply = group.write("DELETE", "/items/_doc/d3", "").await;
    assert_eq!(reply.0, 200, "{}", reply.1);
    group.settled().await;
    let lead = group.leader().await;
    let status = group.status(lead).await;
    assert_eq!(status["members"].as_array().unwrap().len(), 3);
    assert_eq!(status["voter"], true);
    // One member is lost for good, with its directory.
    let lost = (0..3).find(|member| *member != lead).unwrap();
    let kept = (0..3)
        .find(|member| *member != lead && *member != lost)
        .unwrap();
    group.apps[lost] = None;
    let members = "/_rustsearch/cluster/members";
    let change = |body: Value| body.to_string();
    let (slot, own) = group.joiner(4, &[lead, kept]);
    // Only the leader changes members, one at a time, with a fresh identity.
    let refused = call(
        group.api(kept),
        "POST",
        members,
        &change(json!({"remove": lost + 1})),
    )
    .await;
    assert_eq!(
        (refused.0, &refused.1["error"]["type"]),
        (503, &json!("cluster_not_leader"))
    );
    let mut reused = own.clone();
    reused["id"] = json!(lost + 1);
    let spent = reused.clone();
    for body in [
        json!({"remove": lead + 1}),
        json!({"remove": 9}),
        json!({"remove": 0}),
        json!({"add": reused}),
        json!({"add": {"id": 4, "peer": own["peer"], "http": own["peer"]}}),
        json!({"add": {"id": 4, "peer": "192.0.2.1:9300", "http": own["http"]}}),
        json!({"add": own, "remove": lost + 1}),
        json!({"replace": 3}),
        json!([]),
    ] {
        let reply = call(group.api(lead), "POST", members, &change(body.clone())).await;
        assert_eq!(reply.0, 400, "{body} {}", reply.1);
    }
    let removed = call(
        group.api(lead),
        "POST",
        members,
        &change(json!({"remove": lost + 1})),
    )
    .await;
    assert_eq!(removed, (200, json!({"acknowledged": true})));
    assert_eq!(
        group.status(lead).await["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // The identity of the removed member is spent.
    let spent = call(
        group.api(lead),
        "POST",
        members,
        &change(json!({"add": spent})),
    )
    .await;
    assert_eq!(spent.0, 400, "{}", spent.1);
    // Two of two still commit while the replacement is prepared.
    let body = json!({"n": 100, "label": "between"}).to_string();
    assert_eq!(
        call(group.api(lead), "PUT", "/items/_doc/between", &body)
            .await
            .0,
        201
    );
    let added = call(
        group.api(lead),
        "POST",
        members,
        &change(json!({"add": own})),
    )
    .await;
    assert_eq!(added, (200, json!({"acknowledged": true})));
    // An identity is used once. The same member cannot be added again.
    let again = call(
        group.api(lead),
        "POST",
        members,
        &change(json!({"add": own})),
    )
    .await;
    assert_eq!(again.0, 400);
    // The new member starts with nothing and adopts the group's state.
    group.start(slot);
    group.settled().await;
    let new = group.status(slot).await;
    assert_eq!(
        (&new["voter"], &new["adopted"], &new["member"]),
        (&json!(true), &json!(1), &json!(4))
    );
    let ids: Vec<_> = new["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].clone())
        .collect();
    let mut expected = vec![json!(lead + 1), json!(kept + 1), json!(4)];
    expected.sort_by_key(|id| id.as_u64());
    assert_eq!(ids, expected);
    for id in ["d0", "d11", "between"] {
        let path = format!("/items/_doc/{id}");
        let (theirs, ours) = (
            call(group.api(lead), "GET", &path, "").await,
            call(group.api(slot), "GET", &path, "").await,
        );
        assert_eq!(theirs.0, 200);
        assert_eq!(theirs, ours, "{id}");
    }
    assert_eq!(
        call(group.api(slot), "GET", "/items/_doc/d3", "").await.0,
        404
    );
    assert_eq!(
        call(group.api(slot), "GET", "/items/_count", "").await.1["count"],
        12
    );
    // It is a full voter: without the old leader, it and the remaining
    // founder elect a leader and commit a write.
    group.apps[lead] = None;
    let next = group.leader().await;
    assert!(next == kept || next == slot);
    let body = json!({"n": 200, "label": "after"}).to_string();
    assert_eq!(
        call(group.api(next), "PUT", "/items/_doc/after", &body)
            .await
            .0,
        201
    );
    group.settled().await;
    // What it learned survives a restart of the new member.
    group.apps[slot] = None;
    tokio::time::sleep(Duration::from_millis(300)).await;
    group.start(slot);
    group.start(lead);
    group.settled().await;
    let lead = group.leader().await;
    for member in [kept, slot] {
        assert_eq!(
            call(group.api(member), "GET", "/items/_count", "").await.1["count"],
            13
        );
        assert_eq!(
            group.status(member).await["members"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }
    // The lost member comes back after all, with its old directory. It was
    // removed, so it cannot vote, lead or disturb the group.
    let term = group.status(lead).await["term"].clone();
    group.start(lost);
    tokio::time::sleep(Duration::from_secs(4)).await;
    let after = group.status(lead).await;
    assert_eq!((&after["role"], &after["term"]), (&json!("leader"), &term));
    let stale = group.status(lost).await;
    assert_eq!(stale["role"], "member");
    let body = json!({"n": 300, "label": "stale"}).to_string();
    assert_eq!(
        call(group.api(lost), "PUT", "/items/_doc/stale", &body)
            .await
            .0,
        503
    );
    assert_eq!(
        call(group.api(lead), "PUT", "/items/_doc/last", &body)
            .await
            .0,
        201
    );
    // An identity stays spent after its member is gone, also when it was
    // the highest one.
    let (_, extra) = group.joiner(5, &[lead, kept]);
    for (body, expected) in [
        (json!({"add": extra}), 200),
        (json!({"remove": 5}), 200),
        (json!({"add": extra}), 400),
    ] {
        let reply = call(group.api(lead), "POST", members, &body.to_string()).await;
        assert_eq!(reply.0, expected, "{body} {}", reply.1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_that_lost_its_directory_cannot_return_as_itself() {
    // A short log, so that a member that is far behind is offered the state.
    let mut group = Group::new(3, 4);
    for member in 0..3 {
        group.start(member);
    }
    let lead = group.leader().await;
    assert_eq!(call(group.api(lead), "PUT", "/items", MAPPING).await.0, 200);
    group.seated().await;
    group.settled().await;
    let behind = (0..3).find(|member| *member != lead).unwrap();
    let lost = (0..3)
        .find(|member| *member != lead && *member != behind)
        .unwrap();
    // One write is acknowledged by the leader and the member that is lost
    // afterwards. The third member never saw it.
    group.apps[behind] = None;
    let body = json!({"n": 1, "label": "acknowledged"}).to_string();
    assert_eq!(
        call(group.api(lead), "PUT", "/items/_doc/kept", &body)
            .await
            .0,
        201
    );
    group.settled().await;
    group.apps[lost] = None;
    group.apps[lead] = None;
    tokio::time::sleep(Duration::from_millis(300)).await;
    fs::remove_dir_all(group.data(lost)).unwrap();
    // It returns with its old file on an empty directory. It forgot its
    // vote and its log. Together with the member that is behind it would
    // form a majority that lacks the acknowledged write.
    group.start(behind);
    group.start(lost);
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_ne!(group.status(behind).await["role"], "leader");
        assert_ne!(group.status(lost).await["role"], "leader");
    }
    assert_eq!(group.status(behind).await["rejected"], json!([lost + 1]));
    let body = json!({"n": 2, "label": "refused"}).to_string();
    assert_eq!(
        call(group.api(behind), "PUT", "/items/_doc/other", &body)
            .await
            .0,
        503
    );
    assert_eq!(
        call(group.api(behind), "GET", "/items/_doc/kept", "")
            .await
            .0,
        404
    );
    // With the old leader back, the two members that kept their state form
    // the majority and the write is still there.
    group.apps[lost] = None;
    group.start(lead);
    let next = group.leader().await;
    group.settled().await;
    for member in [lead, behind] {
        assert_eq!(
            call(group.api(member), "GET", "/items/_doc/kept", "")
                .await
                .0,
            200
        );
    }
    // Asking to join under the old identity does not help either. The
    // group hands its state only to the process it recorded.
    tokio::time::sleep(Duration::from_millis(300)).await;
    fs::remove_dir_all(group.data(lost)).unwrap();
    let mut file: Value = serde_json::from_slice(&fs::read(group.file(lost)).unwrap()).unwrap();
    file["join"] = json!(true);
    write_private(&group.file(lost), &file.to_string());
    group.start(lost);
    for n in 0..24 {
        let body = json!({"n": n, "label": "later"}).to_string();
        let path = format!("/items/_doc/later-{n}");
        assert_eq!(call(group.api(next), "PUT", &path, &body).await.0, 201);
    }
    assert!(group.status(next).await["base"].as_u64().unwrap() > 0);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let stale = group.status(lost).await;
    assert_eq!(
        (&stale["applied"], &stale["voter"], &stale["adopted"]),
        (&json!(0), &json!(false), &json!(0))
    );
    assert_eq!(group.status(next).await["rejected"], json!([lost + 1]));
    assert_eq!(
        call(group.api(lost), "GET", "/items/_doc/kept", "").await.0,
        404
    );
    // The way back is a removal and a new identity.
    group.apps[lost] = None;
    let members = "/_rustsearch/cluster/members";
    let removed = call(
        group.api(next),
        "POST",
        members,
        &json!({"remove": lost + 1}).to_string(),
    )
    .await;
    assert_eq!(removed.0, 200, "{}", removed.1);
    assert_eq!(group.status(next).await["rejected"], json!([]));
    let (slot, own) = group.joiner(4, &[lead, behind]);
    let added = call(
        group.api(next),
        "POST",
        members,
        &json!({"add": own}).to_string(),
    )
    .await;
    assert_eq!(added.0, 200, "{}", added.1);
    group.start(slot);
    group.settled().await;
    group.seated().await;
    assert_eq!(
        call(group.api(slot), "GET", "/items/_doc/kept", "").await.0,
        200
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_by_query_removes_the_same_documents_on_every_member() {
    let mut group = Group::new(3, 4096);
    for member in 0..3 {
        group.start(member);
    }
    let lead = group.leader().await;
    assert_eq!(call(group.api(lead), "PUT", "/items", MAPPING).await.0, 200);
    let mut lines = String::new();
    for n in 0..40 {
        lines += &format!("{{\"index\":{{\"_id\":\"d{n}\"}}}}\n");
        lines += &json!({"n": n, "label": if n % 3 == 0 { "third" } else { "plain" }}).to_string();
        lines.push('\n');
    }
    let loaded = call(group.api(lead), "POST", "/items/_bulk", &lines).await;
    assert_eq!((loaded.0, &loaded.1["errors"]), (200, &json!(false)));
    group.settled().await;
    let body = json!({"query": {"range": {"n": {"gte": 10, "lt": 30}}}}).to_string();
    let path = "/items/_delete_by_query?scroll_size=7";
    // Only the leader deletes.
    let other = (0..3).find(|member| *member != lead).unwrap();
    let refused = call(group.api(other), "POST", path, &body).await;
    assert_eq!(
        (refused.0, &refused.1["error"]["type"]),
        (503, &json!("cluster_not_leader"))
    );
    let swept = call(group.api(lead), "POST", path, &body).await;
    assert_eq!(swept.0, 200, "{}", swept.1);
    assert_eq!(
        (&swept.1["total"], &swept.1["deleted"], &swept.1["batches"]),
        (&json!(20), &json!(20), &json!(3))
    );
    group.settled().await;
    for member in 0..3 {
        let api = group.api(member);
        assert_eq!(call(api, "GET", "/items/_count", "").await.1["count"], 20);
        for (id, status) in [("d9", 200), ("d10", 404), ("d29", 404), ("d30", 200)] {
            let path = format!("/items/_doc/{id}");
            assert_eq!(call(api, "GET", &path, "").await.0, status, "{member} {id}");
        }
    }
    // An increment by query is computed once and stored on every member.
    let raise = json!({"query": {"range": {"n": {"lt": 10}}},
        "script": {"source": "ctx._source.n += params.delta", "params": {"delta": 100}}})
    .to_string();
    let path = "/items/_update_by_query?scroll_size=4";
    let refused = call(group.api(other), "POST", path, &raise).await;
    assert_eq!(
        (refused.0, &refused.1["error"]["type"]),
        (503, &json!("cluster_not_leader"))
    );
    let raised = call(group.api(lead), "POST", path, &raise).await;
    assert_eq!(raised.0, 200, "{}", raised.1);
    assert_eq!(
        (&raised.1["updated"], &raised.1["batches"]),
        (&json!(10), &json!(3))
    );
    group.settled().await;
    let before = call(group.api(lead), "GET", "/items/_doc/d9", "").await.1;
    assert_eq!(
        (&before["_source"]["n"], &before["_version"]),
        (&json!(109), &json!(2))
    );
    for member in 0..3 {
        let stored = call(group.api(member), "GET", "/items/_doc/d9", "").await.1;
        assert_eq!(stored, before, "member {member}");
    }
    // A deleted ID continues its version on the next leader as well.
    group.apps[lead] = None;
    let next = group.leader().await;
    let again = call(
        group.api(next),
        "PUT",
        "/items/_doc/d10",
        r#"{"n":10,"label":"back"}"#,
    )
    .await;
    assert_eq!((again.0, &again.1["_version"]), (201, &json!(3)));
    let none = call(
        group.api(next),
        "POST",
        "/items/_delete_by_query",
        r#"{"query":{"term":{"n":999}}}"#,
    )
    .await;
    assert_eq!((none.0, &none.1["deleted"]), (200, &json!(0)));
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The leader that heard a member confirm entries tells the operator when
/// that member comes back from an older copy of its directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_directory_put_back_from_an_older_copy_is_reported() {
    let mut group = Group::new(3, 4096);
    for member in 0..3 {
        group.start(member);
    }
    let lead = group.leader().await;
    assert_eq!(call(group.api(lead), "PUT", "/items", MAPPING).await.0, 200);
    group.settled().await;
    let restored = (0..3).find(|member| *member != lead).unwrap();
    let id = json!([restored + 1]);
    group.apps[restored] = None;
    let old = group.root.path().join("old-copy");
    copy_tree(&group.data(restored), &old);
    group.start(restored);
    group.settled().await;
    for n in 0..5 {
        let path = format!("/items/_doc/{n}");
        let reply = call(group.api(lead), "PUT", &path, r#"{"n":1}"#).await;
        assert_eq!(reply.0, 201, "{}", reply.1);
    }
    group.settled().await;
    let status = "/_rustsearch/replication";
    let clean = call(group.api(lead), "GET", status, "").await.1;
    assert_eq!(
        (&clean["role"], &clean["rolled_back"]),
        (&json!("leader"), &json!([]))
    );
    group.apps[restored] = None;
    let current = group.root.path().join("current");
    fs::rename(group.data(restored), &current).unwrap();
    fs::rename(&old, group.data(restored)).unwrap();
    group.start(restored);
    let mut seen = Value::Null;
    for _ in 0..600 {
        seen = call(group.api(lead), "GET", status, "").await.1;
        if seen["rolled_back"] == id {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(seen["rolled_back"], id, "{seen}");
    // The other two still accept writes.
    let reply = call(group.api(lead), "PUT", "/items/_doc/after", r#"{"n":2}"#).await;
    assert_eq!(reply.0, 201, "{}", reply.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_updates_store_the_same_merged_documents_on_every_member() {
    let mut group = Group::new(3, 4096);
    for member in 0..3 {
        group.start(member);
    }
    let lead = group.leader().await;
    assert_eq!(call(group.api(lead), "PUT", "/items", MAPPING).await.0, 200);
    let mut lines = String::new();
    for n in 0..20 {
        lines += &format!("{{\"index\":{{\"_id\":\"d{n}\"}}}}\n");
        lines += &json!({"n": n, "label": "old"}).to_string();
        lines.push('\n');
    }
    let loaded = call(group.api(lead), "POST", "/items/_bulk", &lines).await;
    assert_eq!((loaded.0, &loaded.1["errors"]), (200, &json!(false)));
    // Merge every second document, create ten more and miss one.
    let mut lines = String::new();
    for n in (0..40).step_by(2) {
        lines += &format!("{{\"update\":{{\"_id\":\"d{n}\"}}}}\n");
        lines += &json!({"doc": {"label": "new"}, "upsert": {"n": n, "label": "made"}}).to_string();
        lines.push('\n');
    }
    lines += "{\"update\":{\"_id\":\"absent\"}}\n{\"doc\":{\"n\":1}}\n";
    let other = (0..3).find(|member| *member != lead).unwrap();
    let refused = call(group.api(other), "POST", "/items/_bulk", &lines).await;
    assert_eq!(
        (refused.0, &refused.1["error"]["type"]),
        (503, &json!("cluster_not_leader"))
    );
    let patched = call(group.api(lead), "POST", "/items/_bulk", &lines).await;
    assert_eq!(
        (patched.0, &patched.1["errors"]),
        (200, &json!(true)),
        "{}",
        patched.1
    );
    let items = patched.1["items"].as_array().unwrap();
    assert_eq!(items.len(), 21);
    assert_eq!(items[0]["update"]["result"], "updated");
    assert_eq!(items[10]["update"]["result"], "created");
    assert_eq!(items[20]["update"]["status"], 404);
    group.settled().await;
    for member in 0..3 {
        let api = group.api(member);
        assert_eq!(call(api, "GET", "/items/_count", "").await.1["count"], 30);
        for (id, version, source) in [
            ("d0", 2, json!({"n": 0, "label": "new"})),
            ("d1", 1, json!({"n": 1, "label": "old"})),
            ("d18", 2, json!({"n": 18, "label": "new"})),
            ("d20", 1, json!({"n": 20, "label": "made"})),
            ("d38", 1, json!({"n": 38, "label": "made"})),
        ] {
            let doc = call(api, "GET", &format!("/items/_doc/{id}"), "").await;
            assert_eq!(
                (doc.0, &doc.1["_version"], &doc.1["_source"]),
                (200, &json!(version), &source),
                "{member} {id}"
            );
        }
        let path = "/items/_doc/absent";
        assert_eq!(call(api, "GET", path, "").await.0, 404, "{member}");
    }
}

/// The copy of a member differs from the group under the same sequence
/// numbers, as after damage. Nothing of it may reach the adopted state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_differs_is_replaced_completely() {
    use rustsearch_core::Index;
    let mut group = Group::new(3, 4);
    for member in 0..3 {
        group.start(member);
    }
    assert_eq!(group.write("PUT", "/items", MAPPING).await.0, 200);
    for n in 0..5 {
        let body = format!(r#"{{"n":{n},"label":"early"}}"#);
        let path = format!("/items/_doc/{n}");
        assert_eq!(group.write("PUT", &path, &body).await.0, 201);
    }
    group.settled().await;
    let behind = (group.leader().await + 1) % 3;
    group.apps[behind] = None;
    for n in 0..20 {
        let body = format!(r#"{{"n":{n},"label":"late"}}"#);
        let path = format!("/items/_doc/late-{n}");
        assert_eq!(group.write("PUT", &path, &body).await.0, 201);
    }
    group.settled().await;
    let own = group.data(behind).join("index-items");
    let other = group.root.path().join("other");
    // The stopped member closes its files in the background.
    let mut index = Index::open(&own);
    for _ in 0..100 {
        if index.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        index = Index::open(&own);
    }
    let index = index.unwrap();
    let view = index.freeze().unwrap();
    let mut copy = Index::exact(&other, view.types.clone(), view.clock).unwrap();
    view.visit(|id, source, version, seq_no| {
        let mut source: Value = serde_json::from_slice(source).unwrap();
        if id == "3" {
            source["n"] = json!(333);
        }
        copy.add(id, source, version, seq_no)
    })
    .unwrap();
    copy.finish(view.history.clone()).unwrap().close().unwrap();
    drop(view);
    index.close().unwrap();
    fs::remove_dir_all(&own).unwrap();
    fs::rename(&other, &own).unwrap();
    group.start(behind);
    group.settled().await;
    let status = group.status(behind).await;
    assert_eq!(
        (&status["adopted"], &status["reused"]),
        (&json!(1), &json!(0))
    );
    let ask = r#"{"ids":["0","1","2","3","4","late-0","late-19"]}"#;
    let expected = call(group.api(group.leader().await), "POST", "/items/_mget", ask).await;
    assert_eq!(expected.1["docs"][3]["_source"]["n"], 3);
    assert_eq!(
        call(group.api(behind), "POST", "/items/_mget", ask).await,
        expected
    );
}
