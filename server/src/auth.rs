//! CLI trust boundary. Grant exact paths and methods, never a URL prefix.
#[path = "auth/identity.rs"]
pub mod identity;
#[path = "auth/physical.rs"]
mod physical;
#[path = "trail.rs"]
pub mod trail;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};
use subtle::ConstantTimeEq;

struct Key {
    /// Tells the sessions of one token from those of another.
    owner: usize,
    token: [u8; 64],
    role: Role,
    /// How the audit trail names this grant: its name or its line.
    caller: Arc<str>,
}
const ADMISSION: &str = "/_rustsearch/admission";

/// Search and count on one index. With a condition, only documents whose
/// field holds one exact value: the server adds it to every query.
struct Filter {
    index: String,
    condition: Option<(String, String)>,
    // With a list, hits show only these fields and a query or sort may
    // name no other. Without one, every field is visible.
    visible: Option<Vec<String>>,
    /// Whether the listed fields of an existing document may be changed.
    edits: bool,
}

/// What a filtered request asks for, which decides how its reply is cut.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asked {
    /// A search or count with these keys in its body.
    Query(&'static [&'static str]),
    /// One document with its metadata, one bare source, or a list of IDs.
    Document,
    Source,
    Documents,
    /// A change of listed fields in one document.
    Edit,
}

fn plain_field(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.".contains(&c))
        && !text.starts_with(['_', '.'])
        && !text.ends_with('.')
}

impl Filter {
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, ':');
        let (index, field, value) = (parts.next()?, parts.next()?, parts.next()?);
        let plain = |text: &str, extra: &[u8]| {
            (1..=64).contains(&text.len())
                && text
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
        };
        (valid_index(index) && plain_field(field) && plain(value, b"_.-")).then(|| Self {
            index: index.into(),
            condition: Some((field.into(), value.into())),
            visible: None,
            edits: false,
        })
    }

    /// The same grant with `${CLAIM}` in the place of the value. Returns the
    /// claim name with the grant that `bind` completes per token.
    fn template(text: &str) -> Option<(&str, &str)> {
        let (scope, claim) = text.rsplit_once(":${")?;
        let claim = claim.strip_suffix('}')?;
        let plain = (1..=64).contains(&claim.len())
            && claim
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c));
        (plain && Self::parse(&format!("{scope}:x")).is_some()).then_some((scope, claim))
    }

    /// The value comes from a verified token. It is compared as one exact
    /// term and never parsed, so any printable text is safe here.
    fn bind(scope: &str, value: &str) -> Option<Self> {
        if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
            return None;
        }
        let mut filter = Self::parse(&format!("{scope}:x"))?;
        filter.condition.as_mut()?.1 = value.into();
        Some(filter)
    }

    /// Every document of the index, with a mandatory list of visible fields.
    fn view(index: &str, list: &str) -> Option<Self> {
        valid_index(index)
            .then(|| Self {
                index: index.into(),
                condition: None,
                visible: None,
                edits: false,
            })?
            .show(list)
    }

    /// A view, or a filter when the scope holds a condition, that may also
    /// change the listed fields.
    fn edit(scope: &str, list: &str) -> Option<Self> {
        match scope.contains(':') {
            true => Self::parse(scope)?.show(list),
            false => Self::view(scope, list),
        }?
        .editable()
    }

    /// The condition decides who a document belongs to. A list that reaches
    /// its field would let the token give documents away, so it is refused.
    fn editable(mut self) -> Option<Self> {
        let below = |field: &str, above: &str| {
            field
                .strip_prefix(above)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        };
        if let (Some((field, _)), Some(visible)) = (&self.condition, &self.visible)
            && visible
                .iter()
                .any(|name| below(name, field) || below(field, name))
        {
            return None;
        }
        self.edits = true;
        Some(self)
    }

    /// Whether a partial document sets listed fields only. An object on the
    /// way to one must lead there, because an empty one could still replace
    /// what is stored.
    fn sets(&self, doc: &serde_json::Value, prefix: &str) -> bool {
        let (Some(fields), Some(visible)) = (doc.as_object(), &self.visible) else {
            return false;
        };
        !fields.is_empty()
            && fields.iter().all(|(key, value)| {
                let path = format!("{prefix}{key}");
                visible.contains(&path) || self.sets(value, &format!("{path}."))
            })
    }

    /// Limit the grant to a comma-separated list of 1 to 32 distinct fields.
    fn show(mut self, list: &str) -> Option<Self> {
        let names: Vec<String> = list.split(',').map(str::to_owned).collect();
        let distinct = names
            .iter()
            .enumerate()
            .all(|(at, name)| !names[..at].contains(name));
        (names.len() <= 32 && distinct && names.iter().all(|name| plain_field(name))).then(|| {
            self.visible = Some(names);
            self
        })
    }

    /// Whether a query or a sort may name this field.
    fn names(&self, field: &str) -> bool {
        self.visible.as_ref().is_none_or(|visible| {
            let base = field.strip_suffix(".keyword").unwrap_or(field);
            field == "_id" || visible.iter().any(|name| name == field || name == base)
        })
    }

    /// A query on a hidden field would tell its value by what matches, and
    /// a sort on one would return it.
    fn within(&self, asked: &serde_json::Value, sort: Option<&serde_json::Value>) -> bool {
        use serde_json::Value;
        if self.visible.is_none() {
            return true;
        }
        let clause = |clause: &Value| -> bool {
            let Some((kind, body)) = clause.as_object().and_then(|c| c.iter().next()) else {
                return false;
            };
            match (kind.as_str(), body) {
                ("match_all", _) => true,
                ("multi_match", body) => {
                    body.get("fields")
                        .and_then(Value::as_array)
                        .is_some_and(|fields| {
                            !fields.is_empty()
                                && fields.iter().all(|field| {
                                    field.as_str().is_some_and(|field| {
                                        self.names(field.split('^').next().unwrap_or(field))
                                    })
                                })
                        })
                }
                // Here a boost stands next to the field.
                ("terms", Value::Object(fields)) if fields.len() == 2 => {
                    fields.get("boost").is_some_and(Value::is_number)
                        && (fields.keys()).all(|field| field == "boost" || self.names(field))
                }
                (_, Value::Object(fields)) => fields.keys().all(|field| self.names(field)),
                _ => false,
            }
        };
        let queried = match asked.get("bool") {
            Some(Value::Object(groups)) => groups
                .iter()
                .filter(|(name, _)| *name != "minimum_should_match")
                .all(|(_, clauses)| match clauses {
                    Value::Array(list) => list.iter().all(&clause),
                    one => clause(one),
                }),
            Some(_) => false,
            None => clause(asked),
        };
        let key = |entry: &Value| match entry {
            Value::String(name) => matches!(name.as_str(), "_score" | "_doc") || self.names(name),
            Value::Object(entry) if entry.len() == 1 => entry
                .keys()
                .all(|name| matches!(name.as_str(), "_score" | "_doc") || self.names(name)),
            _ => false,
        };
        queried
            && match sort {
                None => true,
                Some(Value::Array(keys)) => keys.iter().all(key),
                Some(one) => key(one),
            }
    }

    /// Aggregations run on the matching documents only. Each kind and option
    /// is listed here, because one that is not could name another field or
    /// look beyond those documents.
    fn measures(&self, aggs: &serde_json::Value) -> bool {
        use serde_json::Value;
        let field = |options: &serde_json::Map<String, Value>| {
            options
                .get("field")
                .and_then(Value::as_str)
                .is_some_and(|field| field != "_id" && self.names(field))
        };
        let one = |agg: &Value| -> Option<bool> {
            let spec = agg.as_object()?;
            let mut kind = None;
            for (key, value) in spec {
                if matches!(key.as_str(), "aggs" | "aggregations") {
                    if !self.measures(value) {
                        return Some(false);
                    }
                } else if kind.replace((key.as_str(), value.as_object()?)).is_some() {
                    return Some(false);
                }
            }
            let (kind, options) = kind?;
            let allowed: &[&str] = match kind {
                "filter" => {
                    let clause = Value::Object(options.clone());
                    return Some(
                        options.len() == 1
                            && options.contains_key("term")
                            && self.within(&clause, None),
                    );
                }
                "terms" => &["field", "size"],
                "min" | "max" | "sum" | "avg" | "stats" | "value_count" | "cardinality" => {
                    &["field"]
                }
                "histogram" => &["field", "interval", "min_doc_count", "extended_bounds"],
                "date_histogram" => &[
                    "field",
                    "calendar_interval",
                    "fixed_interval",
                    "time_zone",
                    "min_doc_count",
                ],
                _ => return Some(false),
            };
            Some(field(options) && options.keys().all(|key| allowed.contains(&key.as_str())))
        };
        aggs.as_object()
            .is_some_and(|named| named.values().all(|agg| one(agg).unwrap_or(false)))
    }

    fn route(&self, method: &Method, path: &str) -> Option<Asked> {
        let action = path.strip_prefix('/')?.strip_prefix(self.index.as_str())?;
        if !matches!(*method, Method::GET | Method::POST) {
            return None;
        }
        // Nothing that reads beyond the matching documents is accepted:
        // no suggestions, vectors, cursors or pipelines.
        match action {
            "/_search" => {
                return Some(Asked::Query(&[
                    "query",
                    "size",
                    "from",
                    "sort",
                    "_source",
                    "track_total_hits",
                    "search_after",
                    "aggs",
                    "aggregations",
                ]));
            }
            "/_count" => return Some(Asked::Query(&["query"])),
            _ => {}
        }
        // HEAD stays out, because its length would tell that of hidden fields.
        if action == "/_mget" {
            return Some(Asked::Documents);
        }
        let (kind, id) = action.strip_prefix('/')?.split_once('/')?;
        match kind {
            "_update" if self.edits && *method == Method::POST => {
                (!id.is_empty() && !id.contains('/')).then_some(Asked::Edit)
            }
            _ if *method != Method::GET || id.is_empty() || id.contains('/') => None,
            "_doc" => Some(Asked::Document),
            "_source" => Some(Asked::Source),
            _ => None,
        }
    }

    /// Add the grant's condition to the caller's query. None refuses the body.
    fn confine(&self, body: &[u8], asked: Asked) -> Option<Vec<u8>> {
        use serde_json::{Value, json};
        let allowed = match asked {
            Asked::Query(allowed) => allowed,
            Asked::Document | Asked::Source => return body.is_empty().then(Vec::new),
            Asked::Edit => {
                let request: serde_json::Map<String, Value> = serde_json::from_slice(body).ok()?;
                let sets = |doc| self.sets(doc, "");
                // Written again, so that a repeated key cannot hide a change.
                return (request.len() == 1 && request.get("doc").is_some_and(sets))
                    .then(|| serde_json::to_vec(&request).ok())
                    .flatten();
            }
            Asked::Documents => {
                let request: serde_json::Map<String, Value> = serde_json::from_slice(body).ok()?;
                return (request.len() == 1 && request.contains_key("ids")).then(|| body.to_vec());
            }
        };
        let mut request = if body.iter().all(u8::is_ascii_whitespace) {
            serde_json::Map::new()
        } else {
            match serde_json::from_slice(body).ok()? {
                Value::Object(request) => request,
                _ => return None,
            }
        };
        if request.keys().any(|key| !allowed.contains(&key.as_str())) {
            return None;
        }
        let asked = request
            .remove("query")
            .unwrap_or_else(|| json!({"match_all": {}}));
        if !self.within(&asked, request.get("sort"))
            || !["aggs", "aggregations"]
                .iter()
                .filter_map(|key| request.get(*key))
                .all(|aggs| self.measures(aggs))
        {
            return None;
        }
        let term = self
            .condition
            .as_ref()
            .map(|(field, value)| json!({"term": {(field.as_str()): value}}));
        // The parser accepts one flat boolean query, so the condition joins
        // the caller's own filters instead of wrapping them.
        let query = match asked
            .as_object()
            .filter(|query| query.len() == 1)?
            .get("bool")
        {
            None => {
                if !plain_clause(&asked) {
                    return None;
                }
                match term {
                    Some(term) => json!({"bool": {"must": [asked], "filter": [term]}}),
                    None => asked,
                }
            }
            Some(Value::Object(groups)) => {
                let mut groups = groups.clone();
                let mut filter = Vec::new();
                for (name, clauses) in &groups {
                    let clauses = match (name.as_str(), clauses) {
                        ("minimum_should_match", _) => continue,
                        ("must" | "filter" | "must_not" | "should", Value::Array(list)) => {
                            list.iter().collect()
                        }
                        ("must" | "filter" | "must_not" | "should", one) => vec![one],
                        _ => return None,
                    };
                    if !clauses.iter().all(|clause| plain_clause(clause)) {
                        return None;
                    }
                    if name == "filter" {
                        filter = clauses.into_iter().cloned().collect();
                    }
                }
                // A filter makes optional clauses optional. Keep the caller's
                // meaning: without must or filter, one of them had to match.
                if groups.contains_key("should")
                    && !["must", "filter", "minimum_should_match"]
                        .iter()
                        .any(|name| groups.contains_key(*name))
                {
                    groups.insert("minimum_should_match".into(), json!(1));
                }
                if let Some(term) = term {
                    filter.push(term);
                    groups.insert("filter".into(), Value::Array(filter));
                }
                json!({"bool": groups})
            }
            Some(_) => return None,
        };
        request.insert("query".into(), query);
        serde_json::to_vec(&request).ok()
    }
}

/// One query on the fields of a single document, without term expansion.
/// Joins and patterns could report on documents outside the grant.
fn plain_clause(clause: &serde_json::Value) -> bool {
    fn expands(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Object(fields) => fields
                .iter()
                .any(|(name, value)| name == "fuzziness" || expands(value)),
            serde_json::Value::Array(items) => items.iter().any(expands),
            _ => false,
        }
    }
    clause.as_object().is_some_and(|fields| {
        fields.len() == 1
            && fields.keys().all(|kind| {
                matches!(
                    kind.as_str(),
                    "match_all"
                        | "match"
                        | "match_phrase"
                        | "multi_match"
                        | "term"
                        | "terms"
                        | "range"
                )
            })
    }) && !expands(clause)
}

/// Keep the visible fields of a stored document. A listed name keeps its
/// whole value, and objects on the way to one keep only what leads there.
fn project(source: &mut serde_json::Value, prefix: &str, visible: &[String]) {
    use serde_json::Value;
    let Value::Object(fields) = source else {
        return;
    };
    fields.retain(|key, value| {
        let path = format!("{prefix}{key}");
        if visible.contains(&path) {
            return true;
        }
        let deeper = format!("{path}.");
        if !visible.iter().any(|name| name.starts_with(&deeper)) {
            return false;
        }
        let kept = |value: &mut Value| {
            project(value, &deeper, visible);
            value.as_object().is_some_and(|fields| !fields.is_empty())
        };
        match value {
            Value::Object(_) => kept(value),
            Value::Array(items) => {
                items.retain_mut(kept);
                !items.is_empty()
            }
            _ => false,
        }
    });
}

/// Relevance scores depend on how often a term occurs in the whole index.
/// With a list of visible fields, hits also lose every other field.
fn unscored(body: &[u8], visible: Option<&[String]>) -> Option<Vec<u8>> {
    let mut reply: serde_json::Value = serde_json::from_slice(body).ok()?;
    if let Some(hits) = reply.get_mut("hits").and_then(|hits| hits.as_object_mut()) {
        if hits.contains_key("max_score") {
            hits.insert("max_score".into(), serde_json::Value::Null);
        }
        for hit in hits.get_mut("hits")?.as_array_mut()? {
            let hit = hit.as_object_mut()?;
            hit.insert("_score".into(), serde_json::Value::Null);
            if let Some(visible) = visible {
                // Only a search for stored documents is expected here.
                hit.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "_index" | "_id" | "_score" | "_source" | "sort"
                    )
                });
                if let Some(source) = hit.get_mut("_source") {
                    if !source.is_object() {
                        return None;
                    }
                    project(source, "", visible);
                }
            }
        }
    }
    serde_json::to_vec(&reply).ok()
}

/// Cut the reply to a read by ID. The version and revision go as well: they
/// would tell when a hidden field changed.
fn masked(body: &[u8], asked: Asked, visible: Option<&[String]>) -> Option<Vec<u8>> {
    use serde_json::Value;
    let cover = |source: &mut Value| {
        if let Some(visible) = visible {
            project(source, "", visible);
        }
    };
    let cut = |row: &mut Value| -> Option<()> {
        let row = row.as_object_mut()?;
        row.retain(|key, _| matches!(key.as_str(), "_index" | "_id" | "found" | "_source"));
        if let Some(source) = row.get_mut("_source") {
            source.as_object()?;
            cover(source);
        }
        Some(())
    };
    let mut reply: Value = serde_json::from_slice(body).ok()?;
    match asked {
        Asked::Query(_) => return None,
        Asked::Edit => reply
            .as_object_mut()?
            .retain(|key, _| matches!(key.as_str(), "_index" | "_id" | "result")),
        Asked::Source => {
            reply.as_object()?;
            cover(&mut reply);
        }
        Asked::Document => cut(&mut reply)?,
        Asked::Documents => {
            let reply = reply.as_object_mut()?;
            reply.retain(|key, _| key == "docs");
            for row in reply.get_mut("docs")?.as_array_mut()? {
                cut(row)?;
            }
        }
    }
    serde_json::to_vec(&reply).ok()
}

enum Role {
    Filtered(Filter),
    Source(rustsearch_server::SourceGrant),
    Admin,
    Monitor,
    Scoped {
        read: Vec<String>,
        write: Vec<String>,
    },
}

/// Who may do what. A request keeps the grants it started with.
#[derive(Default)]
struct Grants {
    keys: Option<Vec<Key>>,
    provider: Option<Arc<identity::Provider>>,
}

type Shared = Arc<RwLock<Arc<Grants>>>;

pub struct Access {
    grants: Grants,
    trail: Option<Arc<trail::Trail>>,
}

/// Reads the grant files of a running server again.
pub struct Reloader {
    grants: Shared,
    trail: Option<Arc<trail::Trail>>,
    auth: Option<PathBuf>,
    identity: Option<PathBuf>,
    /// The next session owner. A number is never given to a second token,
    /// or a new token could continue the sessions of a revoked one.
    next: usize,
}

impl Reloader {
    /// Replace all grants, or keep them all when a file is not valid.
    pub async fn reload(&mut self) -> Result<(), &'static str> {
        let loaded = Access::load(self.auth.as_deref()).and_then(|access| match &self.identity {
            Some(file) => access.with_identity_file(file),
            None => Ok(access),
        });
        if let Some(trail) = &self.trail {
            let record = trail::Record {
                event: "reload",
                method: "-",
                status: Some(if loaded.is_ok() { 200 } else { 400 }),
                ..Default::default()
            };
            // Nobody gains or loses access without a record of it.
            trail
                .record(record)
                .await
                .ok_or("the audit trail could not be written")?;
        }
        let mut grants = loaded?.grants;
        let mut current = self.grants.write().map_err(|_| "grants are unavailable")?;
        let known = current.keys.as_deref().unwrap_or_default();
        for key in grants.keys.iter_mut().flatten() {
            key.owner = match known.iter().find(|old| old.token == key.token) {
                Some(old) => old.owner,
                None => {
                    self.next += 1;
                    self.next - 1
                }
            };
        }
        // A reload never waits for the provider, or revoking a local token
        // would depend on it.
        if let (Some(next), Some(old)) = (&grants.provider, &current.provider) {
            next.inherit(old);
        }
        *current = Arc::new(grants);
        Ok(())
    }

    fn provider(&self) -> Option<Arc<identity::Provider>> {
        self.grants.read().ok()?.provider.clone()
    }

    /// Continue the audit trail in a new file when its file was moved away.
    #[allow(dead_code)]
    pub async fn rotate(&self) -> Result<bool, &'static str> {
        match &self.trail {
            Some(trail) => trail.rotate().await,
            None => Ok(false),
        }
    }

    /// Where the keys of the provider are published, if they are.
    #[allow(dead_code)] // The CLI reads it, tests of one file do not.
    pub fn published(&self) -> Option<identity::Source> {
        self.provider()?.source().cloned()
    }

    /// Replace the keys of the provider by a published set, or by none.
    /// Tells whether that changed anything.
    #[allow(dead_code)]
    pub async fn publish(&mut self, set: Option<&str>) -> Result<bool, &'static str> {
        const UNUSABLE: &str =
            "the published set holds no usable or more than 16 signing keys, or one kid twice";
        let provider = self.provider().ok_or("there is no provider")?;
        if let Some(set) = set
            && !provider.differs(set).ok_or(UNUSABLE)?
        {
            return Ok(false);
        }
        if let Some(trail) = &self.trail {
            let record = trail::Record {
                event: "keys",
                method: "-",
                status: Some(200),
                ..Default::default()
            };
            trail
                .record(record)
                .await
                .ok_or("the audit trail could not be written")?;
        }
        provider.publish(set).ok_or(UNUSABLE)?;
        Ok(true)
    }
}

impl Access {
    pub fn load(path: Option<&Path>) -> Result<Self, &'static str> {
        let Some(path) = path else {
            return Ok(Self {
                grants: Grants::default(),
                trail: None,
            });
        };
        let text = read_private_file(path)?;
        let mut keys: Vec<Key> = Vec::new();
        const INVALID: &str = "invalid auth file, expected unique 64-character lowercase hex tokens followed by admin, monitor, source:INDEX:ID:FIELDS, filter:INDEX:FIELD:VALUE with optional fields:LIST, view:INDEX, edit:INDEX or edit:INDEX:FIELD:VALUE with fields:LIST that leaves FIELD out or read:INDEX / write:INDEX grants and an optional unique name:LABEL";
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let mut fields = line.split_ascii_whitespace();
            let token: [u8; 64] = fields
                .next()
                .ok_or(INVALID)?
                .as_bytes()
                .try_into()
                .map_err(|_| INVALID)?;
            if !token
                .iter()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
                || keys.len() >= 128
                || keys.iter().any(|k| k.token == token)
            {
                return Err(INVALID);
            }
            // An optional last field names the grant for the audit trail.
            let mut fields: Vec<&str> = fields.collect();
            let name = match fields.last().and_then(|last| last.strip_prefix("name:")) {
                Some(name) => {
                    fields.pop();
                    let plain = (1..=32).contains(&name.len())
                        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                        && name.bytes().all(|c| {
                            c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c)
                        });
                    if !plain
                        || name.starts_with("line-")
                        || keys.iter().any(|k| &*k.caller == name)
                    {
                        return Err(INVALID);
                    }
                    Arc::from(name)
                }
                None => Arc::from(format!("line-{}", keys.len() + 1)),
            };
            let mut fields = fields.into_iter();
            let first = fields.next().ok_or(INVALID)?;
            let role = match first {
                value if value.starts_with("filter:") => {
                    let filter = Filter::parse(&value[7..]).ok_or(INVALID)?;
                    let filter = match fields.next() {
                        None => filter,
                        Some(list) => list
                            .strip_prefix("fields:")
                            .and_then(|list| filter.show(list))
                            .ok_or(INVALID)?,
                    };
                    if fields.next().is_some() {
                        return Err(INVALID);
                    }
                    Role::Filtered(filter)
                }
                value if value.starts_with("view:") => {
                    let list = fields.next().and_then(|list| list.strip_prefix("fields:"));
                    if fields.next().is_some() {
                        return Err(INVALID);
                    }
                    Role::Filtered(Filter::view(&value[5..], list.ok_or(INVALID)?).ok_or(INVALID)?)
                }
                value if value.starts_with("edit:") => {
                    let list = fields.next().and_then(|list| list.strip_prefix("fields:"));
                    if fields.next().is_some() {
                        return Err(INVALID);
                    }
                    Role::Filtered(Filter::edit(&value[5..], list.ok_or(INVALID)?).ok_or(INVALID)?)
                }
                value if value.starts_with("source:") => {
                    if fields.next().is_some() {
                        return Err(INVALID);
                    }
                    Role::Source(rustsearch_server::SourceGrant::parse(&value[7..]).ok_or(INVALID)?)
                }
                "admin" | "monitor" => {
                    if fields.next().is_some() {
                        return Err(INVALID);
                    }
                    if first == "admin" {
                        Role::Admin
                    } else {
                        Role::Monitor
                    }
                }
                _ => {
                    let (mut read, mut write) = (vec![], vec![]);
                    for grant in std::iter::once(first).chain(fields) {
                        let (scope, index) = grant.split_once(':').ok_or(INVALID)?;
                        if !valid_index(index) {
                            return Err(INVALID);
                        }
                        match scope {
                            "read" => read.push(index.into()),
                            "write" => write.push(index.into()),
                            _ => return Err(INVALID),
                        }
                    }
                    Role::Scoped { read, write }
                }
            };
            keys.push(Key {
                owner: keys.len(),
                token,
                role,
                caller: name,
            });
        }
        if keys.is_empty() {
            return Err(INVALID);
        }
        Ok(Self {
            grants: Grants {
                keys: Some(keys),
                provider: None,
            },
            trail: None,
        })
    }

    /// Record every request in a durable trail before it runs.
    pub fn audited(mut self, trail: trail::Trail) -> Self {
        self.trail = Some(Arc::new(trail));
        self
    }

    /// The private key that signs the trail, with the rules of an auth file.
    pub fn audit_signer(path: &Path) -> Result<trail::Signer, &'static str> {
        trail::Signer::parse(&read_private_file(path).map_err(
            |_| "audit key must be a readable regular file with mode 0600, see --create-audit-key",
        )?)
    }

    /// Also accept tokens from an external identity provider. Without an
    /// auth file this turns authentication on with provider tokens only.
    pub fn with_identity_file(mut self, path: &Path) -> Result<Self, &'static str> {
        const INVALID: &str = "invalid identity file, expected issuer, audience, an optional claim, 1 to 16 public ES256 or RS256 keys with unique kid, or keys_url with https and keys_ca with an absolute path, and 1 to 64 roles mapping a group to admin, monitor, read:INDEX / write:INDEX grants, view:INDEX, edit:INDEX or edit:INDEX:FIELD:VALUE with fields:LIST that leaves FIELD out or filter:INDEX:FIELD:VALUE with optional fields:LIST, where VALUE may be ${CLAIM}";
        let text = read_private_file(path)?;
        let provider = identity::Provider::parse(&text, |fields| {
            provider_role(fields, |_| Some("x".into())).is_some()
        })
        .ok_or(INVALID)?;
        self.grants.keys.get_or_insert_default();
        self.grants.provider = Some(Arc::new(provider));
        Ok(self)
    }

    /// `tls` tells whether browsers reach this listener with https.
    #[allow(dead_code)] // The CLI uses `reloadable`, tests this.
    pub fn protect(self, router: Router, address: SocketAddr, tls: bool) -> Router {
        self.reloadable(router, address, tls, None, None).0
    }

    /// Like `protect`, with a handle that reads the given files again.
    pub fn reloadable(
        self,
        router: Router,
        address: SocketAddr,
        tls: bool,
        auth: Option<PathBuf>,
        identity: Option<PathBuf>,
    ) -> (Router, Reloader) {
        let next = self.grants.keys.as_ref().map_or(0, Vec::len);
        let grants: Shared = Arc::new(RwLock::new(Arc::new(self.grants)));
        let state = Guard {
            grants: grants.clone(),
            trail: self.trail.clone(),
            listener: Listener { address, tls },
        };
        let reloader = Reloader {
            grants,
            trail: self.trail,
            auth,
            identity,
            next,
        };
        let router = router.layer(middleware::from_fn_with_state(Arc::new(state), authorize));
        (router, reloader)
    }
}

#[cfg(unix)]
fn read_private_file(path: &Path) -> Result<String, &'static str> {
    use std::{fs, io::Read, os::unix::fs::MetadataExt};
    const ERROR: &str = "auth file must be a readable regular file with mode 0600, at most 64 KiB";
    let before = fs::symlink_metadata(path).map_err(|_| ERROR)?;
    if !before.is_file() || before.mode() & 0o7777 != 0o600 {
        return Err(ERROR);
    }
    let file = fs::File::open(path).map_err(|_| ERROR)?;
    let opened = file.metadata().map_err(|_| ERROR)?;
    if opened.dev() != before.dev()
        || opened.ino() != before.ino()
        || opened.mode() & 0o7777 != 0o600
    {
        return Err(ERROR);
    }
    let mut text = String::new();
    if file
        .take(65537)
        .read_to_string(&mut text)
        .map_err(|_| ERROR)?
        > 65536
    {
        return Err(ERROR);
    }
    Ok(text)
}

#[cfg(not(unix))]
fn read_private_file(_: &Path) -> Result<String, &'static str> {
    Err("auth file permissions require Unix")
}

fn valid_index(index: &str) -> bool {
    index != "healthz"
        && index.len() <= 128
        && index.starts_with(|c: char| c.is_ascii_alphanumeric())
        && index
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-.".contains(&c))
}

impl Role {
    fn label(&self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Monitor => "monitor",
            Self::Filtered(Filter { edits: true, .. }) => "edit",
            Self::Filtered(Filter {
                condition: None, ..
            }) => "view",
            Self::Filtered(_) => "filter",
            Self::Source(_) => "source",
            Self::Scoped { .. } => "scoped",
        }
    }

    fn permits(&self, method: &Method, path: &str, public: bool) -> bool {
        let (read, write) = match self {
            Self::Admin => return true,
            Self::Filtered(filter) => return filter.route(method, path).is_some(),
            Self::Source(grant) => return method == Method::GET && grant.matches(path),
            Self::Monitor => {
                return path == ADMISSION && matches!(*method, Method::GET | Method::HEAD);
            }
            Self::Scoped { .. } if public => return true,
            Self::Scoped { read, write } => (read, write),
        };
        // Axum percent-decodes path captures. Require a canonical ASCII index
        // before any comparison so the authorized name is unambiguous.
        let mut segments = path.split('/');
        let (Some(""), Some(index)) = (segments.next(), segments.next()) else {
            return false;
        };
        if !valid_index(index) {
            return false;
        }
        let route = (segments.next(), segments.next(), segments.next());
        if segments.next().is_some() {
            return false;
        }
        // Reporting how many documents match a query is a read, and
        // removing or rewriting them is a write.
        if matches!(
            (method, route),
            (
                &Method::POST,
                (Some("_delete_by_query" | "_update_by_query"), None, None)
            )
        ) {
            return [read, write]
                .iter()
                .all(|grants| grants.iter().any(|name| name == index));
        }
        let grants = match (method, route) {
            (&Method::GET, (Some("_mapping"), Some("field"), Some(_)))
            | (&Method::GET, (Some("_settings" | "_setting"), Some(_), None))
            | (
                &Method::GET | &Method::POST,
                (Some("_field_caps" | "_rank_eval" | "_termvectors" | "_mtermvectors"), None, None),
            )
            | (&Method::GET | &Method::POST, (Some("_termvectors"), Some(_), None))
            | (&Method::GET | &Method::POST, (Some("_validate"), Some("query"), None))
            | (
                &Method::GET | &Method::POST,
                (Some("_search" | "_msearch"), Some("template"), None),
            ) => read,
            (
                &Method::GET | &Method::HEAD,
                (None | Some("_mapping" | "_mappings" | "_settings"), None, None),
            )
            | (&Method::GET | &Method::HEAD, (Some("_stats"), Some("docs"), None))
            | (&Method::GET | &Method::HEAD | &Method::POST, (Some("_explain"), Some(_), None))
            | (&Method::GET | &Method::HEAD, (Some("_doc" | "_source"), Some(_), None))
            | (
                &Method::GET | &Method::HEAD | &Method::POST,
                (Some("_search" | "_count" | "_mget" | "_msearch" | "_analyze"), None, None),
            ) => read,
            (&Method::GET | &Method::POST, (Some("_refresh"), None, None))
            | (&Method::POST, (Some("_doc"), None, None))
            | (&Method::POST | &Method::PUT, (Some("_create"), Some(_), None))
            | (&Method::PUT | &Method::POST | &Method::DELETE, (Some("_doc"), Some(_), None))
            | (&Method::POST, (Some("_update"), Some(_), None))
            | (&Method::PUT | &Method::POST, (Some("_bulk"), None, None)) => write,
            _ => return false,
        };
        grants.iter().any(|name| name == index)
    }
}

/// The grants an identity provider group can map to. `claim` looks up one
/// string of the verified token.
fn provider_role(fields: &[&str], claim: impl Fn(&str) -> Option<String>) -> Option<Role> {
    match fields {
        ["admin"] => Some(Role::Admin),
        ["monitor"] => Some(Role::Monitor),
        [] => None,
        [grant, list @ ..] if grant.starts_with("filter:") => {
            let grant = &grant[7..];
            let filter = match Filter::template(grant) {
                Some((scope, name)) => Filter::bind(scope, &claim(name)?)?,
                None => Filter::parse(grant)?,
            };
            Some(Role::Filtered(match list {
                [] => filter,
                [list] => filter.show(list.strip_prefix("fields:")?)?,
                _ => return None,
            }))
        }
        [grant, list] if grant.starts_with("view:") => Some(Role::Filtered(Filter::view(
            &grant[5..],
            list.strip_prefix("fields:")?,
        )?)),
        [grant, list] if grant.starts_with("edit:") => {
            let (grant, list) = (&grant[5..], list.strip_prefix("fields:")?);
            Some(Role::Filtered(match Filter::template(grant) {
                Some((scope, name)) => {
                    Filter::bind(scope, &claim(name)?)?.show(list)?.editable()?
                }
                None => Filter::edit(grant, list)?,
            }))
        }
        _ => {
            let (mut read, mut write) = (vec![], vec![]);
            for grant in fields {
                let (scope, index) = grant.split_once(':')?;
                if !valid_index(index) {
                    return None;
                }
                match scope {
                    "read" => read.push(index.into()),
                    "write" => write.push(index.into()),
                    _ => return None,
                }
            }
            Some(Role::Scoped { read, write })
        }
    }
}

/// Index grants of several groups add up. A filter or view stands alone:
/// joined with any other grant it is ambiguous and refused.
fn granted(identity: &identity::Identity) -> Option<Role> {
    let claim = |name: &str| identity.claim(name);
    let mut distinct: Vec<&Vec<String>> = Vec::new();
    for grants in &identity.grants {
        if grants.iter().any(|field| field == "admin") {
            return Some(Role::Admin);
        }
        if !distinct.contains(&grants) {
            distinct.push(grants);
        }
    }
    if let [only] = distinct.as_slice() {
        let fields: Vec<&str> = only.iter().map(String::as_str).collect();
        return provider_role(&fields, claim);
    }
    // Only plain index grants may be joined.
    let mut fields: Vec<&str> = distinct
        .iter()
        .flat_map(|g| g.iter())
        .map(String::as_str)
        .collect();
    if fields
        .iter()
        .any(|field| !field.starts_with("read:") && !field.starts_with("write:"))
    {
        return None;
    }
    fields.sort_unstable();
    fields.dedup();
    provider_role(&fields, claim)
}

/// A bearer value that is not an auth file token: a provider token.
fn web_token(headers: &HeaderMap) -> Option<&str> {
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = auth.next()?.to_str().ok()?.split_once(' ')?;
    (auth.next().is_none() && scheme.eq_ignore_ascii_case("Bearer") && token.contains('.'))
        .then_some(token)
}

fn bearer(headers: &HeaderMap) -> Option<&[u8]> {
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = auth.next()?.to_str().ok()?.split_once(' ')?;
    (auth.next().is_none() && scheme.eq_ignore_ascii_case("Bearer") && token.len() == 64)
        .then_some(token.as_bytes())
}

#[derive(Clone, Copy)]
pub struct Listener {
    address: SocketAddr,
    tls: bool,
}

fn local_request(req: &Request, listener: Listener) -> bool {
    let Listener { address, tls } = listener;
    let (scheme, default_port) = if tls {
        ("https://", 443)
    } else {
        ("http://", 80)
    };
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let Some(host) = hosts.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if hosts.next().is_some() || req.uri().authority().is_some_and(|a| a.as_str() != host) {
        return false;
    }
    let port = address.port();
    let local = host.parse::<SocketAddr>().is_ok_and(|a| a == address)
        || host
            .strip_prefix("localhost:")
            .and_then(|p| p.parse::<u16>().ok())
            == Some(port)
        || (port == default_port
            && (host == "localhost" || host == "127.0.0.1" || host == "[::1]"));
    if !local {
        return false;
    }
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    origins.next().is_none()
        && origin.to_str().ok().and_then(|s| s.strip_prefix(scheme)) == Some(host)
        && (*req.method() == Method::GET
            || *req.method() == Method::HEAD
            || (*req.method() == Method::POST
                && req
                    .uri()
                    .path()
                    .strip_prefix('/')
                    .and_then(|p| p.strip_suffix("/_search"))
                    .is_some_and(valid_index)))
}

/// What the trail may say about a path: a canonical index name and a
/// route keyword. Document IDs, parameters and unusual names stay out.
fn target(path: &str) -> (Option<String>, Option<String>) {
    let keyword = |segment: &str| {
        (segment.starts_with('_')
            && segment.len() <= 32
            && segment.bytes().all(|c| c.is_ascii_lowercase() || c == b'_'))
        .then(|| segment.to_owned())
    };
    let mut segments = path.split('/').skip(1);
    let first = segments.next().unwrap_or_default();
    if first.starts_with('_') {
        return (None, keyword(first));
    }
    (
        valid_index(first).then(|| first.to_owned()),
        segments.next().and_then(keyword),
    )
}

/// The trail and what is known about the request so far.
struct Audit<'a> {
    trail: &'a trail::Trail,
    record: trail::Record,
}

fn unrecorded(kind: &str, reason: &str) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        axum::Json(serde_json::json!({"error": {"type": kind, "reason": reason}, "status": 500})),
    )
        .into_response()
}

struct Guard {
    grants: Shared,
    trail: Option<Arc<trail::Trail>>,
    listener: Listener,
}

async fn authorize(State(state): State<Arc<Guard>>, req: Request, next: Next) -> Response {
    let Ok(access) = state.grants.read().map(|grants| grants.clone()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut audit = state.trail.as_ref().map(|trail| {
        let (index, action) = target(req.uri().path());
        Audit {
            trail,
            record: trail::Record {
                method: trail::method(req.method()),
                index,
                action,
                ..Default::default()
            },
        }
    });
    let mut response = authorize_request(&access, state.listener, req, next, audit.as_mut()).await;
    if let Some(Audit { trail, mut record }) = audit {
        // The outcome is on disk before the caller learns it.
        record.event = if record.request.is_some() {
            "response"
        } else {
            "denied"
        };
        record.status = Some(response.status().as_u16());
        let ran = record.request.is_some();
        if trail.record(record).await.is_none() {
            response = if ran {
                unrecorded(
                    "audit_incomplete",
                    "the request ran but its outcome could not be recorded, read the affected state before any retry",
                )
            } else {
                unrecorded(
                    "audit_unavailable",
                    "the audit trail could not be written, nothing ran",
                )
            };
        }
    }
    if access.keys.is_some() {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    response
}

async fn authorize_request(
    access: &Grants,
    listener: Listener,
    mut req: Request,
    next: Next,
    mut audit: Option<&mut Audit<'_>>,
) -> Response {
    if !local_request(&req, listener) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let path = req.uri().path();
    let public = matches!(*req.method(), Method::GET | Method::HEAD)
        && matches!(
            path,
            "/_dashboard" | "/_dashboard/app.css" | "/_dashboard/app.js"
        );
    let (mut projected, mut filtered) = (false, None);
    let physical = req.headers().contains_key(physical::HEADER);
    if physical && (access.keys.is_none() || public) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Static assets remain anonymous when no credential is presented.
    // An explicit monitor token must pass the same narrow allowlist everywhere.
    if let Some(keys) = &access.keys
        && (!public || req.headers().contains_key(header::AUTHORIZATION))
    {
        let key = bearer(req.headers()).and_then(|token| {
            keys.iter()
                .find(|k| bool::from(k.token.as_slice().ct_eq(token)))
                .map(|k| (k.owner, k))
        });
        let issued;
        let key = match (key, &access.provider, web_token(req.headers())) {
            (Some(found), _, _) => Some(found),
            (None, Some(provider), Some(token)) => match provider.verify(token) {
                Ok(identity) => {
                    let role = granted(&identity);
                    let Some(role) = role else {
                        return StatusCode::FORBIDDEN.into_response();
                    };
                    issued = Key {
                        owner: identity.owner,
                        token: [0; 64],
                        role,
                        caller: Arc::from(format!("idp:{}", identity.groups.join("+"))),
                    };
                    Some((identity.owner, &issued))
                }
                Err(identity::Refusal::NoGrant) => {
                    return StatusCode::FORBIDDEN.into_response();
                }
                Err(identity::Refusal::Unauthenticated) => None,
            },
            _ => None,
        };
        let Some((ordinal, key)) = key else {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
            )
                .into_response();
        };
        if let Some(audit) = audit.as_deref_mut() {
            audit.record.caller = Some(key.caller.clone());
            audit.record.role = Some(key.role.label());
        }
        if !key.role.permits(req.method(), path, public)
            || (physical && !physical::allowed(&req, &key.role))
            || (!public
                && !matches!(key.role, Role::Admin)
                && req.uri().query().is_some()
                && axum::extract::Query::<Vec<(String, String)>>::try_from_uri(req.uri())
                    .is_ok_and(|pairs| {
                        pairs.iter().any(|(key, _)| {
                            matches!(key.as_str(), "pipeline" | "search_pipeline" | "scroll")
                        })
                    }))
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        if let Role::Filtered(filter) = &key.role {
            // Parameters and encodings could carry a query past the wrapper.
            let Some(asked) = filter.route(req.method(), path) else {
                return StatusCode::FORBIDDEN.into_response();
            };
            if req.uri().query().is_some()
                || physical
                || req.headers().contains_key(header::CONTENT_ENCODING)
            {
                return StatusCode::FORBIDDEN.into_response();
            }
            let (mut parts, body) = req.into_parts();
            let Ok(bytes) = axum::body::to_bytes(body, 1024 * 1024).await else {
                return StatusCode::PAYLOAD_TOO_LARGE.into_response();
            };
            let Some(confined) = filter.confine(&bytes, asked) else {
                return StatusCode::FORBIDDEN.into_response();
            };
            parts.headers.remove(header::CONTENT_LENGTH);
            parts.headers.remove(header::TRANSFER_ENCODING);
            // The reply is rewritten below, so it must not arrive compressed.
            parts.headers.remove(header::ACCEPT_ENCODING);
            parts.headers.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/json"),
            );
            req = Request::from_parts(parts, axum::body::Body::from(confined));
            req.extensions_mut()
                .insert(rustsearch_server::PitOwner(ordinal));
            req.extensions_mut().insert(rustsearch_server::ScopedGrant);
            // A read by ID has no query to carry the condition.
            let condition = match (asked, &filter.condition) {
                (Asked::Query(_), _) | (_, None) => None,
                (_, Some((field, value))) => Some(rustsearch_server::DocumentCondition {
                    field: field.clone(),
                    value: value.clone(),
                }),
            };
            let conditioned = condition.is_some();
            if asked == Asked::Edit {
                req.extensions_mut()
                    .insert(rustsearch_server::EditableFields {
                        fields: filter.visible.clone().unwrap_or_default(),
                        condition,
                    });
            } else if let Some(condition) = condition {
                req.extensions_mut().insert(condition);
            }
            filtered = Some((asked, filter.visible.clone(), conditioned));
        } else if let Role::Source(grant) = &key.role {
            if req.uri().query().is_some() {
                return StatusCode::FORBIDDEN.into_response();
            }
            req.extensions_mut().insert(grant.clone());
            projected = true;
        } else if path == ADMISSION {
            // Only admin and monitor can pass permits() on this exact path.
            req.extensions_mut()
                .insert(rustsearch_server::AdminAdmission);
        } else if !public {
            req.extensions_mut()
                .insert(rustsearch_server::PitOwner(ordinal));
            if matches!(key.role, Role::Scoped { .. }) {
                req.extensions_mut().insert(rustsearch_server::ScopedGrant);
            }
        }
    }
    req.headers_mut().remove(header::AUTHORIZATION);
    req.headers_mut().remove(header::ORIGIN);
    if let Some(audit) = audit {
        // Nothing runs before the trail holds who asked for what.
        let mut record = audit.record.clone();
        record.event = "request";
        let Some(seq) = audit.trail.record(record).await else {
            return unrecorded(
                "audit_unavailable",
                "the audit trail could not be written, nothing ran",
            );
        };
        audit.record.request = Some(seq);
    }
    let mut response = next.run(req).await;
    if let Some((asked, visible, conditioned)) = filtered
        && response.status() == StatusCode::OK
    {
        if conditioned
            && response
                .extensions()
                .get::<rustsearch_server::Conditioned>()
                .is_none()
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        let (mut parts, body) = response.into_parts();
        let rewritten = match axum::body::to_bytes(body, 32 * 1024 * 1024).await {
            Ok(bytes) => match (asked, visible.as_deref()) {
                (Asked::Query(_), visible) => unscored(&bytes, visible),
                (_, visible) => masked(&bytes, asked, visible),
            },
            Err(_) => None,
        };
        let Some(rewritten) = rewritten else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        parts.headers.remove(header::CONTENT_LENGTH);
        return Response::from_parts(parts, axum::body::Body::from(rewritten));
    }
    if projected
        && response
            .extensions()
            .get::<rustsearch_server::ProjectedSource>()
            .is_none()
    {
        let status = match response.status() {
            StatusCode::TOO_MANY_REQUESTS => StatusCode::TOO_MANY_REQUESTS,
            status if status.is_server_error() => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::FORBIDDEN,
        };
        return status.into_response();
    }
    if physical && response.status() == StatusCode::OK {
        response
            .headers_mut()
            .insert(physical::HEADER, header::HeaderValue::from_static("v1"));
    }
    response
}

#[cfg(test)]
mod filter_tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn aggregations_name_visible_fields_and_stay_on_matching_documents() {
        let view = Filter::view("tickets", "team,n,at,owner.name").unwrap();
        let open = Filter::parse("tickets:team:west").unwrap();
        for good in [
            json!({"terms": {"field": "team", "size": 5}, "aggs": {"o": {"cardinality": {"field": "owner.name"}}}}),
            json!({"terms": {"field": "team.keyword"}}),
            json!({"stats": {"field": "n"}}),
            json!({"histogram": {"field": "n", "interval": 5, "min_doc_count": 0, "extended_bounds": {"min": 0, "max": 9}}}),
            json!({"date_histogram": {"field": "at", "calendar_interval": "day", "time_zone": "UTC"}}),
            json!({"filter": {"term": {"team": "west"}}, "aggs": {"m": {"max": {"field": "n"}}}}),
            json!({"terms": {"field": "team"}, "aggs": {"m": {"avg": {"field": "n"}}}}),
        ] {
            for grant in [&view, &open] {
                assert!(grant.measures(&json!({"a": good})), "{good}");
            }
        }
        for hidden in [
            json!({"terms": {"field": "code"}}),
            json!({"terms": {"field": "owner.phone"}}),
            json!({"terms": {"field": "team"}, "aggs": {"o": {"cardinality": {"field": "code"}}}}),
            json!({"terms": {"field": "team"}, "aggregations": {"o": {"max": {"field": "code"}}}}),
            json!({"filter": {"term": {"code": "x"}}}),
            json!({"filter": {"term": {"team": "west"}}, "aggs": {"m": {"max": {"field": "code"}}}}),
            json!({"terms": {"field": "team"}, "aggs": {"m": {"avg": {"field": "code"}}}}),
        ] {
            assert!(!view.measures(&json!({"a": hidden})), "{hidden}");
            assert!(open.measures(&json!({"a": hidden})), "{hidden}");
        }
        let team = json!({"terms": {"team": ["west"], "boost": 2}});
        assert!(view.within(&team, None));
        for hidden in [
            json!({"terms": {"code": ["x"], "boost": 2}}),
            json!({"terms": {"team": ["west"], "boost": ["x"]}}),
            json!({"terms": {"team": ["west"], "code": ["x"]}}),
            json!({"terms": {"boost": ["x"]}}),
        ] {
            assert!(!view.within(&hidden, None), "{hidden}");
        }
        for never in [
            json!({}),
            json!([]),
            json!({"terms": {}}),
            json!({"terms": {"field": ["team"]}}),
            json!({"terms": {"field": "_id"}}),
            json!({"terms": {"field": "team", "include": "w.*"}}),
            json!({"terms": {"field": "team", "order": {"_key": "asc"}}}),
            json!({"range": {"field": "n", "ranges": [{"to": 5}]}}),
            json!({"terms": {"field": "team"}, "stats": {"field": "n"}}),
            json!({"max": {"field": "n", "script": "1"}}),
            json!({"filter": {"term": {"team": "west"}, "exists": {"field": "code"}}}),
            json!({"filter": {"match_all": {}}}),
            json!({"global": {}, "aggs": {"m": {"max": {"field": "n"}}}}),
            json!({"composite": {"sources": [{"t": {"terms": {"field": "team"}}}]}}),
            json!({"nested": {"path": "owner"}}),
            json!({"top_hits": {"field": "team"}}),
            json!({"sum_bucket": {"buckets_path": "a>_count"}}),
        ] {
            for grant in [&view, &open] {
                assert!(!grant.measures(&json!({"a": never})), "{never}");
            }
        }
    }

    #[test]
    fn a_view_reads_by_id_without_hidden_fields() {
        let view = Filter::view("tickets", "subject,owner.name").unwrap();
        let get = |path: &str| view.route(&Method::GET, path);
        assert_eq!(get("/tickets/_doc/a%2Fb"), Some(Asked::Document));
        assert_eq!(get("/tickets/_source/1"), Some(Asked::Source));
        assert_eq!(
            view.route(&Method::POST, "/tickets/_mget"),
            Some(Asked::Documents)
        );
        for (method, path) in [
            (Method::HEAD, "/tickets/_doc/1"),
            (Method::HEAD, "/tickets/_source/1"),
            (Method::POST, "/tickets/_doc/1"),
            (Method::PUT, "/tickets/_doc/1"),
            (Method::DELETE, "/tickets/_doc/1"),
            (Method::POST, "/tickets/_source/1"),
            (Method::GET, "/tickets/_doc/"),
            (Method::GET, "/tickets/_doc/1/x"),
            (Method::GET, "/tickets/_explain/1"),
            (Method::GET, "/tickets/_settings/x"),
            (Method::GET, "/other/_doc/1"),
            (Method::GET, "/_mget"),
        ] {
            assert_eq!(view.route(&method, path), None, "{method} {path}");
        }
        // The handler checks the condition for each ID.
        let filtered = Filter::parse("tickets:team:west").unwrap();
        for filter in [
            filtered,
            Filter::parse("tickets:team:west")
                .unwrap()
                .show("subject")
                .unwrap(),
        ] {
            for (path, asked) in [
                ("/tickets/_doc/1", Asked::Document),
                ("/tickets/_source/1", Asked::Source),
                ("/tickets/_mget", Asked::Documents),
            ] {
                assert_eq!(filter.route(&Method::GET, path), Some(asked), "{path}");
                assert_eq!(filter.route(&Method::HEAD, path), None, "{path}");
                assert_eq!(filter.route(&Method::DELETE, path), None, "{path}");
            }
            assert_eq!(filter.route(&Method::GET, "/other/_doc/1"), None);
        }
        assert!(
            view.confine(br#"{"ids":["1"]}"#, Asked::Documents)
                .is_some()
        );
        for body in [
            "",
            "[]",
            r#"{"docs":[]}"#,
            r#"{"ids":["1"],"_source":true}"#,
        ] {
            assert!(
                view.confine(body.as_bytes(), Asked::Documents).is_none(),
                "{body}"
            );
        }
        assert!(view.confine(b"", Asked::Document).is_some());
        assert!(view.confine(b"{}", Asked::Source).is_none());
        let source = json!({"subject": "s", "code": "HIDDEN", "owner": {"name": "n", "phone": "HIDDEN"},
            "owner.phone": "HIDDEN"});
        let row = json!({"_index": "tickets", "_id": "1", "found": true, "_version": 7, "_seq_no": 9,
            "_primary_term": 1, "_source": source, "fields": {"code": "HIDDEN"}});
        let kept = json!({"subject": "s", "owner": {"name": "n"}});
        let clean = json!({"_index": "tickets", "_id": "1", "found": true, "_source": kept});
        let gone = json!({"_index": "tickets", "_id": "2", "found": false});
        let list = view.visible.as_deref();
        for (asked, reply, expected) in [
            (Asked::Source, source, kept),
            (Asked::Document, row.clone(), clean.clone()),
            (
                Asked::Documents,
                json!({"docs": [row, gone]}),
                json!({"docs": [clean, gone]}),
            ),
        ] {
            let cut = masked(reply.to_string().as_bytes(), asked, list).unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&cut).unwrap(), expected);
        }
        // A reply of another form is never passed on.
        for reply in ["[]", "7", r#"{"_source":"HIDDEN"}"#] {
            assert!(
                masked(reply.as_bytes(), Asked::Document, list).is_none(),
                "{reply}"
            );
        }
        assert!(masked(b"{}", Asked::Documents, list).is_none());
    }

    #[test]
    fn an_edit_grant_changes_listed_fields_only() {
        let edit = Filter::edit("tickets", "subject,owner.name,tags").unwrap();
        let path = "/tickets/_update/1";
        assert_eq!(edit.route(&Method::POST, path), Some(Asked::Edit));
        let view = Filter::view("tickets", "subject").unwrap();
        assert_eq!(view.route(&Method::POST, path), None);
        for (method, path) in [
            (Method::GET, path),
            (Method::PUT, path),
            (Method::POST, "/tickets/_update/"),
            (Method::POST, "/tickets/_update/1/x"),
            (Method::POST, "/other/_update/1"),
            (Method::POST, "/tickets/_doc/1"),
            (Method::PUT, "/tickets/_doc/1"),
            (Method::DELETE, "/tickets/_doc/1"),
            (Method::POST, "/tickets/_bulk"),
            (Method::POST, "/tickets/_update_by_query"),
        ] {
            assert_eq!(edit.route(&method, path), None, "{method} {path}");
        }
        for body in [
            r#"{"doc":{"subject":"x"}}"#,
            r#"{"doc":{"owner":{"name":"x"},"tags":[]}}"#,
            r#"{"doc":{"owner.name":"x","subject":null}}"#,
            r#"{"doc":{"tags":{"any":"thing below a listed name"}}}"#,
        ] {
            let kept = edit.confine(body.as_bytes(), Asked::Edit).expect(body);
            let same: Value = serde_json::from_str(body).unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&kept).unwrap(), same);
        }
        for body in [
            "",
            "[]",
            "{}",
            r#"{"doc":{}}"#,
            r#"{"doc":[]}"#,
            r#"{"doc":{"code":"x"}}"#,
            r#"{"doc":{"subject":"x","code":"x"}}"#,
            r#"{"doc":{"owner":{}}}"#,
            r#"{"doc":{"owner":null}}"#,
            r#"{"doc":{"owner":"x"}}"#,
            r#"{"doc":{"owner":[{"name":"x"}]}}"#,
            r#"{"doc":{"owner":{"name":"x","phone":"x"}}}"#,
            r#"{"doc":{"owner.phone":"x"}}"#,
            r#"{"doc":{"subject":"x"},"doc_as_upsert":true}"#,
            r#"{"doc":{"subject":"x"},"upsert":{"code":"x"}}"#,
            r#"{"doc":{"subject":"x"},"_source":true}"#,
            r#"{"script":{"source":"ctx._source.n+=params.delta"}}"#,
        ] {
            let kept = edit.confine(body.as_bytes(), Asked::Edit);
            assert!(kept.is_none(), "{body}");
        }
        // Of a repeated key only the checked value is passed on.
        let twice = br#"{"doc":{"code":"x"},"doc":{"subject":"y"}}"#;
        assert_eq!(
            edit.confine(twice, Asked::Edit).unwrap(),
            br#"{"doc":{"subject":"y"}}"#
        );
        let reply = br#"{"_index":"tickets","_id":"1","result":"updated","_version":7,"_seq_no":9,"_primary_term":1,"_shards":{}}"#;
        let cut = masked(reply, Asked::Edit, edit.visible.as_deref()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&cut).unwrap(),
            json!({"_index": "tickets", "_id": "1", "result": "updated"})
        );
    }

    #[test]
    fn an_edit_grant_with_a_condition_never_reaches_its_own_field() {
        let own = Filter::edit("tickets:owner.team:west", "subject,owner.name").unwrap();
        assert!(own.edits);
        assert_eq!(own.condition, Some(("owner.team".into(), "west".into())));
        for list in ["owner.team", "owner", "owner.team.keyword", "subject,owner"] {
            assert!(
                Filter::edit("tickets:owner.team:west", list).is_none(),
                "{list}"
            );
        }
        // A name that only starts the same is another field.
        for list in ["owner.teams", "own", "team"] {
            assert!(
                Filter::edit("tickets:owner.team:west", list).is_some(),
                "{list}"
            );
        }
        for scope in ["tickets:team", "tickets:team:", "tickets:team:a*", ""] {
            assert!(Filter::edit(scope, "subject").is_none(), "{scope}");
        }
    }

    #[test]
    fn a_filter_grant_wraps_every_query_and_refuses_everything_else() {
        for bad in [
            "tickets:team",
            "tickets::west",
            "tickets:team:",
            "Tickets:team:west",
            "tickets:_id:west",
            "tickets:team.:west",
            "tickets:team:we st",
            "tickets:team:west\"",
            "tickets:te*m:west",
        ] {
            assert!(Filter::parse(bad).is_none(), "{bad}");
        }
        let filter = Filter::parse("tickets:owner.team:it-west:1")
            .unwrap_or_else(|| Filter::parse("tickets:owner.team:it-west").expect("valid grant"));
        assert_eq!(filter.condition.as_ref().unwrap().1, "it-west");
        assert!(Filter::parse("tickets:team:a:b").is_none());
        let search = filter.route(&Method::POST, "/tickets/_search").unwrap();
        let count = filter.route(&Method::GET, "/tickets/_count").unwrap();
        for (method, path) in [
            (Method::POST, "/tickets/_msearch"),
            (Method::PUT, "/tickets/_mget"),
            (Method::PUT, "/tickets/_doc/1"),
            (Method::HEAD, "/tickets/_source/1"),
            (Method::POST, "/tickets/_explain/1"),
            (Method::GET, "/tickets/_mapping"),
            (Method::GET, "/tickets/_settings"),
            (Method::GET, "/tickets/_settings/index.number_of_shards"),
            (Method::GET, "/_settings"),
            (Method::GET, "/tickets"),
            (Method::GET, "/tickets2/_search"),
            (Method::GET, "/other/_search"),
            (Method::POST, "/_search"),
            (Method::POST, "/tickets/_search/x"),
            (Method::PUT, "/tickets/_search"),
            (Method::DELETE, "/tickets/_search"),
            (Method::HEAD, "/tickets/_count"),
        ] {
            assert!(filter.route(&method, path).is_none(), "{method} {path}");
            assert!(
                !Role::Filtered(Filter::parse("tickets:team:west").unwrap())
                    .permits(&method, path, false)
            );
        }
        let term = json!({"term": {"owner.team": "it-west"}});
        let wrapped = |body: &str, allowed| -> Option<Value> {
            filter
                .confine(body.as_bytes(), allowed)
                .map(|bytes| serde_json::from_slice(&bytes).unwrap())
        };
        let empty = wrapped("", search).unwrap();
        assert_eq!(
            empty,
            json!({"query": {"bool": {"must": [{"match_all": {}}], "filter": [term]}}})
        );
        assert_eq!(wrapped(" \n", count), Some(empty.clone()));
        assert_eq!(wrapped("{}", count), Some(empty));
        let leaf = wrapped(
            r#"{"size":3,"query":{"match":{"subject":"printer"}}}"#,
            search,
        )
        .unwrap();
        assert_eq!(leaf["size"], 3);
        assert_eq!(
            leaf["query"],
            json!({"bool": {"must": [{"match": {"subject": "printer"}}], "filter": [term]}})
        );
        // The caller's own boolean logic keeps its meaning and gains the condition.
        let own = r#"{"query":{"bool":{"should":[{"match_all":{}}],"filter":{"term":{"owner.team":"other"}}}}}"#;
        assert_eq!(
            wrapped(own, search).unwrap()["query"],
            json!({"bool": {"should": [{"match_all": {}}],
                "filter": [{"term": {"owner.team": "other"}}, term]}})
        );
        let optional =
            r#"{"query":{"bool":{"should":[{"term":{"a":"b"}}],"must_not":{"term":{"c":"d"}}}}}"#;
        assert_eq!(
            wrapped(optional, search).unwrap()["query"],
            json!({"bool": {"should": [{"term": {"a": "b"}}], "must_not": {"term": {"c": "d"}},
                "minimum_should_match": 1, "filter": [term]}})
        );
        let chosen =
            r#"{"query":{"bool":{"should":[{"term":{"a":"b"}}],"minimum_should_match":0}}}"#;
        assert_eq!(
            wrapped(chosen, search).unwrap()["query"]["bool"]["minimum_should_match"],
            0
        );
        assert_eq!(
            wrapped(r#"{"query":{"bool":{}}}"#, search).unwrap()["query"],
            json!({"bool": {"filter": [term]}})
        );
        for refused in [
            r#"{"aggs":{"all":{"global":{}}}}"#,
            r#"{"aggregations":[]}"#,
            r#"{"suggest":{"s":{"text":"x","term":{"field":"subject"}}}}"#,
            r#"{"knn":{}}"#,
            r#"{"pit":{"id":"x"}}"#,
            r#"{"highlight":{}}"#,
            r#"{"collapse":{"field":"owner.team"}}"#,
            r#"{"post_filter":{"match_all":{}}}"#,
            r#"{"min_score":0}"#,
            r#"{"query":"x"}"#,
            r#"{"query":null}"#,
            r#"{"query":{}}"#,
            r#"{"query":[{"match_all":{}}]}"#,
            r#"{"query":{"match_all":{},"term":{"a":"b"}}}"#,
            r#"{"query":{"bool":[]}}"#,
            r#"{"query":{"bool":{"filter":[{"term":{"a":"b"}}]},"match_all":{}}}"#,
            r#"{"query":{"bool":{"must":[{"bool":{"should":[{"match_all":{}}]}}]}}}"#,
            r#"{"query":{"bool":{"other":[{"match_all":{}}]}}}"#,
            r#"{"query":{"has_child":{"type":"child","query":{"term":{"a":"b"}}}}}"#,
            r#"{"query":{"bool":{"filter":[{"has_parent":{"parent_type":"parent","query":{"term":{"a":"b"}}}}]}}}"#,
            r#"{"query":{"nested":{"path":"v","query":{"term":{"v.a":"b"}}}}}"#,
            r#"{"query":{"prefix":{"code":"EAST"}}}"#,
            r#"{"query":{"wildcard":{"code":"E*"}}}"#,
            r#"{"query":{"regexp":{"code":"E.*"}}}"#,
            r#"{"query":{"fuzzy":{"subject":{"value":"zebr","fuzziness":1}}}}"#,
            r#"{"query":{"match":{"subject":{"query":"zebr","fuzziness":1}}}}"#,
            r#"{"query":{"bool":{"should":[{"match":{"subject":{"query":"zebr","fuzziness":"AUTO"}}}]}}}"#,
            r#"{"query":{"match_bool_prefix":{"subject":"ze"}}}"#,
            r#"{"query":{"function_score":{"query":{"term":{"a":"b"}},"boost_mode":"replace","weight":2}}}"#,
            r#"{"query":{"knn":{"v":{"vector":[1],"k":1}}}}"#,
            r#"{"query":{"no_such_query":{}}}"#,
            r#"[]"#,
            r#"{"query":{}"#,
        ] {
            assert!(wrapped(refused, search).is_none(), "{refused}");
        }
        assert!(wrapped(r#"{"size":1}"#, count).is_none());
        // A repeated key cannot carry a second query past the condition.
        let twice = wrapped(
            r#"{"query":{"match_all":{}},"query":{"term":{"a":"b"}}}"#,
            search,
        )
        .unwrap();
        assert_eq!(twice["query"]["bool"]["filter"], json!([term]));
        assert_eq!(twice.as_object().unwrap().len(), 1);
        // Scores would report term statistics of the whole index.
        let reply = br#"{"hits":{"total":{"value":1,"relation":"eq"},"max_score":1.5,"hits":[{"_id":"a","_score":1.5,"_source":{"n":1}}]},"took":1}"#;
        let plain: Value = serde_json::from_slice(&unscored(reply, None).unwrap()).unwrap();
        assert_eq!(plain["hits"]["max_score"], Value::Null);
        assert_eq!(
            plain["hits"]["hits"][0],
            json!({"_id": "a", "_score": null, "_source": {"n": 1}})
        );
        assert_eq!(plain["hits"]["total"]["value"], 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&unscored(br#"{"count":3}"#, None).unwrap()).unwrap(),
            json!({"count": 3})
        );
        assert!(unscored(b"not json", None).is_none());
    }

    #[test]
    fn a_field_list_limits_what_a_filter_grant_names_and_sees() {
        let grant = |list: &str| Filter::parse("tickets:team:west").unwrap().show(list);
        for bad in [
            "",
            "subject,",
            ",subject",
            "subject,subject",
            "_id",
            "subject,.n",
            "owner.",
            "sub ject",
            "subject^2",
            "sub*",
        ] {
            assert!(grant(bad).is_none(), "{bad}");
        }
        let many = (0..33).map(|n| format!("f{n}")).collect::<Vec<_>>();
        assert!(grant(&many.join(",")).is_none());
        assert!(grant(&many[..32].join(",")).is_some());
        let filter = grant("subject,n,owner.name").unwrap();
        let search = filter.route(&Method::POST, "/tickets/_search").unwrap();
        let count = filter.route(&Method::POST, "/tickets/_count").unwrap();
        let accepted = |body: &str, allowed| filter.confine(body.as_bytes(), allowed).is_some();
        for body in [
            "",
            r#"{"query":{"match_all":{}}}"#,
            r#"{"query":{"match":{"subject":"printer"}}}"#,
            r#"{"query":{"match":{"subject":{"query":"printer offline","operator":"and"}}}}"#,
            r#"{"query":{"term":{"subject.keyword":"printer"}}}"#,
            r#"{"query":{"term":{"owner.name":"ann"}}}"#,
            r#"{"query":{"term":{"_id":"w1"}}}"#,
            r#"{"query":{"range":{"n":{"gte":1}}}}"#,
            r#"{"query":{"multi_match":{"query":"printer","fields":["subject^3","owner.name"]}}}"#,
            r#"{"query":{"bool":{"must":[{"match":{"subject":"a"}}],"filter":{"range":{"n":{"lt":9}}},"must_not":[{"term":{"owner.name":"x"}}],"should":[{"match_all":{}}],"minimum_should_match":1}}}"#,
        ] {
            assert!(accepted(body, count), "{body}");
        }
        for body in [
            r#"{"sort":[{"n":"asc"},{"_id":"asc"}]}"#,
            r#"{"sort":["_score",{"n":{"order":"desc"}},"_doc"]}"#,
            r#"{"sort":"n"}"#,
            r#"{"_source":["code"],"size":1}"#,
        ] {
            assert!(accepted(body, search), "{body}");
        }
        // A hidden field in any position refuses the whole request.
        for body in [
            r#"{"query":{"term":{"code":"WEST-1"}}}"#,
            r#"{"query":{"term":{"team":"west"}}}"#,
            r#"{"query":{"term":{"code.keyword":"WEST-1"}}}"#,
            r#"{"query":{"term":{"owner":"ann"}}}"#,
            r#"{"query":{"term":{"owner.phone":"1"}}}"#,
            r#"{"query":{"term":{"owner.name.first":"ann"}}}"#,
            r#"{"query":{"term":{"subject":"a","code":"b"}}}"#,
            r#"{"query":{"terms":{"code":["a"]}}}"#,
            r#"{"query":{"range":{"code":{"gte":"A"}}}}"#,
            r#"{"query":{"match":{"code":"x"}}}"#,
            r#"{"query":{"match_phrase":{"code":"x"}}}"#,
            r#"{"query":{"multi_match":{"query":"x"}}}"#,
            r#"{"query":{"multi_match":{"query":"x","fields":[]}}}"#,
            r#"{"query":{"multi_match":{"query":"x","fields":"subject"}}}"#,
            r#"{"query":{"multi_match":{"query":"x","fields":["subject","code^2"]}}}"#,
            r#"{"query":{"multi_match":{"query":"x","fields":["*"]}}}"#,
            r#"{"query":{"multi_match":{"query":"x","fields":["subject",7]}}}"#,
            r#"{"query":{"bool":{"must":[{"match":{"subject":"a"}}],"filter":[{"term":{"code":"b"}}]}}}"#,
            r#"{"query":{"bool":{"must_not":{"term":{"code":"b"}}}}}"#,
            r#"{"query":{"bool":{"should":[{"match_all":{}},{"range":{"secret":{"gt":1}}}]}}}"#,
            r#"{"query":{"term":"code"}}"#,
        ] {
            assert!(!accepted(body, count), "{body}");
        }
        for body in [
            r#"{"sort":[{"code":"asc"}]}"#,
            r#"{"sort":"code"}"#,
            r#"{"sort":[{"n":"asc"},"team"]}"#,
            r#"{"sort":[{"n":"asc","code":"asc"}]}"#,
            r#"{"sort":[["n"]]}"#,
            r#"{"sort":{"code.keyword":{"order":"asc"}}}"#,
            r#"{"sort":[7]}"#,
        ] {
            assert!(!accepted(body, search), "{body}");
        }
        // Without a list every one of these names stays available.
        let open = Filter::parse("tickets:team:west").unwrap();
        assert!(
            open.confine(
                br#"{"query":{"term":{"code":"WEST-1"}},"sort":[{"code":"asc"}]}"#,
                search
            )
            .is_some()
        );
        // Hits keep the listed fields and lose everything else.
        let reply = json!({"took": 1, "hits": {"total": {"value": 2, "relation": "eq"}, "max_score": 2.0, "hits": [
            {"_index": "tickets", "_id": "w1", "_score": 2.0, "sort": [3, "w1"], "highlight": {"code": ["x"]},
             "fields": {"code": ["x"]}, "inner_hits": {"x": {}},
             "_source": {"subject": "printer", "n": 3, "code": "WEST-1", "team": "west", "subjects": "no", "n.extra": 1,
                "owner": {"name": "ann", "phone": "555", "name2": "no"},
                "owner.name": "flat", "owner.phone": "flat",
                "nested": {"owner": {"name": "deeper"}}, "empty": {}}},
            {"_id": "w2", "_score": 1.0, "_source": {"code": "WEST-2",
                "owner": [{"name": "bob", "phone": "1"}, {"phone": "2"}, "loose", [{"name": "inner"}], {"name": ["c", "d"]}]}},
            {"_id": "w3", "_score": 1.0},
            {"_id": "w4", "_score": 1.0, "_source": {"owner": {"phone": "3"}, "n": null}}
        ]}});
        let bytes = serde_json::to_vec(&reply).unwrap();
        let masked: Value =
            serde_json::from_slice(&unscored(&bytes, filter.visible.as_deref()).unwrap()).unwrap();
        assert_eq!(
            masked["hits"]["hits"],
            json!([
                {"_index": "tickets", "_id": "w1", "_score": null, "sort": [3, "w1"],
                 "_source": {"subject": "printer", "n": 3, "owner": {"name": "ann"}, "owner.name": "flat"}},
                {"_id": "w2", "_score": null, "_source": {"owner": [{"name": "bob"}, {"name": ["c", "d"]}]}},
                {"_id": "w3", "_score": null},
                {"_id": "w4", "_score": null, "_source": {"n": null}}
            ])
        );
        assert_eq!(masked["hits"]["total"]["value"], 2);
        // A source that is no object is not passed on.
        let odd = br#"{"hits":{"hits":[{"_id":"a","_source":"text"}]}}"#;
        assert!(unscored(odd, filter.visible.as_deref()).is_none());
        assert!(unscored(odd, None).is_some());
    }
}
