//! Explicit opt-in because a single-target rollover changes the read set.
use super::{Map, commit};
use crate::{
    ApiError, Catalog, Entry, Initial, Result, ScopedGrant, admission, invalid, mapping_from_value,
    parse_json, query, sync_directory, valid_name,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use std::{collections::HashMap, fs, path::Path as FsPath, sync::Arc};

#[derive(serde::Deserialize)]
pub(crate) struct Names {
    index: String,
    fresh: Option<String>,
}

pub(crate) async fn handle(
    State(c): State<Arc<Catalog>>,
    Path(Names {
        index: alias,
        fresh,
    }): Path<Names>,
    Query(options): Query<Vec<(String, String)>>,
    scoped: Option<Extension<ScopedGrant>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "rollover requires admin".into(),
        ));
    }
    let dry = match options.as_slice() {
        [] => false,
        [(key, value)] if key == "dry_run" => value
            .parse::<bool>()
            .map_err(|_| invalid("expected boolean dry_run"))?,
        _ => return Err(invalid("expected only dry_run")),
    };
    let mut flags = headers.get_all("x-rustsearch-single-target").iter();
    let opt = flags.next();
    if !valid_name(&alias)
        || fresh.as_ref().is_some_and(|s| !valid_name(s))
        || headers.contains_key("origin")
        || headers.contains_key("x-rustsearch-import-id")
        || flags.next().is_some()
        || opt.is_some_and(|v| v != "true")
    {
        return Err(invalid(
            "expected exact names and x-rustsearch-single-target: true for rollover",
        ));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if headers.contains_key("x-rustsearch-stream-rollover")
            || headers.contains_key("if-match")
            || (dry && c.is_stream(&alias)?)
        {
            if fresh.is_some() || headers.contains_key("x-rustsearch-single-target") {
                return Err(invalid("stream rollover derives its own backing name"));
            }
            return crate::streams::rollover(&c, &alias, dry, &headers, &body);
        }
        if !dry && !headers.contains_key("x-rustsearch-single-target") {
            return Err(invalid(
                "expected x-rustsearch-single-target: true for rollover",
            ));
        }
        run(&c, alias, fresh, dry, &body)
    })
    .await
    .map_err(|_| ApiError::internal())?
}

fn increment_name(old: &str) -> Result<String> {
    let bad = || invalid("expected a trailing hyphen and an incrementable decimal index number");
    let (prefix, digits) = old.rsplit_once('-').ok_or_else(bad)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let next = digits
        .parse::<i32>()
        .ok()
        .and_then(|n| n.checked_add(1))
        .ok_or_else(bad)?;
    let name = format!("{prefix}-{next:06}");
    if !valid_name(&name) {
        return Err(invalid("invalid or oversized generated index name"));
    }
    Ok(name)
}

fn run(
    c: &Catalog,
    alias: String,
    requested: Option<String>,
    dry: bool,
    body: &[u8],
) -> Result<Json<Value>> {
    c.mirror.require_writer()?;
    let mut input = if body.is_empty() {
        json!({})
    } else {
        parse_json(body)?
    };
    query::object(&input, &["conditions", "mappings"])?;
    let conditions = input
        .as_object_mut()
        .and_then(|m| m.remove("conditions"))
        .unwrap_or_else(|| json!({}));
    let limit = query::object(&conditions, &["max_docs"])?
        .get("max_docs")
        .map(|v| {
            v.as_u64()
                .filter(|n| i64::try_from(*n).is_ok())
                .ok_or_else(|| invalid("expected nonnegative max_docs"))
        })
        .transpose()?;
    let _creation = c.creating.try_lock().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "index creation already in progress".into(),
        )
    })?;
    let (old, fresh, count) = {
        let indices = c.indices.read().map_err(|_| ApiError::internal())?;
        let aliases = c.aliases.read()?;
        // Creation serializes stream and template changes through publication.
        if c.is_stream(&alias)? {
            return Err(invalid("rollover requires an explicit write alias"));
        }
        let binding = aliases
            .0
            .get(&alias)
            .filter(|b| b.write == Some(true))
            .ok_or_else(|| invalid("expected an explicit write alias"))?;
        let source = indices
            .get(binding.single()?)
            .filter(|entry| entry.import_id.is_none())
            .ok_or_else(|| invalid("expected a local source without import marker"))?;
        // Derive the target under the same lock as the alias lookup. Never
        // skip a collision, including a directory from an interrupted switch.
        let fresh = match requested {
            Some(name) => name,
            None => increment_name(binding.single()?)?,
        };
        if c.is_stream(&fresh)? {
            return Err(occupied());
        }
        check_free(&c.dir, &fresh, &indices, &aliases)?;
        if c.capacity(indices.len())? >= 32 {
            return Err(invalid("this server supports up to 32 open indexes"));
        }
        (
            binding.single()?.clone(),
            fresh,
            source.read()?.index.num_docs(),
        )
    };
    let Initial::Empty(schema, None) = mapping_from_value(input, c.templates.resolve(&fresh)?)?
    else {
        return Err(invalid(
            "rollover requires mappings or a matching template without an import marker",
        ));
    };
    rustsearch_core::validate_mapping(&schema)?;
    let result = |count: u64| {
        let matched = limit.is_none_or(|n| count >= n);
        let rolled = matched && !dry;
        let conditions = limit.map_or_else(
            || json!({}),
            |n| json!({format!("[max_docs: {n}]"):matched}),
        );
        Json(json!({
            "old_index":old, "new_index":fresh, "conditions":conditions,
            "dry_run":dry, "rolled_over":rolled, "acknowledged":rolled,
            "shards_acknowledged":rolled
        }))
    };
    if dry || limit.is_some_and(|n| count < n) {
        return Ok(result(count));
    }
    // Prepare the empty index without blocking other readers and writers.
    let staging = tempfile::Builder::new()
        .prefix(".creating-")
        .tempdir_in(&c.dir)?;
    drop(rustsearch_core::Index::create(staging.path(), schema)?);
    sync_directory(staging.path())?;
    // Creation serializes alias changes. Existing alias references block deletion.
    // Drain physical and alias writes before a final threshold check.
    let mut indices = c.indices.write().map_err(|_| ApiError::internal())?;
    let mut aliases = c.aliases.0.write().map_err(|_| ApiError::internal())?;
    let count = indices
        .get(&old)
        .ok_or_else(ApiError::internal)?
        .read()?
        .index
        .num_docs();
    if limit.is_none_or(|n| count >= n) {
        let _dirty = c.mirror.write_guard(true)?;
        let published = publish(
            &c.dir,
            staging,
            &mut indices,
            &mut aliases,
            &alias,
            &fresh,
            |dir| c.namespace.confirm(dir),
        );
        // The fresh index may be registered even when confirmation failed.
        #[cfg(unix)]
        if c.translog
            && let Some(entry) = indices.get_mut(&fresh)
        {
            entry.attach_translog(&c.dir.join(format!("index-{fresh}")))?;
        }
        published?;
    }
    Ok(result(count))
}

fn occupied() -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "resource_already_exists_exception",
        "target name unavailable".into(),
    )
}

fn check_free(
    dir: &FsPath,
    fresh: &str,
    indices: &HashMap<String, Entry>,
    aliases: &Map,
) -> Result<()> {
    let on_disk = match dir.join(format!("index-{fresh}")).symlink_metadata() {
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err.into()),
    };
    if on_disk || indices.contains_key(fresh) || aliases.0.contains_key(fresh) {
        return Err(occupied());
    }
    Ok(())
}

// The data directory has one owner. A crash before alias publication can leave
// an unbound index. Never infer ownership, remove it or attach it on retry.
fn publish(
    dir: &FsPath,
    stage: tempfile::TempDir,
    indices: &mut HashMap<String, Entry>,
    aliases: &mut Map,
    alias: &str,
    fresh: &str,
    sync: impl Fn(&FsPath) -> Result<()>,
) -> Result<()> {
    check_free(dir, fresh, indices, aliases)?;
    let mut next = aliases.clone();
    next.0
        .get_mut(alias)
        .ok_or_else(ApiError::internal)?
        .indices = vec![fresh.to_owned()];
    let dest = dir.join(format!("index-{fresh}"));
    fs::rename(stage.path(), &dest)?;
    indices.insert(fresh.into(), Entry::open(&dest)?);
    sync(dir)?;
    commit(dir, aliases, next, sync)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aliases::{Binding, FILE};
    use std::cell::Cell;
    #[test]
    fn exact_decimal_suffix_width_and_overflow() {
        for (old, new) in [
            ("logs-0", "logs-000001"),
            ("a-b-00000001", "a-b-000002"),
            ("logs-999999", "logs-1000000"),
            ("logs-2147483646", "logs-2147483647"),
        ] {
            assert_eq!(increment_name(old).ok().as_deref(), Some(new));
        }
        for old in [
            "logs1",
            "logs-",
            "logs-2a",
            "logs-+2",
            "logs-３",
            "logs-2147483647",
            "logs-99999999999999999999",
        ] {
            assert!(increment_name(old).is_err());
        }
        assert!(increment_name(&format!("{}-1", "a".repeat(121))).is_ok());
        assert!(increment_name(&format!("{}-1", "a".repeat(122))).is_err());
    }

    #[test]
    fn failed_directory_sync_before_or_after_alias_rename() {
        for failure in [1, 2] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let stage = tempfile::tempdir_in(dir).unwrap();
            let schema =
                query::mappings(&json!({"mappings":{"properties":{"tag":{"type":"keyword"}}}}))
                    .ok()
                    .unwrap();
            drop(rustsearch_core::Index::create(stage.path(), schema).unwrap());
            let mut indices = HashMap::new();
            let mut aliases = Map::default();
            let mut old = Map::default();
            old.0.insert(
                "live".into(),
                Binding {
                    indices: vec!["blue".into()],
                    write: Some(true),
                },
            );
            commit(dir, &mut aliases, old, |p| {
                sync_directory(p).map_err(Into::into)
            })
            .ok()
            .unwrap();
            let calls = Cell::new(0);
            let result = publish(
                dir,
                stage,
                &mut indices,
                &mut aliases,
                "live",
                "green",
                |path| {
                    calls.set(calls.get() + 1);
                    if calls.get() == failure {
                        Err(std::io::Error::other("injected sync failure").into())
                    } else {
                        sync_directory(path).map_err(Into::into)
                    }
                },
            );
            assert!(result.is_err());
            assert!(indices.contains_key("green"));
            let expected = if failure == 1 { "blue" } else { "green" };
            assert_eq!(aliases.single("live").ok().flatten().unwrap(), expected);
            let disk: Value = serde_json::from_slice(&fs::read(dir.join(FILE)).unwrap()).unwrap();
            assert_eq!(disk["live"]["index"], expected);
        }
    }
}
