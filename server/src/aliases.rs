//! Single-target read aliases. Lock order: creation, indices, aliases.
//! An alias grant follows the logical name across an administrative switch.
use super::{
    ApiError, Catalog, Entry, Failure, Result, admission, invalid, parse_json, query,
    sync_directory, valid_name,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    sync::{Arc, RwLock},
};

const FILE: &str = ".aliases.json";
const MAX: usize = 256;
type Map = BTreeMap<String, String>;
pub(super) struct Aliases(RwLock<Map>);

impl Aliases {
    pub fn load(
        dir: &std::path::Path,
        indices: &HashMap<String, Entry>,
    ) -> std::result::Result<Self, Failure> {
        let file = dir.join(FILE);
        let aliases: Map = match file.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= 128 * 1024 => {
                serde_json::from_slice(&fs::read(file)?)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
            _ => return Err("invalid alias file".into()),
        };
        if aliases.len() > MAX
            || aliases.iter().any(|(name, index)| {
                !valid_name(name) || indices.contains_key(name) || !indices.contains_key(index)
            })
        {
            return Err("invalid alias or missing target".into());
        }
        Ok(Self(RwLock::new(aliases)))
    }
    pub(super) fn read(&self) -> Result<std::sync::RwLockReadGuard<'_, Map>> {
        self.0.read().map_err(|_| ApiError::internal())
    }
    pub fn resolve(&self, name: &str) -> Result<Option<String>> {
        Ok(self.read()?.get(name).cloned())
    }
    pub fn check_delete(&self, name: &str) -> Result<()> {
        let aliases = self.0.read().map_err(|_| ApiError::internal())?;
        if aliases.contains_key(name) || aliases.values().any(|target| target == name) {
            return Err(invalid("remove the alias before deleting its target"));
        }
        Ok(())
    }
}

pub(super) async fn lookup(
    State(c): State<Arc<Catalog>>,
    Path(name): Path<String>,
    RawQuery(params): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    if headers.contains_key("origin") || params.is_some() || !body.is_empty() || !valid_name(&name)
    {
        return Err(invalid("expected one alias name"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let index = c.aliases.resolve(&name)?.ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                "alias_missing_exception",
                "missing alias".into(),
            )
        })?;
        Ok(Json(json!({index:{"aliases":{name:{}}}})))
    })
    .await
    .map_err(|_| ApiError::internal())?
}

pub(super) async fn change(
    State(c): State<Arc<Catalog>>,
    RawQuery(params): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    if headers.contains_key("origin") || params.is_some() {
        return Err(invalid("unsupported alias request"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        c.mirror.require_writer()?;
        let input = parse_json(&body)?;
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
        let indices = c.indices.read().map_err(|_| ApiError::internal())?;
        let mut current = c.aliases.0.write().map_err(|_| ApiError::internal())?;
        let mut next = current.clone();
        for action in actions {
            let (op, params) = query::single(action)?;
            query::object(params, &["index", "alias"])?;
            let index = query::string(&params["index"])?;
            let alias = query::string(&params["alias"])?;
            if !valid_name(alias) || indices.contains_key(alias) || !indices.contains_key(index) {
                return Err(invalid("expected a free alias and existing local index"));
            }
            match op {
                "add" if next.get(alias).is_none_or(|v| v == index) => {
                    next.insert(alias.into(), index.into());
                }
                "remove" if next.get(alias).is_some_and(|v| v == index) => {
                    next.remove(alias);
                }
                _ => return Err(invalid("unsupported alias action or conflicting target")),
            }
        }
        if next.len() > MAX {
            return Err(invalid("at most 256 aliases"));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&c.dir)?;
        serde_json::to_writer(&mut tmp, &next).map_err(|_| ApiError::internal())?;
        tmp.as_file().sync_all()?;
        tmp.persist(c.dir.join(FILE)).map_err(|e| e.error)?;
        *current = next;
        sync_directory(&c.dir)?;
        Ok(Json(json!({"acknowledged":true})))
    })
    .await
    .map_err(|_| ApiError::internal())?
}
