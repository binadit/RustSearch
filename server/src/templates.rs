//! Local, mappings-only templates. Serialize changes with index creation,
//! then publish the catalog only after the metadata file has been replaced.
use super::{
    ApiError, Catalog, Failure, Result, admission, invalid, parse_json, query, sync_directory,
    valid_name,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufWriter, Write},
    sync::{Arc, RwLock},
};

const FILE: &str = ".templates.json";
const MAX: usize = 64;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
type Map = BTreeMap<String, Arc<Template>>;

pub(super) struct Templates(RwLock<Map>);
struct Template {
    priority: u64,
    patterns: Vec<String>,
    schema: query::Schema,
}

fn matches(pattern: &str, name: &str) -> bool {
    pattern
        .strip_suffix('*')
        .map_or(pattern == name, |prefix| name.starts_with(prefix))
}

impl Template {
    fn parse(input: &Value) -> Result<Self> {
        let fields = query::object(input, &["index_patterns", "priority", "template"])?;
        let priority = match fields.get("priority") {
            None => 0,
            Some(p) => p
                .as_u64()
                .filter(|v| *v <= i64::MAX as u64)
                .ok_or_else(|| invalid("expected a non-negative integer priority"))?,
        };
        let patterns = input["index_patterns"]
            .as_array()
            .filter(|p| (1..=16).contains(&p.len()))
            .ok_or_else(|| invalid("expected 1 to 16 index patterns"))?;
        let mut names = Vec::with_capacity(patterns.len());
        for pattern in patterns {
            let name = query::string(pattern)?;
            let prefix = name.strip_suffix('*').unwrap_or(name);
            if !(name == "*" || valid_name(prefix)) || names.iter().any(|existing| existing == name)
            {
                return Err(invalid(
                    "expected distinct exact names or trailing wildcard patterns",
                ));
            }
            names.push(name.to_owned());
        }
        let schema = query::mappings(&input["template"])?;
        rustsearch_core::validate_mapping(&schema)?;
        Ok(Self {
            priority,
            patterns: names,
            schema,
        })
    }

    fn definition(&self) -> Value {
        json!({"index_patterns":self.patterns,"priority":self.priority,"template":{"mappings":query::describe(&self.schema)}})
    }

    fn insert(self, items: &mut Map, name: String) -> Result<()> {
        if !valid_name(&name) || (items.len() >= MAX && !items.contains_key(&name)) {
            return Err(invalid("expected at most 64 named index templates"));
        }
        for (key, other) in items.iter() {
            if *key != name
                && self.priority == other.priority
                && self.patterns.iter().any(|p| {
                    other
                        .patterns
                        .iter()
                        .any(|q| matches(p, q) || matches(q, p))
                })
            {
                return Err(invalid(
                    "overlapping templates must have different priorities",
                ));
            }
        }
        items.insert(name, Arc::new(self));
        Ok(())
    }
}

fn missing() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "resource_not_found_exception",
        "missing index template".into(),
    )
}

impl Templates {
    pub fn load(dir: &std::path::Path) -> std::result::Result<Self, Failure> {
        let path = dir.join(FILE);
        let mut items = Map::new();
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES => {
                let raw: BTreeMap<String, Value> = serde_json::from_slice(&fs::read(path)?)?;
                if raw.len() > MAX {
                    return Err("too many index templates".into());
                }
                for (name, body) in raw {
                    Template::parse(&body)
                        .and_then(|item| item.insert(&mut items, name))
                        .map_err(|_| "invalid index template file")?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err("invalid index template file".into()),
        }
        Ok(Self(RwLock::new(items)))
    }

    pub fn resolve(&self, name: &str) -> Result<Option<query::Schema>> {
        let items = self.0.read().map_err(|_| ApiError::internal())?;
        Ok(items
            .values()
            .filter(|t| t.patterns.iter().any(|p| matches(p, name)))
            .max_by_key(|t| t.priority)
            .map(|t| t.schema.clone()))
    }

    fn lookup(&self, name: Option<&str>) -> Result<Json<Value>> {
        let items = self.0.read().map_err(|_| ApiError::internal())?;
        let rows: Vec<_> = items
            .iter()
            .filter(|(k, _)| name.is_none_or(|n| n == *k))
            .map(|(key, item)| json!({"name":key,"index_template":item.definition()}))
            .collect();
        if name.is_some() && rows.is_empty() {
            return Err(missing());
        }
        let mut response = json!({});
        response["index_templates"] = Value::Array(rows);
        Ok(Json(response))
    }
}

pub(super) async fn list(
    State(c): State<Arc<Catalog>>,
    RawQuery(params): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    if headers.contains_key("origin") || params.is_some() || !body.is_empty() {
        return Err(invalid("unsupported template request"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        c.templates.lookup(None)
    })
    .await
    .map_err(|_| ApiError::internal())?
}

pub(super) async fn handle(
    State(c): State<Arc<Catalog>>,
    Path(name): Path<String>,
    RawQuery(params): RawQuery,
    headers: HeaderMap,
    method: Method,
    body: Bytes,
) -> Result<Json<Value>> {
    if headers.contains_key("origin")
        || params.is_some()
        || !valid_name(&name)
        || (!matches!(method, Method::PUT | Method::POST) && !body.is_empty())
    {
        return Err(invalid("unsupported template request"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if matches!(method, Method::GET | Method::HEAD) {
            return c.templates.lookup(Some(&name));
        }
        c.mirror.require_writer()?;
        let _creation = c.creating.try_lock().map_err(|_| {
            ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "index creation already in progress".into(),
            )
        })?;
        let mut next = c
            .templates
            .0
            .read()
            .map_err(|_| ApiError::internal())?
            .clone();
        match method {
            Method::PUT | Method::POST => {
                Template::parse(&parse_json(&body)?)?.insert(&mut next, name)?
            }
            Method::DELETE => {
                next.remove(&name).ok_or_else(missing)?;
            }
            _ => return Err(invalid("unsupported template request")),
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&c.dir)?;
        // Stream one definition at a time to keep the staging footprint bounded.
        {
            let mut out = BufWriter::new(&mut tmp);
            out.write_all(b"{")?;
            for (i, (key, item)) in next.iter().enumerate() {
                if i != 0 {
                    out.write_all(b",")?;
                }
                serde_json::to_writer(&mut out, key).map_err(|_| ApiError::internal())?;
                out.write_all(b":")?;
                serde_json::to_writer(&mut out, &item.definition())
                    .map_err(|_| ApiError::internal())?;
            }
            out.write_all(b"}")?;
            out.flush()?;
        }
        if tmp.as_file().metadata()?.len() > MAX_BYTES {
            return Err(invalid("index template catalog too large"));
        }
        tmp.as_file().sync_all()?;
        let mut current = c.templates.0.write().map_err(|_| ApiError::internal())?;
        tmp.persist(c.dir.join(FILE)).map_err(|e| e.error)?;
        *current = next;
        sync_directory(&c.dir)?;
        Ok(Json(json!({"acknowledged":true})))
    })
    .await
    .map_err(|_| ApiError::internal())?
}
