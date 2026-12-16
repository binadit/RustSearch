use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: Value, code: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        status,
        code,
        "{method} {path}: {}",
        String::from_utf8_lossy(&bytes)
    );
    if code == 413 {
        return Value::Null;
    }
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn exposes_index_tokens_with_original_utf16_offsets_and_positions() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let text = "Café 🐱 İ 42";
    call(
        &api,
        "PUT",
        "/docs/_doc/1",
        json!({"subject":text,"n":1}),
        201,
    )
    .await;
    let result = call(
        &api,
        "POST",
        "/docs/_analyze",
        json!({"field":"subject","text":text}),
        200,
    )
    .await;
    assert_eq!(
        result,
        json!({"tokens":[
            {"token":"café","start_offset":0,"end_offset":4,"type":"<ALPHANUM>","position":0},
            {"token":"i\u{307}","start_offset":8,"end_offset":9,"type":"<ALPHANUM>","position":1},
            {"token":"42","start_offset":10,"end_offset":12,"type":"<NUM>","position":2}
        ]})
    );
    for body in [
        json!({"text":text}),
        json!({"analyzer":"default","text":text}),
        json!({"analyzer":"standard","text":text}),
    ] {
        assert_eq!(call(&api, "GET", "/docs/_analyze", body, 200).await, result);
    }
    for body in [
        json!({"field":"subject.keyword","text":text}),
        json!({"analyzer":"keyword","text":text}),
    ] {
        assert_eq!(
            call(&api, "POST", "/docs/_analyze", body, 200).await,
            json!({"tokens":[
                {"token":text,"start_offset":0,"end_offset":12,"type":"word","position":0}
            ]})
        );
    }
    let long = format!("a {} end", "é".repeat(20));
    let tokens = call(&api, "POST", "/docs/_analyze", json!({"text":long}), 200).await;
    assert_eq!(tokens["tokens"].as_array().unwrap().len(), 2);
    assert_eq!(tokens["tokens"][1]["position"], 2);
    assert_eq!(tokens["tokens"][1]["start_offset"], 23);
    let empty = json!({"tokens":[]});
    assert_eq!(
        call(&api, "POST", "/docs/_analyze", json!({"text":""}), 200).await,
        empty
    );
    assert_eq!(
        call(
            &api,
            "POST",
            "/docs/_analyze",
            json!({"text":"x".repeat(8193),"field":"subject.keyword"}),
            200
        )
        .await,
        empty
    );
}

#[tokio::test]
async fn rejects_unknown_fields_options_and_oversize_analysis() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "/docs/_doc/1",
        json!({"subject":"hello","n":1}),
        201,
    )
    .await;
    for body in [
        json!({}),
        json!({"text":["array"]}),
        json!({"text":"x","field":"n"}),
        json!({"text":"x","field":"missing"}),
        json!({"text":"x","analyzer":"english"}),
        json!({"text":"x","field":"subject","analyzer":"keyword"}),
        json!({"text":"x","explain":true}),
        json!({"text":"x","tokenizer":"standard"}),
        json!({"text":"x","filter":["lowercase"]}),
        json!({"text":"x".repeat(16385)}),
        json!({"text":"x ".repeat(4097)}),
        json!({"text":"x".repeat(8193),"analyzer":"keyword"}),
    ] {
        call(&api, "POST", "/docs/_analyze", body, 400).await;
    }
    call(
        &api,
        "POST",
        "/docs/_analyze",
        json!({"text":"x".repeat(65536)}),
        413,
    )
    .await;
    call(
        &api,
        "POST",
        "/docs/_analyze?unknown=true",
        json!({"text":"x"}),
        400,
    )
    .await;
    call(&api, "POST", "/missing/_analyze", json!({"text":"x"}), 404).await;
    let accepted = call(
        &api,
        "POST",
        "/docs/_analyze",
        json!({"text":"x ".repeat(4096)}),
        200,
    )
    .await;
    assert_eq!(accepted["tokens"].as_array().unwrap().len(), 4096);
}

#[tokio::test]
async fn global_analysis_needs_no_index_and_preserves_input_limits() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let path = "/_analyze";
    for method in ["GET", "POST"] {
        for body in [
            json!({"text":"𐐀 Café"}),
            json!({"text":"𐐀 Café","analyzer":"standard"}),
            json!({"text":"𐐀 Café","analyzer":"default"}),
        ] {
            assert_eq!(
                call(&api, method, path, body, 200).await,
                json!({"tokens":[
                    {"token":"𐐨","start_offset":0,"end_offset":2,"position":0,"type":"<ALPHANUM>"},
                    {"token":"café","start_offset":3,"end_offset":7,"position":1,"type":"<ALPHANUM>"}
                ]})
            );
        }
        assert_eq!(
            call(
                &api,
                method,
                path,
                json!({"text":"🐱 B","analyzer":"keyword"}),
                200
            )
            .await,
            json!({"tokens":[{"token":"🐱 B","start_offset":0,"end_offset":4,"position":0,"type":"word"}]})
        );
        for body in [
            json!({}),
            json!({"text":["x"]}),
            json!({"text":"x","field":"title"}),
            json!({"text":"x","analyzer":"unknown"}),
            json!({"text":"x","explain":true}),
            json!({"text":"x","filter":["lowercase"]}),
            json!({"text":"x".repeat(16385)}),
            json!({"text":"x ".repeat(4097)}),
            json!({"text":"x".repeat(8193),"analyzer":"keyword"}),
        ] {
            call(&api, method, path, body, 400).await;
        }
        call(
            &api,
            method,
            "/_analyze?field=title",
            json!({"text":"x"}),
            400,
        )
        .await;
        call(&api, method, path, json!({"text":"x".repeat(65536)}), 413).await;
    }
}

fn compound(text: &str, words: Value) -> Value {
    json!({"text":text,"tokenizer":"standard","filter":[{"type":"dictionary_decompounder","word_list":words}]})
}

#[tokio::test]
async fn dictionary_is_opt_in_and_does_not_change_exact_keys() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let text = "𐐀café BANKbank";
    let request = compound(text, json!(["𐐀", "café", "bank", "bank"]));
    let result = call(&api, "POST", "/_analyze", request.clone(), 200).await;
    let expected=[("𐐀café",0,6,0),("𐐀",0,6,0),("café",0,6,0),("BANKbank",7,15,1),("bank",7,15,1)].into_iter().map(|(word,start,end,pos)|json!({"token":word,"start_offset":start,"end_offset":end,"position":pos,"type":"<ALPHANUM>"})).collect::<Vec<_>>();
    assert_eq!(result, json!({"tokens":expected}));
    call(&api, "GET", "/items/_analyze", request.clone(), 404).await;
    call(
        &api,
        "PUT",
        "/items/_doc/1",
        json!({"code":"BANKbank"}),
        201,
    )
    .await;
    let scoped = call(&api, "GET", "/items/_analyze", request, 200).await;
    assert_eq!(scoped, result);
    let mut lower = compound("BANKbank", json!(["bank", "BANK", "bankbank"]));
    lower["filter"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!("lowercase"));
    let lower = call(&api, "GET", "/_analyze", lower, 200).await;
    assert_eq!(
        lower["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["token"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["bankbank", "bank", "bankbank", "bank"]
    );
    let keyword = call(
        &api,
        "POST",
        "/items/_analyze",
        json!({"text":"BANKbank","field":"code.keyword"}),
        200,
    )
    .await;
    assert_eq!(keyword["tokens"].as_array().unwrap().len(), 1);
    assert_eq!(keyword["tokens"][0]["token"], "BANKbank");
    for (term, count) in [("BANKbank", 1), ("bank", 0)] {
        let result = call(
            &api,
            "POST",
            "/items/_count",
            json!({"query":{"term":{"code.keyword":term}}}),
            200,
        )
        .await;
        assert_eq!(result["count"], count);
    }
}

#[tokio::test]
async fn reject_unsupported_filters_and_never_truncate_compound_output() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for words in [
        json!([]),
        json!(["x"]),
        json!(["a b"]),
        json!([null]),
        json!(["a".repeat(16)]),
        json!(vec!["ab"; 257]),
        json!(vec!["界".repeat(15); 256]),
    ] {
        call(&api, "POST", "/_analyze", compound("hello", words), 400).await;
    }
    let base = compound("hello", json!(["he"]));
    for patch in [
        json!({"analyzer":"keyword"}),
        json!({"field":"code.keyword"}),
        json!({"tokenizer":"keyword"}),
        json!({"filter":[base["filter"][0],"lowercase"]}),
        json!({"filter":[{"type":"dictionary_decompounder","word_list":["he"],"min_word_size":1}]}),
        json!({"filter":[{"type":"dictionary_decompounder","word_list_path":"words.txt"}]}),
        json!({"text":"a".repeat(256)}),
    ] {
        let mut bad = base.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        call(&api, "POST", "/_analyze", bad, 400).await;
    }
    let limit = "bankbank ".repeat(1365);
    let out = call(
        &api,
        "POST",
        "/_analyze",
        compound(&(limit.clone() + "x"), json!(["bank"])),
        200,
    )
    .await;
    assert_eq!(out["tokens"].as_array().unwrap().len(), 4096);
    call(
        &api,
        "POST",
        "/_analyze",
        compound(&(limit + "x y"), json!(["bank"])),
        400,
    )
    .await;
}

#[tokio::test]
async fn explicit_synonyms_are_single_pass_and_request_local() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/docs/_doc/1", json!({"subject":"PC"}), 201).await;
    let rules = json!({"type":"synonym","synonyms":["pc => computer","computer=>device"]});
    for path in ["/_analyze", "/docs/_analyze"] {
        let result = call(
            &api,
            "POST",
            path,
            json!({"tokenizer":"standard","filter":["lowercase", rules],"text":"PC computer x"}),
            200,
        )
        .await;
        assert_eq!(
            result,
            json!({"tokens":[
              {"token":"computer","start_offset":0,"end_offset":2,"position":0,"type":"SYNONYM"},
              {"token":"device","start_offset":3,"end_offset":11,"position":1,"type":"SYNONYM"},
              {"token":"x","start_offset":12,"end_offset":13,"position":2,"type":"<ALPHANUM>"}
            ]})
        );
        let result = call(
            &api,
            "GET",
            path,
            json!({"tokenizer":"standard","filter":[rules],"text":"PC"}),
            200,
        )
        .await;
        assert_eq!(result["tokens"][0]["token"], "PC");
        assert_eq!(
            call(&api, "POST", path, json!({"text":"PC"}), 200).await["tokens"][0]["token"],
            "pc"
        );
    }
}

#[tokio::test]
async fn synonyms_reject_ambiguous_or_unbounded_input() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let rules: Vec<_> = (0..128).map(|i| format!("a{i}=>b")).collect();
    let body = |text: &str, synonyms: Value| json!({"text":text,"tokenizer":"standard","filter":[{"type":"synonym","synonyms":synonyms}]});
    for synonyms in [
        json!([]),
        json!(["x,y"]),
        json!(["x,y=>z"]),
        json!(["x=>y z"]),
        json!(["x=>"]),
        json!(["=>z"]),
        json!(["X=>y"]),
        json!(["x=>y", "x => z"]),
        json!(["x=>y=>z"]),
        json!([format!("x=>{}", "a".repeat(33))]),
        json!([format!("x{}=>y", " ".repeat(80))]),
        json!([null]),
        json!([rules.clone(), vec!["x=>z".into()]].concat()),
    ] {
        call(&api, "POST", "/_analyze", body("x", synonyms), 400).await;
    }
    let mut extra = body("x", json!(["x=>z"]));
    extra["filter"][0]["expand"] = json!(false);
    call(&api, "POST", "/_analyze", extra, 400).await;
    for (text, code) in [
        ("a127".to_string(), 200),
        ("x".repeat(256), 400),
        ("x ".repeat(4097), 400),
    ] {
        call(&api, "POST", "/_analyze", body(&text, json!(rules)), code).await;
    }
}
