//! A stream keeps its original root. Only the manifest changes the read set.
use super::*;

pub(super) fn persist<T: Serialize>(root: &Dir, name: &str, value: &T) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root.parent().ok_or_else(ApiError::internal)?)?;
    let encoded = serde_json::to_vec(value).map_err(|_| ApiError::internal())?;
    if encoded.len() > 128 * 1024 {
        return Err(invalid("stream metadata too large"));
    }
    file.write_all(&encoded)?;
    file.as_file().sync_all()?;
    if name != FILE {
        file.persist_noclobber(root.join(name))
            .map_err(|_| ApiError::internal())?;
    } else {
        file.persist(root.join(name))
            .map_err(|_| ApiError::internal())?;
    }
    Ok(())
}

// Every boundary below leaves enough information to open either the old
// generation or the new one. Never resume writes after an uncertain sync.
pub(super) fn publish(
    root: &Dir,
    m: &mut Manifest,
    stage: tempfile::TempDir,
    mut sync: impl FnMut(&Dir) -> std::io::Result<()>,
) -> Result<Backing> {
    let intent = Intent {
        name: m.name.clone(),
        previous: m.current().to_owned(),
        next: generate_id()?,
        number: m.next_number()?,
    };
    let number = intent.number as usize;
    let dest = root.join(data(number, &intent.next));
    match dest.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        _ => return Err(ApiError::internal()),
    }
    persist(root, PENDING, &intent)?;
    sync(root)?;
    fs::rename(stage.path(), &dest)?;
    sync(root)?;
    let next = Backing::open(root, m, number, &intent.next)?;
    m.generation = intent.number;
    m.following.push(intent.next);
    if let Some(history) = m.retention.as_mut() {
        history.seal()?;
    } else {
        m.format = 2;
    }
    persist(root, FILE, m)?;
    sync(root)?;
    fs::remove_file(root.join(PENDING))?;
    sync(root)?;
    Ok(next)
}

pub(crate) fn rollover(
    c: &Catalog,
    name: &str,
    dry: bool,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Json<Value>> {
    if !c.streams.enabled
        || !cfg!(unix)
        || !body.is_empty() && super::super::parse_json(body)? != json!({})
    {
        return Err(invalid(
            "stream rollover requires a standalone Unix catalog and no options",
        ));
    }
    let mut flags = headers.get_all("x-rustsearch-stream-rollover").iter();
    let opt = flags.next();
    let expected = condition(headers)?;
    if flags.next().is_some()
        || opt.is_some_and(|v| v != "true")
        || !dry && (expected.is_none() || opt.is_none())
    {
        return Err(invalid(
            "stream rollover requires x-rustsearch-stream-rollover: true and If-Match",
        ));
    }
    c.mirror.require_writer()?;
    let _creation = c.creating.lock().map_err(|_| ApiError::internal())?;
    let current = c.streams.get(name)?;
    if expected.is_some() && current.as_ref().map(|s| s.uuid()) != expected {
        return Err(ApiError(
            StatusCode::PRECONDITION_FAILED,
            "precondition_failed",
            "stream identity differs".into(),
        ));
    }
    let current = current.ok_or_else(|| invalid("expected a stream"))?;
    let physical = c.indices.read().map_err(|_| ApiError::internal())?.len();
    if current.len() >= 16 || c.capacity(physical)? >= 32 {
        return Err(invalid("stream or catalog capacity exhausted"));
    }
    let root = c.dir.join(format!("index-.ds-{name}-000001"));
    let mut manifest = Manifest::read(&root)?;
    manifest.inspect(&root, false)?;
    manifest.verify(&current)?;
    let (template, schema) = c.templates.resolve_stream(name)?;
    if template != manifest.template || schema != manifest.schema {
        return Err(invalid("stream template changed"));
    }
    let response = Json(
        json!({"old_index":current.active.name,"new_index":format!(".ds-{name}-{:06}",manifest.next_number()?),"dry_run":dry,"rolled_over":!dry,"acknowledged":!dry,"shards_acknowledged":!dry,"conditions":{}}),
    );
    if dry {
        return Ok(response);
    }
    drop(current);
    // Keep serving reads and writes until the new empty index is ready.
    let stage = tempfile::Builder::new()
        .prefix(".creating-stream-")
        .tempdir_in(&c.dir)?;
    Index::create(stage.path(), schema)?.close()?;
    for child in fs::read_dir(stage.path())? {
        let file = child?;
        if !file.file_type()?.is_file() {
            return Err(ApiError::internal());
        }
        fs::File::open(file.path())?.sync_all()?;
    }
    sync_directory(stage.path())?;
    let mut stream = {
        let _indices = c.indices.write().map_err(|_| ApiError::internal())?;
        let mut entries = c
            .streams
            .entries
            .write()
            .map_err(|_| ApiError::internal())?;
        take(entries.get_mut(name).ok_or_else(ApiError::internal)?)?
    };
    let next = publish(&root, &mut manifest, stage, sync_directory)?;
    stream.history = manifest.retention;
    stream
        .sealed
        .push(std::mem::replace(&mut stream.active, next));
    c.streams
        .entries
        .write()
        .map_err(|_| ApiError::internal())?
        .insert(name.into(), Some(Arc::new(stream)));
    Ok(response)
}
