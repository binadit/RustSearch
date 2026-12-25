//! Local, mappings-only templates. Serialize changes with index creation,
//! then publish the catalog only after the metadata file has been replaced.
use super::{
    ApiError, Catalog, Failure, Result, admission, invalid, parse_json, query, sync_directory,
    valid_name,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    routing::{get, post},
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

const COMPONENT_FILE: &str = ".component-templates.json";
type Components = BTreeMap<String, Arc<query::Schema>>;

/// The older `_template` form. All that match a name apply together, in
/// ascending order, but only where no index template matches.
const LEGACY_FILE: &str = ".legacy-templates.json";
struct Legacy {
    order: i32,
    patterns: Vec<String>,
    schema: query::Schema,
    version: Option<i64>,
}
#[derive(Default, Clone)]
struct StateData {
    indices: Map,
    components: Components,
    legacy: BTreeMap<String, Arc<Legacy>>,
}
pub(super) struct Templates(RwLock<StateData>);
struct Template {
    stream: bool,
    priority: u64,
    patterns: Vec<String>,
    schema: query::Schema,
    references: Vec<String>,
}

fn matches(pattern: &str, name: &str) -> bool {
    pattern
        .strip_suffix('*')
        .map_or(pattern == name, |prefix| name.starts_with(prefix))
}

fn patterns(input: &Value) -> Result<Vec<String>> {
    let patterns = input
        .as_array()
        .filter(|p| (1..=16).contains(&p.len()))
        .ok_or_else(|| invalid("expected 1 to 16 index patterns"))?;
    let mut names = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        let name = query::string(pattern)?;
        let prefix = name.strip_suffix('*').unwrap_or(name);
        if !(name == "*" || valid_name(prefix)) || names.iter().any(|existing| existing == name) {
            return Err(invalid(
                "expected distinct exact names or trailing wildcard patterns",
            ));
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

impl Legacy {
    fn parse(input: &Value) -> Result<Self> {
        let fields = query::object(
            input,
            &[
                "index_patterns",
                "order",
                "version",
                "mappings",
                "settings",
                "aliases",
            ],
        )?;
        // The settings of every index here are accepted and nothing else.
        // Aliases may be empty, because a definition is read back with them.
        if let Some(settings) = fields.get("settings") {
            super::settings::take(&mut json!({"settings":settings}))?;
        }
        if let Some(aliases) = fields.get("aliases") {
            query::object(aliases, &[])?;
        }
        let number = |name: &str| match fields.get(name) {
            None => Ok(None),
            Some(value) => value
                .as_i64()
                .map(Some)
                .ok_or_else(|| invalid("expected an integer order and version")),
        };
        let order = i32::try_from(number("order")?.unwrap_or(0))
            .map_err(|_| invalid("expected a 32-bit order"))?;
        let mappings = fields
            .get("mappings")
            .ok_or_else(|| invalid("expected mappings"))?;
        Ok(Self {
            order,
            patterns: patterns(&input["index_patterns"])?,
            schema: mapping(&json!({"mappings":mappings}))?,
            version: number("version")?,
        })
    }

    fn definition(&self) -> Value {
        let mut value = json!({"order":self.order,"index_patterns":self.patterns,"settings":{},
            "mappings":query::describe(&self.schema),"aliases":{}});
        if let Some(version) = self.version {
            value["version"] = json!(version);
        }
        value
    }
}

impl Template {
    fn parse(input: &Value) -> Result<Self> {
        let fields = query::object(
            input,
            &[
                "index_patterns",
                "priority",
                "template",
                "composed_of",
                "data_stream",
            ],
        )?;
        let stream = if let Some(marker) = fields.get("data_stream") {
            query::object(marker, &[])?;
            true
        } else {
            false
        };
        let priority = match fields.get("priority") {
            None => 0,
            Some(p) => p
                .as_u64()
                .filter(|v| *v <= i64::MAX as u64)
                .ok_or_else(|| invalid("expected a non-negative integer priority"))?,
        };
        let names = patterns(&input["index_patterns"])?;
        let mut references = Vec::new();
        if let Some(value) = fields.get("composed_of") {
            let list = value
                .as_array()
                .filter(|v| (1..=16).contains(&v.len()))
                .ok_or_else(|| invalid("expected 1 to 16 component names"))?;
            for id in list {
                let name = query::string(id)?;
                if !valid_name(name) {
                    return Err(invalid("invalid component name"));
                }
                references.push(name.to_owned());
            }
        }
        let schema = match fields.get("template") {
            Some(local) => mapping(local)?,
            None if !references.is_empty() => query::Schema::new(),
            None => return Err(invalid("expected a template or composed_of")),
        };
        Ok(Self {
            stream,
            priority,
            patterns: names,
            references,
            schema,
        })
    }

    fn definition(&self) -> Value {
        let mut value = json!({"index_patterns":self.patterns,"priority":self.priority});
        if self.stream {
            value["data_stream"] = json!({});
        }
        if !self.schema.is_empty() {
            value["template"] = json!({"mappings":query::describe(&self.schema)});
        }
        if !self.references.is_empty() {
            value["composed_of"] = json!(self.references);
        }
        value
    }

    fn resolve(&self, components: &Components) -> Result<query::Schema> {
        let schema = self.compose(components)?;
        if self.stream && schema.get("@timestamp") != Some(&rustsearch_core::FieldType::Date) {
            return Err(invalid(
                "data streams require an explicit @timestamp date mapping",
            ));
        }
        Ok(schema)
    }

    fn compose(&self, components: &Components) -> Result<query::Schema> {
        if self.references.is_empty() {
            return Ok(self.schema.clone());
        }
        let mut result = query::Schema::new();
        for name in &self.references {
            let component = components.get(name).ok_or_else(|| {
                ApiError(
                    StatusCode::BAD_REQUEST,
                    "invalid_index_template_exception",
                    "unknown component template".into(),
                )
            })?;
            merge(&mut result, component)?;
        }
        merge(&mut result, &self.schema)?;
        rustsearch_core::validate_mapping(&result)?;
        Ok(result)
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.patterns.iter().any(|p| {
            other
                .patterns
                .iter()
                .any(|q| matches(p, q) || matches(q, p))
        })
    }

    fn insert(self, items: &mut Map, name: String) -> Result<()> {
        if !valid_name(&name) || (items.len() >= MAX && !items.contains_key(&name)) {
            return Err(invalid("expected at most 64 named index templates"));
        }
        self.distinct(items, &name)?;
        items.insert(name, Arc::new(self));
        Ok(())
    }

    /// Two templates that can match one name need different priorities.
    fn distinct(&self, items: &Map, name: &str) -> Result<()> {
        for (key, other) in items {
            if key != name && self.priority == other.priority && self.overlaps(other) {
                return Err(invalid(
                    "overlapping templates must have different priorities",
                ));
            }
        }
        Ok(())
    }
}

fn mapping(input: &Value) -> Result<query::Schema> {
    let schema = query::mappings(input)?;
    rustsearch_core::validate_mapping(&schema)?;
    Ok(schema)
}

fn component(input: &Value) -> Result<query::Schema> {
    query::object(input, &["template"])?;
    mapping(&input["template"])
}

fn merge(target: &mut query::Schema, source: &query::Schema) -> Result<()> {
    for (field, kind) in source {
        target.insert(field.clone(), *kind);
        if target.len() > 256 {
            return Err(invalid("combined template exceeds 256 fields"));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Index,
    Component,
    Legacy,
}
impl Kind {
    fn file(self) -> &'static str {
        match self {
            Self::Index => FILE,
            Self::Component => COMPONENT_FILE,
            Self::Legacy => LEGACY_FILE,
        }
    }
    fn missing(self) -> ApiError {
        ApiError(
            StatusCode::NOT_FOUND,
            match self {
                Self::Legacy => "index_template_missing_exception",
                _ => "resource_not_found_exception",
            },
            match self {
                Self::Index | Self::Legacy => "missing index template",
                Self::Component => "missing component template",
            }
            .into(),
        )
    }
    fn load(self, dir: &std::path::Path) -> std::result::Result<BTreeMap<String, Value>, Failure> {
        let path = dir.join(self.file());
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES => {
                let entries: BTreeMap<String, Value> = serde_json::from_slice(&fs::read(path)?)?;
                if entries.len() > MAX || entries.keys().any(|id| !valid_name(id)) {
                    return Err("invalid template names or count".into());
                }
                Ok(entries)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            _ => Err("invalid template catalog file".into()),
        }
    }
}

impl StateData {
    /// Every older template for this name, the last one on top.
    fn layered(&self, name: &str) -> Result<Option<query::Schema>> {
        let mut found: Vec<_> = self
            .legacy
            .values()
            .filter(|t| t.patterns.iter().any(|p| matches(p, name)))
            .collect();
        if found.is_empty() {
            return Ok(None);
        }
        // Stable, so that equal orders apply by name.
        found.sort_by_key(|t| t.order);
        let mut result = query::Schema::new();
        for template in found {
            merge(&mut result, &template.schema)?;
        }
        // Creating the index checks the combination.
        Ok(Some(result))
    }

    fn winner(&self, name: &str) -> Option<(&String, &Arc<Template>)> {
        self.indices
            .iter()
            .filter(|(_, t)| t.patterns.iter().any(|p| matches(p, name)))
            .max_by_key(|(_, t)| t.priority)
    }

    // Check the winning type after priority selection. A lower-priority
    // stream template must not defeat a higher-priority ordinary template.
    fn stream_winner(&self, name: &str) -> Result<(&String, &Arc<Template>)> {
        self.winner(name)
            .filter(|(_, t)| t.stream)
            .ok_or_else(|| invalid("a matching data stream template is required"))
    }

    fn simulate(&self, name: &str) -> Result<Value> {
        let Some((id, winner)) = self.winner(name) else {
            return Ok(json!({}));
        };
        self.preview(id, winner)
    }

    /// A stored definition, or the one in the body as if it were stored
    /// under this name now. Works on a copy that is dropped afterwards.
    fn simulate_template(
        mut self,
        name: Option<String>,
        body: Option<Value>,
        streams: impl FnOnce() -> Result<Vec<String>>,
    ) -> Result<Value> {
        let id = match (name, body) {
            (None, None) => return Err(invalid("expected a template name or a definition")),
            (Some(name), None) => name,
            (Some(name), Some(value)) => {
                self.insert_index(name.clone(), &value)?;
                name
            }
            (None, Some(value)) => {
                let template = Template::parse(&value)?;
                // No stored template can have an empty name.
                template.distinct(&self.indices, "")?;
                self.indices.insert(String::new(), Arc::new(template));
                String::new()
            }
        };
        let template = self
            .indices
            .get(&id)
            .ok_or_else(|| invalid("cannot simulate a missing index template"))?;
        for stream in streams()? {
            self.stream_winner(&stream)?;
        }
        self.preview(&id, template)
    }

    fn preview(&self, id: &str, winner: &Template) -> Result<Value> {
        let schema = winner.resolve(&self.components)?;
        // At most 256 mapped fields and 63 other templates, each with at
        // most 16 bounded patterns. No dependent definitions are expanded.
        let overlapping: Vec<_> = self
            .indices
            .iter()
            .filter(|(key, other)| *key != id && winner.overlaps(other))
            .map(|(key, other)| json!({"name":key,"index_patterns":other.patterns}))
            .collect();
        Ok(
            json!({"template":{"settings":{},"mappings":query::describe(&schema),"aliases":{}},
            "overlapping":overlapping}),
        )
    }

    fn insert_index(&mut self, name: String, value: &Value) -> Result<()> {
        let template = Template::parse(value)?;
        template.resolve(&self.components)?;
        template.insert(&mut self.indices, name)
    }

    fn edit(&mut self, kind: Kind, name: String, method: Method, bytes: &[u8]) -> Result<()> {
        match (kind, method) {
            (Kind::Index, Method::PUT | Method::POST) => {
                self.insert_index(name, &parse_json(bytes)?)?
            }
            (Kind::Index, Method::DELETE) => {
                self.indices.remove(&name).ok_or_else(|| kind.missing())?;
            }
            (Kind::Component, Method::PUT | Method::POST) => {
                if self.components.len() >= MAX && !self.components.contains_key(&name) {
                    return Err(invalid("expected at most 64 named component templates"));
                }
                self.components
                    .insert(name.clone(), Arc::new(component(&parse_json(bytes)?)?));
                // Check affected templates only. Never publish a component
                // that invalidates even a lower-priority dependent mapping.
                for t in self
                    .indices
                    .values()
                    .filter(|t| t.references.contains(&name))
                {
                    t.resolve(&self.components)?;
                }
            }
            (Kind::Component, Method::DELETE) => {
                if self.indices.values().any(|t| t.references.contains(&name)) {
                    return Err(invalid("cannot remove a component template in use"));
                }
                self.components
                    .remove(&name)
                    .ok_or_else(|| kind.missing())?;
            }
            (Kind::Legacy, Method::PUT | Method::POST) => {
                if self.legacy.len() >= MAX && !self.legacy.contains_key(&name) {
                    return Err(invalid("expected at most 64 named older templates"));
                }
                let template = Legacy::parse(&parse_json(bytes)?)?;
                self.legacy.insert(name, Arc::new(template));
            }
            (Kind::Legacy, Method::DELETE) => {
                self.legacy.remove(&name).ok_or_else(|| kind.missing())?;
            }
            _ => return Err(invalid("unsupported template request")),
        }
        Ok(())
    }

    // Materialize at most one normalized definition at a time during persistence.
    fn entries<'a>(
        &'a self,
        kind: Kind,
        name: Option<&'a str>,
    ) -> Box<dyn Iterator<Item = (&'a String, Value)> + 'a> {
        match kind {
            Kind::Index => Box::new(
                self.indices
                    .iter()
                    .filter(move |(key, _)| name.is_none_or(|n| n == *key))
                    .map(|(key, item)| (key, item.definition())),
            ),
            Kind::Legacy => Box::new(
                self.legacy
                    .iter()
                    .filter(move |(key, _)| name.is_none_or(|n| n == *key))
                    .map(|(key, item)| (key, item.definition())),
            ),
            Kind::Component => Box::new(
                self.components
                    .iter()
                    .filter(move |(key, _)| name.is_none_or(|n| n == *key))
                    .map(|(key, schema)| {
                        (
                            key,
                            json!({"template":{"mappings":query::describe(schema)}}),
                        )
                    }),
            ),
        }
    }
}

impl Templates {
    pub fn load(dir: &std::path::Path) -> std::result::Result<Self, Failure> {
        let mut data = StateData::default();
        for (name, value) in Kind::Component.load(dir)? {
            data.components.insert(
                name,
                Arc::new(component(&value).map_err(|_| "invalid component template file")?),
            );
        }
        for (name, value) in Kind::Index.load(dir)? {
            data.insert_index(name, &value)
                .map_err(|_| "invalid index template file")?;
        }
        for (name, value) in Kind::Legacy.load(dir)? {
            let template = Legacy::parse(&value).map_err(|_| "invalid older template file")?;
            data.legacy.insert(name, Arc::new(template));
        }
        Ok(Self(RwLock::new(data)))
    }
    pub fn resolve(&self, name: &str) -> Result<Option<query::Schema>> {
        let data = self.0.read().map_err(|_| ApiError::internal())?;
        let Some((_, t)) = data.winner(name) else {
            return data.layered(name);
        };
        if t.stream {
            return Err(invalid(
                "a data stream template cannot create a regular index",
            ));
        }
        t.resolve(&data.components).map(Some)
    }
    pub fn resolve_stream(&self, name: &str) -> Result<(String, query::Schema)> {
        let data = self.0.read().map_err(|_| ApiError::internal())?;
        let (id, t) = data.stream_winner(name)?;
        Ok((id.clone(), t.resolve(&data.components)?))
    }

    fn lookup(&self, kind: Kind, name: Option<&str>) -> Result<(StatusCode, Json<Value>)> {
        let data = self.0.read().map_err(|_| ApiError::internal())?;
        if kind == Kind::Legacy {
            let found: serde_json::Map<_, _> = data
                .entries(kind, name)
                .map(|(key, item)| (key.clone(), item))
                .collect();
            // OpenSearch answers an unknown name with 404 and no error.
            let status = if name.is_some() && found.is_empty() {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            };
            return Ok((status, Json(Value::Object(found))));
        }
        let (plural, singular) = match kind {
            Kind::Index => ("index_templates", "index_template"),
            _ => ("component_templates", "component_template"),
        };
        let rows: Vec<_> = data
            .entries(kind, name)
            .map(|(key, item)| json!({"name":key,(singular):item}))
            .collect();
        if name.is_some() && rows.is_empty() {
            return Err(kind.missing());
        }
        let mut response = json!({});
        response[plural] = Value::Array(rows);
        Ok((StatusCode::OK, Json(response)))
    }
}

fn routes_for(kind: Kind, path: &str) -> Router<Arc<Catalog>> {
    Router::new()
        .route(path, get(handle).layer(DefaultBodyLimit::max(1024)))
        .route(
            &format!("{path}/{{name}}"),
            get(handle)
                .post(handle)
                .put(handle)
                .delete(handle)
                .layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .layer(axum::Extension(kind))
}
pub(super) fn routes() -> Router<Arc<Catalog>> {
    routes_for(Kind::Index, "/_index_template")
        .merge(routes_for(Kind::Component, "/_component_template"))
        .merge(routes_for(Kind::Legacy, "/_template"))
        .route(
            "/_index_template/_simulate_index/{name}",
            post(simulate).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_index_template/_simulate",
            post(simulate_template).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/_index_template/_simulate/{name}",
            post(simulate_template).layer(DefaultBodyLimit::max(128 * 1024)),
        )
}

/// The index templates as rows. Components are not listed, as in OpenSearch.
pub(super) async fn cat(
    State(c): State<Arc<Catalog>>,
    Path(mut path): Path<BTreeMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    let name = path.remove("name");
    if headers.contains_key("origin")
        || !body.is_empty()
        || name.as_deref().is_some_and(|name| !valid_name(name))
    {
        return Err(invalid(
            "expected local CAT templates with at most one exact name and no body",
        ));
    }
    let columns = super::cat::Table::Templates.columns(&options)?;
    let _slot = admission(&c.slots, &c.waiting, false).await?;
    let data = c.templates.0.read().map_err(|_| ApiError::internal())?;
    let list = |names: &[String]| format!("[{}]", names.join(", "));
    let index = data.indices.iter().map(|(key, item)| {
        // An index template has no version of its own here.
        let (order, parts) = (item.priority.to_string(), list(&item.references));
        (key, list(&item.patterns), order, None, parts)
    });
    let older = data.legacy.iter().map(|(key, item)| {
        let version = item.version.map(|n| n.to_string());
        let order = item.order.to_string();
        (key, list(&item.patterns), order, version, String::new())
    });
    let rows = index
        .chain(older)
        .filter(|row| name.as_ref().is_none_or(|name| name == row.0))
        .map(|(key, patterns, order, version, parts)| {
            let row = columns.iter().map(|&(label, column)| {
                let value = match column {
                    "name" => json!(key),
                    "index_patterns" => json!(patterns),
                    "order" => json!(order),
                    "composed_of" => json!(parts),
                    _ => json!(version),
                };
                (label.to_owned(), value)
            });
            Value::Object(row.collect())
        })
        .collect();
    Ok(Json(Value::Array(rows)))
}

async fn simulate(
    State(c): State<Arc<Catalog>>,
    Path(name): Path<String>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    if !valid_name(&name) || !body.is_empty() || options.is_some() || headers.contains_key("origin")
    {
        return Err(invalid(
            "expected a local index name without parameters or body",
        ));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let data = c.templates.0.read().map_err(|_| ApiError::internal())?;
        Ok(Json(data.simulate(&name)?))
    })
    .await
    .map_err(|_| ApiError::internal())?
}

async fn simulate_template(
    State(c): State<Arc<Catalog>>,
    Path(mut path): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    let name = path.remove("name");
    if options.is_some()
        || headers.contains_key("origin")
        || name.as_deref().is_some_and(|name| !valid_name(name))
    {
        return Err(invalid(
            "expected at most one exact template name without parameters",
        ));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let body = (!body.is_empty()).then(|| parse_json(&body)).transpose()?;
        let data = c
            .templates
            .0
            .read()
            .map_err(|_| ApiError::internal())?
            .clone();
        Ok(Json(
            data.simulate_template(name, body, || c.stream_names())?,
        ))
    })
    .await
    .map_err(|_| ApiError::internal())?
}

async fn handle(
    State(c): State<Arc<Catalog>>,
    axum::Extension(kind): axum::Extension<Kind>,
    Path(params): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    method: Method,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>)> {
    let name = params.get("name").cloned();
    if headers.contains_key("origin")
        || options.is_some()
        || name.as_deref().is_some_and(|s| !valid_name(s))
        || (!matches!(method, Method::PUT | Method::POST) && !body.is_empty())
    {
        return Err(invalid("unsupported template request"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if matches!(method, Method::GET | Method::HEAD) {
            return c.templates.lookup(kind, name.as_deref());
        }
        let name = name.ok_or_else(|| kind.missing())?;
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
        next.edit(kind, name, method, &body)?;
        // Every candidate mapping was validated during edit or load. Check
        // coverage without cloning a composed mapping per existing stream.
        if kind == Kind::Index {
            for stream in c.stream_names()? {
                next.stream_winner(&stream)?;
            }
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&c.dir)?;
        // Stream one definition at a time to keep the staging footprint bounded.
        {
            let mut out = BufWriter::new(&mut tmp);
            out.write_all(b"{")?;
            for (i, (key, item)) in next.entries(kind, None).enumerate() {
                if i != 0 {
                    out.write_all(b",")?;
                }
                serde_json::to_writer(&mut out, key).map_err(|_| ApiError::internal())?;
                out.write_all(b":")?;
                serde_json::to_writer(&mut out, &item).map_err(|_| ApiError::internal())?;
            }
            out.write_all(b"}")?;
            out.flush()?;
        }
        if tmp.as_file().metadata()?.len() > MAX_BYTES {
            return Err(invalid("template catalog too large"));
        }
        tmp.as_file().sync_all()?;
        let mut current = c.templates.0.write().map_err(|_| ApiError::internal())?;
        tmp.persist(c.dir.join(kind.file())).map_err(|e| e.error)?;
        *current = next;
        sync_directory(&c.dir)?;
        Ok((StatusCode::OK, Json(json!({"acknowledged":true}))))
    })
    .await
    .map_err(|_| ApiError::internal())?
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    #[test]
    fn priority_wins_before_index_kind() {
        let mut state = StateData::default();
        let mut definition = json!({"index_patterns":["events-*"],"priority":5,"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"}}}}});
        state
            .insert_index("logs".into(), &definition)
            .unwrap_or_else(|e| panic!("{}", e.2));
        definition.as_object_mut().unwrap().remove("data_stream");
        definition["priority"] = json!(10);
        definition["index_patterns"] = json!(["events-special"]);
        state
            .insert_index("special".into(), &definition)
            .unwrap_or_else(|e| panic!("{}", e.2));
        let catalog = Templates(RwLock::new(state));
        let (id, fields) = catalog
            .resolve_stream("events-a")
            .unwrap_or_else(|e| panic!("{}", e.2));
        assert_eq!(id, "logs");
        assert_eq!(fields["@timestamp"], rustsearch_core::FieldType::Date);
        assert!(catalog.resolve("events-a").is_err());
        assert!(catalog.resolve_stream("events-special").is_err());
        assert!(
            catalog
                .resolve("events-special")
                .unwrap_or_else(|e| panic!("{}", e.2))
                .is_some()
        );
        assert!(catalog.resolve_stream("missing").is_err());
    }
}
