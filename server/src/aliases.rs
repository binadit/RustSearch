//! Single-target aliases and bounded read-only groups. Lock order: creation, indices, aliases.
//! An alias grant follows the logical name across an administrative switch.
pub(super) mod rollover;
use super::{
    ApiError, Catalog, Entry, Failure, Result, admission, invalid, parse_json, query, valid_name,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    sync::{Arc, RwLock},
};

const FILE: &str = ".aliases.json";
const MAX: usize = 256;
/// CLI authorization attaches this marker to every non-admin request.
/// Embedders with their own scoped authorization should do the same.
#[derive(Clone, Copy)]
pub struct ScopedGrant;

#[derive(Clone)]
struct Binding {
    indices: Vec<String>,
    write: Option<bool>,
}
impl Binding {
    fn single(&self) -> Result<&String> {
        match self.indices.as_slice() {
            [name] => Ok(name),
            _ => Err(invalid("operation requires a single alias target")),
        }
    }

    fn group(names: &Value, indices: &HashMap<String, Entry>) -> Result<Vec<String>> {
        let targets = names
            .as_array()
            .filter(|v| (2..=16).contains(&v.len()))
            .ok_or_else(|| invalid("expected 2 to 16 alias targets"))?;
        let mut names = Vec::with_capacity(targets.len());
        for item in targets {
            let target = query::string(item)?;
            if !valid_name(target) || !indices.contains_key(target) {
                return Err(invalid("expected existing physical alias targets"));
            }
            names.push(target.to_owned());
        }
        names.sort_unstable();
        if names.windows(2).any(|w| w[0] == w[1]) {
            return Err(invalid("duplicate alias target"));
        }
        Ok(names)
    }
}

#[derive(Clone, Default)]
pub(super) struct Map(BTreeMap<String, Binding>);
impl Map {
    pub(super) fn single(&self, name: &str) -> Result<Option<&String>> {
        self.0.get(name).map(Binding::single).transpose()
    }
    /// Every alias in name order with the physical indexes behind it.
    pub(super) fn each(&self) -> impl Iterator<Item = (&String, &Vec<String>)> {
        self.0
            .iter()
            .map(|(name, binding)| (name, &binding.indices))
    }
    fn persist(&self, file: &mut tempfile::NamedTempFile) -> Result<()> {
        // Preserve both legacy encodings. Old readers reject the plural form.
        let mut values = BTreeMap::new();
        for (name, binding) in &self.0 {
            let value = match (binding.indices.as_slice(), binding.write) {
                ([index], None) => json!(index),
                ([index], Some(flag)) => json!({"index":index,"is_write_index":flag}),
                (indices, Some(false)) if (2..=16).contains(&indices.len()) => {
                    json!({"indices":indices,"is_write_index":false})
                }
                _ => return Err(ApiError::internal()),
            };
            values.insert(name, value);
        }
        let bytes = serde_json::to_vec(&values).map_err(|_| ApiError::internal())?;
        if bytes.len() > 128 * 1024 {
            return Err(invalid("alias table exceeds 128 KiB"));
        }
        std::io::Write::write_all(file, &bytes)?;
        Ok(())
    }
}
pub(super) fn require_alias(options: &mut Vec<(String, String)>, allowed: bool) -> Result<bool> {
    let Some(pos) = options.iter().position(|(key, _)| key == "require_alias") else {
        return Ok(false);
    };
    if !allowed {
        return Err(invalid(
            "require_alias expects a document or bulk PUT or POST",
        ));
    }
    options
        .remove(pos)
        .1
        .parse::<bool>()
        .map_err(|_| invalid("expected boolean require_alias"))
}

pub(super) struct Aliases(RwLock<Map>);

impl Aliases {
    pub fn load(
        dir: &std::path::Path,
        indices: &HashMap<String, Entry>,
    ) -> std::result::Result<Self, Failure> {
        let file = dir.join(FILE);
        let stored: BTreeMap<String, Value> = match file.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= 128 * 1024 => {
                serde_json::from_slice(&fs::read(file)?)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            _ => return Err("invalid alias file".into()),
        };
        if stored.len() > MAX {
            return Err("too many aliases".into());
        }
        let mut aliases = Map::default();
        for (name, value) in stored {
            if !valid_name(&name) || indices.contains_key(&name) {
                return Err("invalid alias name".into());
            }
            if let Some(names) = value.get("indices") {
                query::object(&value, &["indices", "is_write_index"])
                    .map_err(|_| "invalid alias group")?;
                if value["is_write_index"] != false {
                    return Err("expected read-only alias group".into());
                }
                let members =
                    Binding::group(names, indices).map_err(|_| "invalid alias targets")?;
                aliases.0.insert(
                    name,
                    Binding {
                        indices: members,
                        write: Some(false),
                    },
                );
                continue;
            }
            let (index, write) = match value.as_str() {
                Some(index) => (index, None),
                None => {
                    query::object(&value, &["index", "is_write_index"])
                        .map_err(|_| "invalid alias binding")?;
                    let target = value["index"].as_str().ok_or("invalid alias target")?;
                    let write = value["is_write_index"]
                        .as_bool()
                        .ok_or("invalid alias flag")?;
                    (target, Some(write))
                }
            };
            let entry = indices.get(index).ok_or("missing alias target")?;
            if write == Some(true) && entry.import_id.is_some() {
                return Err("invalid alias or write target".into());
            }
            aliases.0.insert(
                name,
                Binding {
                    indices: vec![index.to_owned()],
                    write,
                },
            );
        }
        Ok(Self(RwLock::new(aliases)))
    }
    pub(super) fn read(&self) -> Result<std::sync::RwLockReadGuard<'_, Map>> {
        self.0.read().map_err(|_| ApiError::internal())
    }
    pub fn resolve(&self, name: &str) -> Result<Option<String>> {
        Ok(self.read()?.single(name)?.cloned())
    }
    // Return only references tied to the caller's physical catalog guard.
    // A concurrent alias switch cannot mix old and new targets in this request.
    pub(super) fn members<'a>(
        &self,
        name: &str,
        entries: &'a HashMap<String, Entry>,
    ) -> Result<Option<Vec<(&'a String, &'a Entry)>>> {
        let map = self.read()?;
        let Some(binding) = map.0.get(name) else {
            return Ok(None);
        };
        binding
            .indices
            .iter()
            .map(|key| entries.get_key_value(key).ok_or_else(ApiError::internal))
            .collect::<Result<Vec<_>>>()
            .map(Some)
    }
    // Hold the alias read guard through the commit. A switch cannot return
    // while a previous-target write is pending. Never keep a guard on a miss:
    // implicit creation needs the outer catalog creation lock.
    pub(super) fn pin_write(
        &self,
        name: &str,
        scoped: bool,
        import: bool,
    ) -> Result<Option<(String, std::sync::RwLockReadGuard<'_, Map>)>> {
        let aliases = self.read()?;
        let Some(binding) = aliases.0.get(name) else {
            return Ok(None);
        };
        if scoped {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "security_exception",
                "alias writes require admin".into(),
            ));
        }
        if binding.write != Some(true) || import {
            return Err(invalid(
                "expected explicit write alias without import marker",
            ));
        }
        Ok(Some((binding.single()?.clone(), aliases)))
    }
    pub fn check_delete(&self, name: &str) -> Result<()> {
        self.check_free(name, "deleting")
    }

    /// No alias has this name or points at it.
    pub(super) fn check_free(&self, name: &str, doing: &str) -> Result<()> {
        let aliases = self.0.read().map_err(|_| ApiError::internal())?;
        if aliases.0.contains_key(name)
            || aliases
                .0
                .values()
                .any(|target| target.indices.iter().any(|key| key == name))
        {
            return Err(invalid(&format!(
                "remove the alias before {doing} its target"
            )));
        }
        Ok(())
    }
}

pub(super) async fn cat_aliases(
    State(c): State<Arc<Catalog>>,
    Path(mut path): Path<BTreeMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    let name = path.remove("name");
    if headers.contains_key("origin")
        || !body.is_empty()
        || name.as_deref().is_some_and(|s| !valid_name(s))
    {
        return Err(invalid(
            "expected local CAT aliases with at most one exact name and no body",
        ));
    }
    let columns = super::cat::Table::Aliases.columns(&options)?;
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let aliases = c.aliases.read()?;
        let mut rows = Vec::new();
        for (alias, binding) in &aliases.0 {
            if name.as_ref().is_some_and(|n| n != alias) {
                continue;
            }
            for physical in &binding.indices {
                let mut row = serde_json::Map::new();
                for &(key, column) in &columns {
                    let value = match column {
                        "alias" => alias.as_str(),
                        "index" => physical.as_str(),
                        "is_write_index" => match binding.write {
                            Some(true) => "true",
                            Some(false) => "false",
                            None => "-",
                        },
                        // Filters and routing are not supported on creation.
                        _ => "-",
                    };
                    row.insert(key.to_owned(), Value::String(value.to_owned()));
                }
                rows.push(Value::Object(row));
            }
        }
        Ok(Json(Value::Array(rows)))
    })
    .await
    .map_err(|_| ApiError::internal())?
}

pub(super) async fn lookup(
    State(c): State<Arc<Catalog>>,
    Path(mut path): Path<BTreeMap<String, String>>,
    RawQuery(params): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    if headers.contains_key("origin")
        || params.is_some()
        || !body.is_empty()
        || path.values().any(|name| !valid_name(name))
    {
        return Err(invalid(
            "expected exact index and alias names without options or body",
        ));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let indices = c.indices.read().map_err(|_| ApiError::internal())?;
        let aliases = c.aliases.read()?;
        let index = path.remove("index");
        let targets = index.as_ref().map(|key| {
            aliases
                .0
                .get(key)
                .map(|b| b.indices.as_slice())
                .unwrap_or_else(|| std::slice::from_ref(key))
        });
        if let Some(name) =
            targets.and_then(|targets| targets.iter().find(|k| !indices.contains_key(*k)))
        {
            return Err(c.absent(name, "missing index"));
        }
        let name = path.remove("name");
        // Listing must also return indexes with no alias. Exact name lookups
        // omit them, and a mismatched physical target is a missing alias.
        let mut result = serde_json::Map::new();
        if name.is_none() {
            for key in indices
                .keys()
                .filter(|key| targets.is_none_or(|t| t.contains(*key)))
            {
                result.insert(key.clone(), json!({"aliases":{}}));
            }
        }
        for (alias, binding) in &aliases.0 {
            if name.as_ref().is_some_and(|n| n != alias) {
                continue;
            }
            for physical in &binding.indices {
                if targets.is_some_and(|t| !t.contains(physical)) {
                    continue;
                }
                let entry = result
                    .entry(physical.clone())
                    .or_insert_with(|| json!({"aliases":{}}));
                entry["aliases"][alias.as_str()] = binding
                    .write
                    .map_or_else(|| json!({}), |flag| json!({"is_write_index":flag}));
            }
        }
        if name.is_some() && result.is_empty() {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "alias_missing_exception",
                "missing alias".into(),
            ));
        }
        Ok(Json(Value::Object(result)))
    })
    .await
    .map_err(|_| ApiError::internal())?
}

// Normalize the exact-name routes to a single batch action. Path names are
// authoritative. The body supplies only a name that the path leaves out. It
// may never replace one or supply a second action.
fn named_action(path: &BTreeMap<String, String>, method: Method, body: &[u8]) -> Result<Value> {
    let input = if body.is_empty() || method == Method::DELETE {
        json!({})
    } else {
        parse_json(body)?
    };
    let given = |key: &str| path.get(key).map(String::as_str);
    let mut keys = vec!["is_write_index"];
    if given("index").is_none() {
        keys.push("index");
    }
    if given("name").is_none() {
        keys.push("alias");
    }
    let supplied = query::object(&input, &keys)?;
    let name = |key: &str, field: &str| {
        given(key)
            .or_else(|| supplied.get(field).and_then(Value::as_str))
            .filter(|name| valid_name(name))
            .ok_or_else(|| invalid("expected one exact index and one exact alias"))
    };
    let mut fields = json!({"index":name("index", "index")?,"alias":name("name", "alias")?});
    if method == Method::DELETE {
        if !body.is_empty() {
            return Err(invalid("expected empty alias deletion body"));
        }
        return Ok(json!({"actions":[{"remove":fields}]}));
    }
    if let Some(flag) = supplied.get("is_write_index") {
        fields["is_write_index"] = flag.clone();
    }
    Ok(json!({"actions":[{"add":fields}]}))
}

pub(super) async fn change(
    State(c): State<Arc<Catalog>>,
    Path(path): Path<BTreeMap<String, String>>,
    method: Method,
    scoped: Option<Extension<ScopedGrant>>,
    RawQuery(params): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "alias changes require admin".into(),
        ));
    }
    if headers.contains_key("origin") || params.is_some() {
        return Err(invalid("unsupported alias request"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        c.mirror.require_writer()?;
        // Only POST /_aliases takes a list of actions. PUT /_alias has no name
        // in its path either.
        let named = !path.is_empty() || method == Method::PUT;
        let input = if named {
            named_action(&path, method, &body)?
        } else {
            parse_json(&body)?
        };
        query::object(&input, &["actions"])?;
        let actions = input["actions"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= MAX)
            .ok_or_else(|| invalid("expected 1 to 256 alias actions"))?;
        let _creation = c.creating.try_lock().map_err(|_| {
            ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "index creation already in progress".into(),
            )
        })?;
        // The metadata rename must exclude in-flight catalog sync retries.
        #[allow(clippy::readonly_write_lock)]
        let indices = c.indices.write().map_err(|_| ApiError::internal())?;
        c.namespace.retry(&c.dir)?;
        let mut current = c.aliases.0.write().map_err(|_| ApiError::internal())?;
        let mut next = current.clone();
        for action in actions {
            let (op, params) = query::single(action)?;
            if !named && let Some(names) = params.get("indices") {
                let keys: &[&str] = if op == "add" {
                    &["indices", "alias", "is_write_index"]
                } else {
                    &["indices", "alias"]
                };
                query::object(params, keys)?;
                let alias = query::string(&params["alias"])?;
                if !valid_name(alias)
                    || indices.contains_key(alias)
                    || c.closed.contains(alias)?
                    || c.is_stream(alias)?
                {
                    return Err(invalid("expected a free alias name"));
                }
                let members = Binding::group(names, &indices)?;
                let matches = next.0.get(alias).is_some_and(|b| b.indices == members);
                match op {
                    "add"
                        if params["is_write_index"] == false
                            && (!next.0.contains_key(alias) || matches) =>
                    {
                        next.0.insert(
                            alias.to_owned(),
                            Binding {
                                indices: members,
                                write: Some(false),
                            },
                        );
                    }
                    "remove" if matches => {
                        next.0.remove(alias);
                    }
                    _ => {
                        return Err(invalid(
                            "expected an explicit read-only group and exact target set",
                        ));
                    }
                }
                continue;
            }
            let keys: &[&str] = if op == "add" {
                &["index", "alias", "is_write_index"]
            } else {
                &["index", "alias"]
            };
            let fields = query::object(params, keys)?;
            let index = query::string(&params["index"])?;
            let alias = query::string(&params["alias"])?;
            if c.is_stream(index)? || c.is_stream(alias)? {
                return Err(invalid("aliases cannot target or shadow a data stream"));
            }
            if named && !indices.contains_key(index) {
                return Err(c.absent(index, "missing index"));
            }
            if !valid_name(alias)
                || indices.contains_key(alias)
                || c.closed.contains(alias)?
                || !indices.contains_key(index)
            {
                return Err(invalid("expected a free alias and existing local index"));
            }
            match op {
                "add" if next.single(alias)?.is_none_or(|v| v == index) => {
                    let write = fields
                        .get("is_write_index")
                        .map(|v| {
                            v.as_bool()
                                .ok_or_else(|| invalid("expected boolean is_write_index"))
                        })
                        .transpose()?;
                    if write == Some(true)
                        && indices.get(index).is_some_and(|e| e.import_id.is_some())
                    {
                        return Err(invalid("write aliases cannot target an import index"));
                    }
                    next.0.insert(
                        alias.into(),
                        Binding {
                            indices: vec![index.into()],
                            write,
                        },
                    );
                }
                "remove" if next.single(alias)?.is_some_and(|v| v == index) => {
                    next.0.remove(alias);
                }
                "remove" if named => {
                    return Err(ApiError(
                        StatusCode::NOT_FOUND,
                        "aliases_not_found_exception",
                        "missing alias on target".into(),
                    ));
                }
                _ => return Err(invalid("unsupported alias action or conflicting target")),
            }
        }
        if next.0.len() > MAX {
            return Err(invalid("at most 256 aliases"));
        }
        commit(&c.dir, &mut current, next, |dir| c.namespace.confirm(dir))?;
        Ok(Json(json!({"acknowledged":true})))
    })
    .await
    .map_err(|_| ApiError::internal())?
}

fn commit(
    dir: &std::path::Path,
    current: &mut Map,
    next: Map,
    sync: impl FnOnce(&std::path::Path) -> Result<()>,
) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    next.persist(&mut tmp)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join(FILE)).map_err(|e| e.error)?;
    *current = next;
    sync(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oversized_alias_table_never_replaces_the_current_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut current = Map::default();
        let mut next = Map::default();
        for n in 0..MAX {
            next.0.insert(
                format!("group-{n}"),
                Binding {
                    indices: (0..16).map(|id| format!("index-{id:080}")).collect(),
                    write: Some(false),
                },
            );
        }
        assert!(commit(dir.path(), &mut current, next, |_| Ok(())).is_err());
        assert!(current.0.is_empty());
        assert!(!dir.path().join(FILE).exists());
    }
    #[test]
    fn switch_waits_for_pinned_write_but_miss_never_holds_lock() {
        let aliases = Aliases(RwLock::new(Map(BTreeMap::from([(
            "live".into(),
            Binding {
                indices: vec!["blue".into()],
                write: Some(true),
            },
        )]))));
        let miss = aliases.pin_write("absent", false, false).ok().unwrap();
        assert!(aliases.0.try_write().is_ok());
        assert!(miss.is_none());
        let pinned = aliases.pin_write("live", false, false).ok().unwrap();
        assert!(matches!(
            aliases.0.try_write(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        drop(pinned);
        assert!(aliases.0.try_write().is_ok());
    }
}
