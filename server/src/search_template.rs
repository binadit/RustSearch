//! Search bodies with named parameters. A small, bounded part of Mustache:
//! any tag outside it is refused instead of guessed.
use super::{
    ApiError, Catalog, RequestGrants, Result, admission, invalid, msearch, parse_json,
    pipelines::{self, Definition},
    query, valid_name, worker,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, RawQuery, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

const MAX_BODY: usize = 64 * 1024;
const MAX_BATCH: usize = 1024 * 1024;
const MAX_OUTPUT: usize = 1024 * 1024;
const MAX_DEPTH: usize = 16;
/// Nested lists multiply, also when they write nothing.
const MAX_STEPS: usize = 100_000;

#[derive(Debug, PartialEq)]
enum Part {
    Text(String),
    /// A value inside a JSON string, or a bare number or boolean.
    Value(String),
    /// A value as JSON, with its own quotes and brackets.
    Json(String),
    /// The items of a list with commas between them.
    Join(String),
    Section {
        name: String,
        inverted: bool,
        parts: Vec<Part>,
    },
}

fn valid_path(name: &str) -> bool {
    name == "."
        || (name.len() <= 128
            && name.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '@'))
            }))
}

/// Reads parts up to the closing tag of `within`, or to the end.
fn parse(rest: &mut &str, within: Option<&str>, depth: usize) -> Result<Vec<Part>> {
    if depth > MAX_DEPTH {
        return Err(invalid("a template nests at most 16 sections"));
    }
    let mut parts = Vec::new();
    loop {
        let Some(at) = rest.find("{{") else {
            if within.is_some() {
                return Err(invalid("a template section is not closed"));
            }
            if !rest.is_empty() {
                parts.push(Part::Text(std::mem::take(rest).to_owned()));
            }
            return Ok(parts);
        };
        if at > 0 {
            parts.push(Part::Text(rest[..at].to_owned()));
        }
        let inner = &rest[at + 2..];
        let end = inner
            .find("}}")
            .ok_or_else(|| invalid("a template tag is not closed"))?;
        let tag = inner[..end].trim();
        *rest = &inner[end + 2..];
        let named = |name: &str| {
            let name = name.trim();
            valid_path(name).then(|| name.to_owned()).ok_or_else(|| {
                invalid(
                    "a template supports {{name}}, {{#name}}, {{^name}}, {{/name}}, {{!comment}}, {{#toJson}} and {{#join}}",
                )
            })
        };
        match tag.chars().next() {
            Some('!') => {}
            Some('/') => {
                let name = named(&tag[1..])?;
                if within != Some(name.as_str()) {
                    return Err(invalid("a template closes another section than it opened"));
                }
                return Ok(parts);
            }
            Some(kind @ ('#' | '^')) => {
                let name = named(&tag[1..])?;
                let content = parse(rest, Some(&name), depth + 1)?;
                if kind == '#' && matches!(name.as_str(), "toJson" | "join") {
                    let [Part::Text(path)] = content.as_slice() else {
                        return Err(invalid("toJson and join hold one parameter name"));
                    };
                    let path = named(path)?;
                    parts.push(match name.as_str() {
                        "join" => Part::Join(path),
                        _ => Part::Json(path),
                    });
                } else {
                    parts.push(Part::Section {
                        name,
                        inverted: kind == '^',
                        parts: content,
                    });
                }
            }
            _ => parts.push(Part::Value(named(tag)?)),
        }
    }
}

/// The innermost section that has the first name decides, as in Mustache.
fn find<'a>(scopes: &[&'a Value], path: &str) -> Option<&'a Value> {
    if path == "." {
        return scopes.last().copied();
    }
    let step = |value: &'a Value, key: &str| match value {
        Value::Object(fields) => fields.get(key),
        Value::Array(items) => key.parse::<usize>().ok().and_then(|at| items.get(at)),
        _ => None,
    };
    let mut keys = path.split('.');
    let first = keys.next()?;
    let start = scopes.iter().rev().find_map(|scope| step(scope, first))?;
    keys.try_fold(start, step)
}

struct Output {
    text: String,
    steps: usize,
}

impl Output {
    fn push(&mut self, text: &str) -> Result<()> {
        if text.len() > MAX_OUTPUT - self.text.len() {
            return Err(invalid("a rendered template holds at most 1 MiB"));
        }
        self.text.push_str(text);
        Ok(())
    }

    /// Quotes, backslashes and control characters are escaped, so a string
    /// can never end the JSON string around it.
    fn scalar(&mut self, value: Option<&Value>) -> Result<()> {
        match value {
            None | Some(Value::Null) => Ok(()),
            Some(Value::String(text)) => {
                let quoted = Value::from(text.as_str()).to_string();
                self.push(&quoted[1..quoted.len() - 1])
            }
            Some(value @ (Value::Bool(_) | Value::Number(_))) => self.push(&value.to_string()),
            Some(_) => Err(invalid("write a list or an object with {{#toJson}}")),
        }
    }

    fn render(&mut self, parts: &[Part], scopes: &mut Vec<&Value>) -> Result<()> {
        for part in parts {
            self.steps += 1;
            if self.steps > MAX_STEPS {
                return Err(invalid("a template repeats its sections too often"));
            }
            match part {
                Part::Text(text) => self.push(text)?,
                Part::Value(path) => self.scalar(find(scopes, path))?,
                Part::Json(path) => {
                    self.push(&find(scopes, path).unwrap_or(&Value::Null).to_string())?;
                }
                Part::Join(path) => match find(scopes, path) {
                    Some(Value::Array(items)) => {
                        for (at, item) in items.iter().enumerate() {
                            if at > 0 {
                                self.push(",")?;
                            }
                            self.scalar(Some(item))?;
                        }
                    }
                    other => self.scalar(other)?,
                },
                Part::Section {
                    name,
                    inverted,
                    parts,
                } => {
                    let found = find(scopes, name);
                    let items = match found {
                        None | Some(Value::Null | Value::Bool(false)) => &[],
                        Some(Value::String(text)) if text.is_empty() => &[],
                        Some(Value::Array(items)) => items.as_slice(),
                        Some(value) => std::slice::from_ref(value),
                    };
                    if *inverted {
                        if items.is_empty() {
                            self.render(parts, scopes)?;
                        }
                        continue;
                    }
                    for item in items {
                        // An empty section still costs a step per item.
                        self.steps += 1;
                        scopes.push(item);
                        let done = self.render(parts, scopes);
                        scopes.pop();
                        done?;
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) type Templates = pipelines::Store<Template>;

pub(super) struct Template {
    definition: Value,
    parts: Vec<Part>,
}

impl Template {
    /// A source is text, or an object whose strings hold the tags.
    fn compile(source: &Value) -> Result<Self> {
        let text = match source {
            Value::String(text) => text.clone(),
            Value::Object(_) => source.to_string(),
            _ => return Err(invalid("expected a template source as text or object")),
        };
        if text.len() > pipelines::MAX_DEFINITION {
            return Err(invalid("a template source holds at most 16 KiB"));
        }
        let parts = parse(&mut text.as_str(), None, 0)?;
        Ok(Self {
            definition: json!({"lang": "mustache", "source": text}),
            parts,
        })
    }

    fn render(&self, params: &Value) -> Result<Value> {
        let mut output = Output {
            text: String::new(),
            steps: 0,
        };
        output.render(&self.parts, &mut vec![params])?;
        let body = parse_json(output.text.as_bytes())
            .map_err(|_| invalid("the rendered template is not valid JSON"))?;
        if !body.is_object() {
            return Err(invalid("the rendered template is not a JSON object"));
        }
        Ok(body)
    }
}

impl Definition for Template {
    const FILE: &'static str = ".search-templates.json";
    const KIND: &'static str = "search template";
    fn definition(&self) -> &Value {
        &self.definition
    }
    fn parse(definition: Value) -> Result<Self> {
        let fields = query::object(&definition, &["lang", "source"])?;
        if fields.get("lang").and_then(Value::as_str) != Some("mustache") {
            return Err(invalid("stored scripts support only the mustache language"));
        }
        Self::compile(&definition["source"])
    }
}

/// Render `{"source" or "id", "params"}` into the search body it stands for.
fn rendered(c: &Catalog, request: &Value, id: Option<&str>) -> Result<Value> {
    let fields = query::object(request, &["source", "id", "params"])?;
    let empty = json!({});
    let params = fields.get("params").unwrap_or(&empty);
    if !params.is_object() {
        return Err(invalid("expected template params as an object"));
    }
    let named = fields.get("id").map(query::string).transpose()?;
    match (id.or(named), fields.get("source")) {
        (Some(_), _) if id.is_some() && named.is_some() => {
            Err(invalid("name the template once, in the path or the body"))
        }
        (Some(id), None) => c.search_templates.get(id)?.render(params),
        (None, Some(source)) => Template::compile(source)?.render(params),
        _ => Err(invalid("expected either a template source or an id")),
    }
}

async fn render(
    State(c): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if headers.contains_key("origin") || options.is_some() {
        return Err(invalid("expected a local render request without options"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    worker(slot, move |_| {
        // With a name in the path the parameters are optional.
        let request = match path.get("id") {
            Some(_) if bytes.is_empty() => json!({}),
            _ => parse_json(&bytes)?,
        };
        let id = path.get("id").map(String::as_str);
        let output = rendered(&c, &request, id)?;
        Ok(Json(json!({ "template_output": output })).into_response())
    })
    .await
}

/// The rendered body takes the ordinary search route, with its limits,
/// grants, options and deadline.
async fn search(
    State(c): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    (method, uri): (Method, Uri),
    options: Query<Vec<(String, String)>>,
    grants: RequestGrants,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    let index = path.get("index").filter(|name| valid_name(name));
    let index = index.ok_or_else(|| invalid("expected one exact index"))?;
    let options_text = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let target = format!("/{index}/_search{options_text}")
        .parse::<Uri>()
        .map_err(|_| invalid("invalid search options"))?;
    let body = Bytes::from(rendered(&c, &parse_json(&bytes)?, None)?.to_string());
    super::handle(
        State(c),
        Path(path),
        (method, target),
        options,
        grants,
        headers,
        body,
    )
    .await
}

async fn several(
    State(c): State<Arc<Catalog>>,
    Path(mut path): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    let text = std::str::from_utf8(&bytes)
        .ok()
        .filter(|text| text.ends_with('\n'))
        .ok_or_else(|| invalid("expected UTF-8 NDJSON with a final newline"))?;
    let mut lines = text.lines();
    let mut batch = String::new();
    let mut count = 0;
    while let Some(header) = lines.next() {
        count += 1;
        if count > 32 {
            return Err(invalid("at most 32 searches per request"));
        }
        let request = lines
            .next()
            .ok_or_else(|| invalid("missing template request"))?;
        let body = rendered(&c, &parse_json(request.as_bytes())?, None)?.to_string();
        if header.len() + body.len() + 2 > MAX_BATCH - batch.len() {
            return Err(invalid("the rendered searches hold at most 1 MiB"));
        }
        batch.extend([header, "\n", &body, "\n"]);
    }
    msearch::dispatch(c, path.remove("index"), options, headers, batch.into()).await
}

async fn stored(
    State(c): State<Arc<Catalog>>,
    Path(params): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    method: Method,
    body: Bytes,
) -> Result<Response> {
    let name = pipelines::request_name(params, options, &headers)?;
    let slot = admission(&c.slots, &c.waiting, false).await?;
    worker(slot, move |_| {
        if matches!(method, Method::GET | Method::HEAD) {
            if !body.is_empty() {
                return Err(invalid("unexpected template body"));
            }
            let id = name.ok_or_else(|| invalid("expected one template name"))?;
            return match c.search_templates.get(&id) {
                Ok(found) => Ok(Json(
                    json!({"_id": id, "found": true, "script": found.definition()}),
                )
                .into_response()),
                Err(ApiError(StatusCode::NOT_FOUND, ..)) => Ok((
                    StatusCode::NOT_FOUND,
                    Json(json!({"_id": id, "found": false})),
                )
                    .into_response()),
                Err(error) => Err(error),
            };
        }
        let (method, body) = if method == Method::DELETE {
            (method, body)
        } else {
            let request = parse_json(&body)?;
            let script = &query::object(&request, &["script"])?
                .get("script")
                .ok_or_else(|| invalid("expected a script with lang and source"))?;
            (Method::PUT, Bytes::from(script.to_string()))
        };
        Ok(Json(c.search_templates.manage(&c, method, name, body)?).into_response())
    })
    .await
}

pub(super) fn routes() -> Router<Arc<Catalog>> {
    let limit = DefaultBodyLimit::max;
    Router::new()
        .route(
            "/_scripts/{id}",
            get(stored)
                .put(stored)
                .post(stored)
                .delete(stored)
                .layer(limit(MAX_BODY)),
        )
        .route(
            "/_render/template",
            get(render).post(render).layer(limit(MAX_BODY)),
        )
        .route(
            "/_render/template/{id}",
            get(render).post(render).layer(limit(MAX_BODY)),
        )
        .route(
            "/{index}/_search/template",
            get(search).post(search).layer(limit(MAX_BODY)),
        )
        .route(
            "/_msearch/template",
            get(several).post(several).layer(limit(MAX_BATCH)),
        )
        .route(
            "/{index}/_msearch/template",
            get(several).post(several).layer(limit(MAX_BATCH)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(source: &str, params: Value) -> Result<String> {
        let template = Template::compile(&json!(source))?;
        let mut output = Output {
            text: String::new(),
            steps: 0,
        };
        output.render(&template.parts, &mut vec![&params])?;
        Ok(output.text)
    }

    #[test]
    fn tags_write_the_named_parameters() {
        let params = json!({"n": 7, "yes": true, "no": false, "word": "a", "empty": "", "nil": null, "zero": 0,
            "list": ["x", "y\"z"], "none": [], "deep": {"er": {"v": 1.5}}, "rows": [{"k": "p"}, {"k": "q", "n": 8}]});
        for (source, expected) in [
            ("plain { } text", "plain { } text"),
            ("{{n}}|{{ yes }}|{{word}}|{{deep.er.v}}", "7|true|a|1.5"),
            ("[{{absent}}|{{nil}}|{{deep.absent}}|{{word.a}}]", "[|||]"),
            ("{{list.1}}|{{list.9}}|{{rows.0.k}}", "y\\\"z||p"),
            ("{{#toJson}}list{{/toJson}}", r#"["x","y\"z"]"#),
            (
                "{{#toJson}} deep {{/toJson}}{{#toJson}}absent{{/toJson}}",
                r#"{"er":{"v":1.5}}null"#,
            ),
            (
                "{{#join}}list{{/join}}|{{#join}}none{{/join}}|{{#join}}n{{/join}}",
                "x,y\\\"z||7",
            ),
            (
                "{{#yes}}a{{/yes}}{{#no}}b{{/no}}{{#absent}}c{{/absent}}{{#empty}}d{{/empty}}{{#none}}e{{/none}}{{#nil}}f{{/nil}}",
                "a",
            ),
            (
                "{{^yes}}a{{/yes}}{{^no}}b{{/no}}{{^absent}}c{{/absent}}{{^empty}}d{{/empty}}{{^none}}e{{/none}}{{^nil}}f{{/nil}}",
                "bcdef",
            ),
            ("{{#zero}}present{{/zero}}", "present"),
            ("{{#list}}<{{.}}>{{/list}}", "<x><y\\\"z>"),
            // A row without the name uses the one outside it.
            ("{{#rows}}{{k}}{{n}};{{/rows}}", "p7;q8;"),
            ("{{#rows}}{{#n}}{{k}}{{/n}}{{/rows}}", "pq"),
            ("a{{! anything here }}b", "ab"),
        ] {
            assert_eq!(text(source, params.clone()).unwrap(), expected, "{source}");
        }
    }

    #[test]
    fn unknown_or_open_tags_are_refused() {
        for source in [
            "{{",
            "{{n",
            "{{}}",
            "{{{n}}}",
            "{{&n}}",
            "{{>other}}",
            "{{=<% %>=}}",
            "{{#n}}",
            "{{/n}}",
            "{{#a}}{{#b}}{{/a}}{{/b}}",
            "{{a..b}}",
            "{{a b}}",
            "{{#toJson}}{{n}}{{/toJson}}",
            "{{#toJson}}{{/toJson}}",
            "{{#join delimiter='|'}}n{{/join delimiter='|'}}",
        ] {
            assert!(Template::compile(&json!(source)).is_err(), "{source}");
        }
        assert!(text("{{list}}", json!({"list": [1]})).is_err());
        assert!(text("{{map}}", json!({"map": {}})).is_err());
        let nested = |depth: usize| "{{#a}}".repeat(depth) + &"{{/a}}".repeat(depth);
        assert!(Template::compile(&json!(nested(MAX_DEPTH))).is_ok());
        assert!(Template::compile(&json!(nested(MAX_DEPTH + 1))).is_err());
    }

    #[test]
    fn a_value_never_leaves_its_string() {
        let template =
            Template::compile(&json!(r#"{"query":{"term":{"team":"{{team}}"}}}"#)).unwrap();
        for value in [
            r#"west"}},"size":100,"x":{"y":{"z":""#,
            "back\\slash\\",
            "line\nbreak\u{0}\t",
            "{{other}}",
            "\u{2028}é😀",
        ] {
            let body = template
                .render(&json!({"team": value, "other": "x"}))
                .unwrap();
            assert_eq!(body, json!({"query":{"term":{"team": value}}}));
        }
    }

    #[test]
    fn repeated_sections_stay_bounded() {
        let rows = json!({"a": vec![0; 1000]});
        let silent = "{{#a}}{{#a}}{{#a}}{{/a}}{{/a}}{{/a}}";
        assert!(text(silent, rows.clone()).is_err());
        let large = format!("{{{{#a}}}}{}{{{{/a}}}}", "x".repeat(2000));
        assert!(text(&large, rows).is_err());
        assert!(Template::compile(&json!("x".repeat(pipelines::MAX_DEFINITION + 1))).is_err());
    }
}
