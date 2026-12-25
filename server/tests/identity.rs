#![cfg(unix)]
//! Tokens from an external identity provider, checked in process against
//! keys created here. No provider is contacted.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use rustsearch_server::app;
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use tower::ServiceExt;

// Each test file uses part of the CLI access layer.
#[allow(dead_code)]
#[path = "../src/auth.rs"]
mod auth;

const ISSUER: &str = "https://login.example.test/tenant";

fn b64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| n << 8 | *b as u32) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

struct Signer {
    pair: EcdsaKeyPair,
    kid: &'static str,
}

impl Signer {
    fn new(kid: &'static str) -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        Self { pair, kid }
    }
    fn jwk(&self) -> Value {
        let point = self.pair.public_key().as_ref();
        json!({"kty":"EC","crv":"P-256","kid":self.kid,"use":"sig","alg":"ES256",
               "x":b64(&point[1..33]),"y":b64(&point[33..65])})
    }
    fn sign(&self, header: Value, claims: Value) -> String {
        let input = format!(
            "{}.{}",
            b64(header.to_string().as_bytes()),
            b64(claims.to_string().as_bytes())
        );
        let signature = self
            .pair
            .sign(&SystemRandom::new(), input.as_bytes())
            .unwrap();
        format!("{input}.{}", b64(signature.as_ref()))
    }
    fn token(&self, claims: Value) -> String {
        self.sign(json!({"alg":"ES256","kid":self.kid,"typ":"JWT"}), claims)
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn claims(groups: Value) -> Value {
    json!({"iss":ISSUER,"aud":"rustsearch","sub":"user-1","exp":now()+300,"iat":now(),"groups":groups})
}

fn private(dir: &Path, name: &str, text: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path
}

async fn status(api: &Router, method: &str, path: &str, token: &str) -> u16 {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1:19264")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(if method == "GET" { "" } else { "{}" }))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    to_bytes(response.into_body(), 1 << 20).await.unwrap();
    status
}

fn config(keys: Vec<Value>) -> Value {
    json!({"issuer":ISSUER,"audience":"rustsearch","claim":"groups","keys":keys,
           "roles":{"ticket-readers":"read:tickets","ticket-writers":"read:tickets write:tickets",
                    "operators":"admin","watchers":"monitor"}})
}

async fn protected(dir: &Path, provider: Value) -> Router {
    let api = app(&dir.join("data")).unwrap();
    let request = Request::builder()
        .method("PUT")
        .uri("/tickets")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"mappings":{"properties":{"t":{"type":"keyword"},"n":{"type":"long"}}}}"#,
        ))
        .unwrap();
    assert_eq!(api.clone().oneshot(request).await.unwrap().status(), 200);
    let file = private(dir, "identity.json", &provider.to_string());
    auth::Access::load(None)
        .unwrap()
        .with_identity_file(&file)
        .unwrap()
        .protect(api, "127.0.0.1:19264".parse().unwrap(), false)
}

#[tokio::test]
async fn provider_tokens_grant_the_mapped_roles_only() {
    let dir = tempfile::tempdir().unwrap();
    let signer = Signer::new("k1");
    let api = protected(dir.path(), config(vec![signer.jwk()])).await;
    let reader = signer.token(claims(json!(["ticket-readers", "unrelated"])));
    assert_eq!(status(&api, "POST", "/tickets/_search", &reader).await, 200);
    assert_eq!(status(&api, "PUT", "/tickets/_doc/1", &reader).await, 403);
    assert_eq!(status(&api, "GET", "/_cat/indices", &reader).await, 403);
    let writer = signer.token(claims(json!(["ticket-writers"])));
    assert_eq!(status(&api, "PUT", "/tickets/_doc/1", &writer).await, 201);
    let admin = signer.token(claims(json!(["ticket-readers", "operators"])));
    assert_eq!(status(&api, "GET", "/_cat/indices", &admin).await, 200);
    // A single group may also arrive as a string.
    let single = signer.token(claims(json!("ticket-readers")));
    assert_eq!(status(&api, "POST", "/tickets/_count", &single).await, 200);
    // Authenticated, but no mapped group: forbidden, not unauthenticated.
    let nobody = signer.token(claims(json!(["unrelated"])));
    assert_eq!(status(&api, "POST", "/tickets/_search", &nobody).await, 403);
    // Monitor and index grants together are ambiguous and refused.
    let mixed = signer.token(claims(json!(["watchers", "ticket-readers"])));
    assert_eq!(status(&api, "POST", "/tickets/_search", &mixed).await, 403);
    let mut aud = claims(json!(["ticket-readers"]));
    aud["aud"] = json!(["other", "rustsearch"]);
    assert_eq!(
        status(&api, "POST", "/tickets/_search", &signer.token(aud)).await,
        200
    );
}

async fn search(api: &Router, token: &str, body: &str) -> (u16, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/tickets/_search")
        .header("host", "127.0.0.1:19264")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_claim_binds_a_filter_to_the_person_behind_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let signer = Signer::new("k1");
    let mut provider = config(vec![signer.jwk()]);
    provider["roles"]["own"] = json!("filter:tickets:t:${sub}");
    provider["roles"]["own-too"] = json!("filter:tickets:t:${sub}");
    provider["roles"]["tenant"] = json!("filter:tickets:t:${tenant-id} fields:n");
    provider["roles"]["fixed"] = json!("filter:tickets:t:west");
    provider["roles"]["viewer"] = json!("view:tickets fields:n");
    provider["roles"]["editor"] = json!("edit:tickets fields:n");
    provider["roles"]["own-editor"] = json!("edit:tickets:t:${sub} fields:n");
    let api = protected(dir.path(), provider).await;
    let admin = signer.token(claims(json!("operators")));
    let people = [
        "ann@example.test",
        "auth0|bob:1",
        "west",
        "x\"}},{\"match_all\":{",
    ];
    for (n, person) in people.iter().enumerate() {
        let request = Request::builder()
            .method("PUT")
            .uri(format!("/tickets/_doc/{n}"))
            .header("host", "127.0.0.1:19264")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {admin}"))
            .body(Body::from(json!({"t":person,"n":n}).to_string()))
            .unwrap();
        let response = api.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 201);
    }
    let token = |groups: Value, key: &str, value: Value| {
        let mut c = claims(groups);
        c[key] = value;
        signer.token(c)
    };
    let ids = |body: &Value| -> Vec<String> {
        let mut ids: Vec<_> = body["hits"]["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["_id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    };
    for (n, person) in people.iter().enumerate() {
        for groups in [json!(["own"]), json!(["own", "own-too"])] {
            let (code, body) = search(&api, &token(groups, "sub", json!(person)), "{}").await;
            assert_eq!((code, ids(&body)), (200, vec![n.to_string()]), "{person}");
        }
        let own = token(json!(["own"]), "sub", json!(person));
        let other = r#"{"query":{"bool":{"should":[{"match_all":{}},{"term":{"t":"west"}}]}}}"#;
        assert_eq!(ids(&search(&api, &own, other).await.1), [n.to_string()]);
        // The tenant claim limits documents and the list limits fields.
        let tenant = token(json!(["tenant"]), "tenant-id", json!(person));
        let (_, body) = search(&api, &tenant, "{}").await;
        assert_eq!(body["hits"]["hits"][0]["_source"], json!({"n":n}));
        assert_eq!(ids(&body), [n.to_string()]);
        assert_eq!(
            search(&api, &tenant, r#"{"query":{"term":{"t":"west"}}}"#)
                .await
                .0,
            403
        );
        // By ID the same claim decides, also for a value that looks like JSON.
        for id in 0..people.len() {
            let expected = if id == n { 200 } else { 404 };
            for path in [
                format!("/tickets/_doc/{id}"),
                format!("/tickets/_source/{id}"),
            ] {
                assert_eq!(status(&api, "GET", &path, &own).await, expected, "{path}");
                assert_eq!(status(&api, "GET", &path, &tenant).await, expected);
            }
        }
    }
    let nobody = token(json!(["own"]), "sub", json!("nobody"));
    assert!(ids(&search(&api, &nobody, "{}").await.1).is_empty());
    // Without one usable string there is no grant, never an open one.
    for value in [
        Value::Null,
        json!(""),
        json!(7),
        json!(["west"]),
        json!("a\nb"),
        json!("x".repeat(257)),
    ] {
        let bad = token(json!(["tenant"]), "tenant-id", value.clone());
        assert_eq!(search(&api, &bad, "{}").await.0, 403, "{value}");
    }
    let absent = signer.token(claims(json!(["tenant"])));
    assert_eq!(search(&api, &absent, "{}").await.0, 403);
    // A view shows every document with the listed fields only.
    let viewer = signer.token(claims(json!(["viewer"])));
    let (code, body) = search(&api, &viewer, r#"{"sort":[{"n":"desc"}]}"#).await;
    assert_eq!((code, ids(&body).len()), (200, 4));
    for hit in body["hits"]["hits"].as_array().unwrap() {
        assert_eq!(
            hit["_source"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["n"]
        );
    }
    assert_eq!(
        search(&api, &viewer, r#"{"sort":[{"t":"asc"}]}"#).await.0,
        403
    );
    // Narrow grants never combine: neither may widen the other.
    for groups in [
        json!(["fixed", "own"]),
        json!(["viewer", "own"]),
        json!(["viewer", "editor"]),
        json!(["editor", "ticket-writers"]),
        json!(["editor", "own-editor"]),
        json!(["own", "own-editor"]),
        json!(["own", "ticket-readers"]),
        json!(["viewer", "ticket-writers"]),
        json!(["viewer", "watchers"]),
    ] {
        let mixed = signer.token(claims(groups.clone()));
        assert_eq!(search(&api, &mixed, "{}").await.0, 403, "{groups}");
    }
    // The claim also decides which documents a person may change.
    let change = async |token: &str, id: usize, doc: Value| {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/tickets/_update/{id}"))
            .header("host", "127.0.0.1:19264")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(json!({ "doc": doc }).to_string()))
            .unwrap();
        let response = api.clone().oneshot(request).await.unwrap();
        response.status().as_u16()
    };
    for (n, person) in people.iter().enumerate() {
        let own = token(json!(["own-editor"]), "sub", json!(person));
        for id in 0..people.len() {
            let expected = if id == n { 200 } else { 404 };
            let got = change(&own, id, json!({"n": 100 + n})).await;
            assert_eq!(got, expected, "{person} {id}");
        }
        assert_eq!(change(&own, n, json!({"t": "west"})).await, 403);
    }
    let (_, body) = search(&api, &admin, r#"{"sort":[{"n":"asc"}]}"#).await;
    for (n, person) in people.iter().enumerate() {
        assert_eq!(
            body["hits"]["hits"][n]["_source"],
            json!({"t":person,"n":100 + n})
        );
    }
    let both = signer.token(claims(json!(["own", "operators"])));
    assert_eq!(ids(&search(&api, &both, "{}").await.1).len(), 4);
}

#[tokio::test]
async fn invalid_tokens_are_unauthenticated() {
    let dir = tempfile::tempdir().unwrap();
    let signer = Signer::new("k1");
    let stranger = Signer::new("k1");
    let api = protected(dir.path(), config(vec![signer.jwk()])).await;
    let good = claims(json!(["ticket-readers"]));
    let edit = |key: &str, value: Value| {
        let mut c = good.clone();
        if value.is_null() {
            c.as_object_mut().unwrap().remove(key);
        } else {
            c[key] = value;
        }
        signer.token(c)
    };
    let valid = signer.token(good.clone());
    let parts: Vec<&str> = valid.split('.').collect();
    let mut rejected = vec![
        stranger.token(good.clone()),
        edit("iss", json!("https://login.example.test/other")),
        edit("aud", json!("another")),
        edit("aud", json!(["another"])),
        edit("aud", Value::Null),
        edit("exp", json!(now() - 120)),
        edit("exp", Value::Null),
        edit("exp", json!("tomorrow")),
        edit("nbf", json!(now() + 600)),
        signer.sign(json!({"alg":"ES256","kid":"k2"}), good.clone()),
        signer.sign(json!({"alg":"ES256"}), good.clone()),
        signer.sign(json!({"alg":"RS256","kid":"k1"}), good.clone()),
        signer.sign(json!({"alg":"HS256","kid":"k1"}), good.clone()),
        signer.sign(json!({"alg":"none","kid":"k1"}), good.clone()),
        signer.sign(
            json!({"alg":"ES256","kid":"k1","crit":["exp"]}),
            good.clone(),
        ),
        signer.sign(json!({"alg":"ES256","kid":"k1","typ":"JWE"}), good.clone()),
        format!("{}.{}.", parts[0], parts[1]),
        format!("{}.{}", parts[0], parts[1]),
        format!("{}.{}.{}.x", parts[0], parts[1], parts[2]),
        format!(
            "{}.{}.{}",
            parts[0],
            b64(claims(json!(["operators"])).to_string().as_bytes()),
            parts[2]
        ),
        format!("{}={}.{}", parts[0], parts[1], parts[2]),
        "x".repeat(9000),
    ];
    rejected.push(format!("{}.{}", valid, ""));
    for token in &rejected {
        assert_eq!(
            status(&api, "POST", "/tickets/_search", token).await,
            401,
            "{token}"
        );
    }
    assert_eq!(status(&api, "POST", "/tickets/_search", &valid).await, 200);
    // A slightly late clock is tolerated for 60 seconds.
    assert_eq!(
        status(
            &api,
            "POST",
            "/tickets/_search",
            &edit("exp", json!(now() - 30))
        )
        .await,
        200
    );
}

#[test]
fn identity_files_are_checked_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let signer = Signer::new("k1");
    let good = config(vec![signer.jwk()]);
    let load = |value: &Value| {
        let file = private(dir.path(), "id.json", &value.to_string());
        auth::Access::load(None)
            .unwrap()
            .with_identity_file(&file)
            .is_ok()
    };
    assert!(load(&good));
    let mut bad = vec![];
    for (key, value) in [
        ("issuer", json!("")),
        ("audience", json!(1)),
        ("keys", json!([])),
        ("roles", json!({})),
        ("roles", json!({"x":"read:"})),
        ("roles", json!({"x":"filter:tickets:t"})),
        ("roles", json!({"x":"filter:tickets:t:${}"})),
        ("roles", json!({"x":"edit:tickets:t:${sub}"})),
        ("roles", json!({"x":"edit:tickets:t:${sub} fields:t"})),
        (
            "roles",
            json!({"x":"edit:tickets:t:${sub} fields:n,t.keyword"}),
        ),
        ("roles", json!({"x":"edit:tickets:${sub} fields:n"})),
        ("roles", json!({"x":"filter:tickets:t:${a b}"})),
        ("roles", json!({"x":"filter:tickets:t:a${sub}"})),
        ("roles", json!({"x":"filter:tickets:${sub}:a"})),
        ("roles", json!({"x":"filter:tickets:t:${sub} read:tickets"})),
        ("roles", json!({"x":"filter:tickets:t:${sub} fields:_id"})),
        ("roles", json!({"x":"edit:tickets"})),
        ("roles", json!({"x":"edit:tickets fields:t write:tickets"})),
        ("roles", json!({"x":"view:tickets"})),
        ("roles", json!({"x":"view:tickets fields:"})),
        ("roles", json!({"x":"view:Tickets fields:t"})),
        ("roles", json!({"x":"view:tickets fields:t read:tickets"})),
        ("roles", json!({"x":"source:tickets:1:t"})),
        ("roles", json!({"x":"owner"})),
        ("claim", json!("")),
        ("extra", json!(true)),
    ] {
        let mut value_set = good.clone();
        value_set[key] = value;
        bad.push(value_set);
    }
    let mut twice = good.clone();
    twice["keys"] = json!([signer.jwk(), signer.jwk()]);
    bad.push(twice);
    let mut curve = good.clone();
    curve["keys"][0]["crv"] = json!("P-384");
    bad.push(curve);
    let mut short = good.clone();
    short["keys"][0]["x"] = json!("AAAA");
    bad.push(short);
    let mut private_key = good.clone();
    private_key["keys"][0]["d"] = json!("AAAA");
    bad.push(private_key);
    let mut wrong_alg = good.clone();
    wrong_alg["keys"][0]["alg"] = json!("RS256");
    bad.push(wrong_alg);
    for value in &bad {
        assert!(!load(value), "{value}");
    }
    // World-readable files are refused like an auth file.
    let file = dir.path().join("open.json");
    std::fs::write(&file, good.to_string()).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        auth::Access::load(None)
            .unwrap()
            .with_identity_file(&file)
            .is_err()
    );
}
