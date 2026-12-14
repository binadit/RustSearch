//! Shared local storage. Ingest and search use different files and processor types.
//! A lookup pins one immutable definition while another request may replace it.
use super::{
    ApiError, Catalog, Failure, Result, invalid, parse_json, query, sync_directory, valid_name,
};
use axum::{
    body::Bytes,
    http::{HeaderMap, Method, StatusCode},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Arc, RwLock},
};

const MAX_FILE: usize = 1024 * 1024;
const MAX_COUNT: usize = 64;
pub(super) const MAX_DEFINITION: usize = 16 * 1024;

pub(super) trait Definition: Sized {
    const FILE: &'static str;
    const KIND: &'static str;
    fn parse(value: Value) -> Result<Self>;
    fn definition(&self) -> &Value;
}

pub(super) fn validate(definition: &Value, key: &str) -> Result<()> {
    let obj = query::object(definition, &[key, "description"])?;
    if obj.get("description").is_some_and(|s| !s.is_string())
        || serde_json::to_vec(definition)
            .map_err(|_| ApiError::internal())?
            .len()
            > MAX_DEFINITION
    {
        return Err(invalid(
            "expected a pipeline of at most 16 KiB with optional string description",
        ));
    }
    Ok(())
}

pub(super) fn request_name(
    mut params: BTreeMap<String, String>,
    options: Option<String>,
    headers: &HeaderMap,
) -> Result<Option<String>> {
    let name = params.remove("id");
    if headers.contains_key("origin")
        || options.is_some()
        || name.as_deref().is_some_and(|s| !valid_name(s))
    {
        return Err(invalid("unsupported pipeline request"));
    }
    Ok(name)
}

type Map<P> = BTreeMap<String, Arc<P>>;
pub(super) struct Store<P>(RwLock<Map<P>>);

fn definitions<P: Definition>(items: &Map<P>) -> BTreeMap<&str, &Value> {
    items
        .iter()
        .map(|(id, p)| (id.as_str(), p.definition()))
        .collect()
}

impl<P: Definition> Store<P> {
    pub(super) fn load(dir: &Path) -> std::result::Result<Self, Failure> {
        let path = dir.join(P::FILE);
        let mut map = Map::new();
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_FILE as u64 => {
                let entries: BTreeMap<String, Value> = serde_json::from_slice(&fs::read(path)?)?;
                for (id, value) in entries {
                    if !valid_name(&id) || map.len() >= MAX_COUNT {
                        return Err(format!("invalid {} catalog", P::KIND).into());
                    }
                    map.insert(
                        id,
                        Arc::new(
                            P::parse(value).map_err(|_| format!("invalid {} pipeline", P::KIND))?,
                        ),
                    );
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(format!("invalid {} catalog file", P::KIND).into()),
        }
        Ok(Self(RwLock::new(map)))
    }
    fn missing() -> ApiError {
        ApiError(
            StatusCode::NOT_FOUND,
            "resource_not_found_exception",
            format!("missing {} pipeline", P::KIND),
        )
    }
    pub(super) fn get(&self, id: &str) -> Result<Arc<P>> {
        if !valid_name(id) {
            return Err(invalid("invalid pipeline name"));
        }
        self.0
            .read()
            .map_err(|_| ApiError::internal())?
            .get(id)
            .cloned()
            .ok_or_else(Self::missing)
    }
    // Read/delete of a missing resource returns 404. Selection on another
    // request is instead an invalid option, matching the reference API.
    pub(super) fn resolve(&self, id: &str) -> Result<Arc<P>> {
        self.get(id).map_err(|e| {
            if e.0 == StatusCode::NOT_FOUND {
                invalid(&format!("unknown {} pipeline", P::KIND))
            } else {
                e
            }
        })
    }
    pub(super) fn manage(
        &self,
        c: &Catalog,
        method: Method,
        name: Option<String>,
        body: Bytes,
    ) -> Result<Value> {
        if method != Method::PUT && !body.is_empty() {
            return Err(invalid("unexpected pipeline body"));
        }
        if matches!(method, Method::GET | Method::HEAD) {
            if let Some(id) = name {
                let pipeline = self.get(&id)?;
                return Ok(json!({id:pipeline.definition()}));
            }
            let items = self.0.read().map_err(|_| ApiError::internal())?;
            return Ok(json!(definitions(&items)));
        }
        c.mirror.require_writer()?;
        let id = name.ok_or_else(Self::missing)?;
        let _edit = c
            .creating
            .try_lock()
            .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "busy", "catalog busy".into()))?;
        let mut next = self.0.read().map_err(|_| ApiError::internal())?.clone();
        match method {
            Method::PUT => {
                next.insert(id, Arc::new(P::parse(parse_json(&body)?)?));
            }
            Method::DELETE => {
                next.remove(&id).ok_or_else(Self::missing)?;
            }
            _ => return Err(invalid("unsupported pipeline operation")),
        }
        // Keep readers on the old catalog until the replacement file is durable.
        let mut tmp = tempfile::NamedTempFile::new_in(&c.dir)?;
        serde_json::to_writer(&mut tmp, &definitions(&next)).map_err(|_| ApiError::internal())?;
        if next.len() > MAX_COUNT || tmp.as_file().metadata()?.len() > MAX_FILE as u64 {
            return Err(invalid(&format!("{} catalog full", P::KIND)));
        }
        tmp.as_file().sync_all()?;
        let mut current = self.0.write().map_err(|_| ApiError::internal())?;
        tmp.persist(c.dir.join(P::FILE)).map_err(|e| e.error)?;
        *current = next;
        sync_directory(&c.dir)?;
        Ok(json!({"acknowledged":true}))
    }
}
