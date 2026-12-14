//! Local, operator-driven retirement. A preview never changes timestamps.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

const JOURNAL: &str = "retention.json";

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct History {
    stream_uuid: String,
    pub(super) first: u64,
    sealed_at: Vec<u64>,
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| ApiError::internal())
}

impl History {
    pub(super) fn valid(&self, m: &Manifest) -> bool {
        self.first > 0
            && m.generation >= 2
            && valid_uuid(&self.stream_uuid)
            && (if self.first == 1 {
                self.stream_uuid == m.uuid
            } else {
                !m.ids().any(|id| id == self.stream_uuid)
            })
            && self.sealed_at.len() == m.following.len()
            && self.sealed_at.is_sorted()
            && !self.sealed_at.contains(&0)
    }
    pub(super) fn seal(&mut self) -> Result<()> {
        // Round up to avoid retiring any fraction of a second early.
        let t = now()?.checked_add(1).ok_or_else(ApiError::internal)?;
        if self.sealed_at.last().is_some_and(|last| *last > t) {
            return Err(ApiError::internal());
        }
        self.sealed_at.push(t);
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    keep_for_days: u64,
    #[serde(default = "preview")]
    dry_run: bool,
    action: Option<String>,
    candidate_uuid: Option<String>,
}
fn preview() -> bool {
    true
}

pub(super) async fn handle(
    State(c): State<Arc<Catalog>>,
    Path(name): Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    if !cfg!(unix)
        || !c.streams.enabled
        || headers.contains_key("origin")
        || !valid_name(&name)
        || uri.path() != format!("/_rustsearch/streams/{name}/retention")
        || uri.query().is_some()
    {
        return Err(invalid(
            "expected one literal stream in a standalone Unix catalog",
        ));
    }
    let req: Request =
        serde_json::from_slice(&body).map_err(|_| invalid("invalid retention request"))?;
    if !(1..=3650).contains(&req.keep_for_days) {
        return Err(invalid("keep_for_days must be 1..3650"));
    }
    let mut flags = headers.get_all("x-rustsearch-stream-retention").iter();
    let opt = flags.next();
    let expected = condition(&headers)?.map(str::to_owned);
    if req.dry_run {
        if opt.is_some() || req.action.is_some() || req.candidate_uuid.is_some() {
            return Err(invalid("preview accepts only keep_for_days and dry_run"));
        }
    } else if opt.is_none_or(|v| v != "true")
        || flags.next().is_some()
        || expected.is_none()
        || !req.candidate_uuid.as_deref().is_some_and(valid_uuid)
        || !matches!(req.action.as_deref(), Some("initialize" | "quarantine"))
    {
        return Err(invalid(
            "apply requires explicit opt-in, If-Match, action and candidate_uuid",
        ));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        run(&c, &name, req, expected.as_deref())
    })
    .await
    .map_err(|_| ApiError::internal())?
}

fn stale() -> ApiError {
    ApiError(
        StatusCode::PRECONDITION_FAILED,
        "precondition_failed",
        "stream identity or proposed action changed".into(),
    )
}

fn run(c: &Catalog, name: &str, req: Request, expected: Option<&str>) -> Result<Json<Value>> {
    c.mirror.require_writer()?;
    let _creation = c.creating.lock().map_err(|_| ApiError::internal())?;
    let current = c.streams.get(name)?;
    if expected.is_some() && current.as_ref().map(|s| s.uuid()) != expected {
        return Err(stale());
    }
    let current = current.ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "index_not_found_exception",
            "missing stream".into(),
        )
    })?;
    let root = c.dir.join(format!("index-.ds-{name}-000001"));
    let mut m = Manifest::read(&root)?;
    m.inspect(&root, false)?;
    m.verify(&current)?;
    let candidate = current.sealed.first().map(|b| b.uuid.as_str());
    let sealed_at = m
        .retention
        .as_ref()
        .and_then(|r| r.sealed_at.first().copied());
    let eligible_at = sealed_at
        .map(|t| {
            t.checked_add(req.keep_for_days * 86400)
                .ok_or_else(ApiError::internal)
        })
        .transpose()?;
    let action = match (candidate, eligible_at) {
        (None, _) => "none",
        (_, None) => "initialize",
        (_, Some(t)) if now()? >= t => "quarantine",
        _ => "wait",
    };
    let reply = Json(
        json!({"dry_run":req.dry_run,"keep_for_days":req.keep_for_days,"active_uuid":current.uuid(),"candidate_uuid":candidate,"action":action,"sealed_at":sealed_at,"eligible_at":eligible_at}),
    );
    if req.dry_run {
        return Ok(reply);
    }
    if req.action.as_deref() != Some(action) || req.candidate_uuid.as_deref() != candidate {
        return Err(stale());
    }
    drop(current);
    let mut stream = {
        let _indices = c.indices.write().map_err(|_| ApiError::internal())?;
        let mut entries = c
            .streams
            .entries
            .write()
            .map_err(|_| ApiError::internal())?;
        take(entries.get_mut(name).ok_or_else(ApiError::internal)?)?
    };
    if action == "initialize" {
        let mut history = History {
            stream_uuid: m.uuid.clone(),
            first: 1,
            sealed_at: vec![],
        };
        for _ in &stream.sealed {
            history.seal()?;
        }
        m.retention = Some(history);
        m.format = 3;
        rollover::persist(&root, FILE, &m)?;
        sync_directory(&root)?;
    } else {
        let first = stream.sealed.remove(0);
        first
            .entry
            .generation
            .into_inner()
            .map_err(|_| ApiError::internal())?
            .index
            .close()?;
        quarantine(&root, &mut m, sync_directory)?;
    }
    stream.history = m.retention;
    c.streams
        .entries
        .write()
        .map_err(|_| ApiError::internal())?
        .insert(name.into(), Some(Arc::new(stream)));
    Ok(reply)
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    tx: String,
    name: String,
    stream_uuid: String,
    active: String,
    candidate: String,
    number: u64,
    successor: String,
    sealed_at: u64,
}

fn directory(path: &Dir) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(ApiError::internal()),
    }
}

impl Receipt {
    fn dest(&self, root: &Dir) -> Result<PathBuf> {
        Ok(root.parent().ok_or_else(ApiError::internal)?.join(format!(
            ".retired-generation-{}-{}",
            self.candidate, self.tx
        )))
    }
    // Before publication the old manifest owns the data. After publication
    // finish the move, or confirm that it already reached this exact receipt.
    pub(super) fn finish(
        &self,
        root: &Dir,
        m: &Manifest,
        mut sync: impl FnMut(&Dir) -> std::io::Result<()>,
    ) -> Result<()> {
        let dest = self.dest(root)?;
        if !directory(&dest)? || read_file::<Receipt>(&dest.join("receipt.json"))? != *self {
            return Err(ApiError::internal());
        }
        let source = root.join(data(self.number as usize, &self.candidate));
        let payload = dest.join("payload");
        let committed = m.first() != self.number;
        match (committed, directory(&source)?, directory(&payload)?) {
            (true, true, false) => fs::rename(source, payload)?,
            (true, false, true) | (false, true, false) => (),
            _ => return Err(ApiError::internal()),
        }
        sync(&dest)?;
        sync(root)?;
        fs::remove_file(root.join(JOURNAL))?;
        sync(root)?;
        Ok(())
    }
}

pub(super) fn pending(
    root: &Dir,
    m: &Manifest,
    recover: bool,
    allowed: &mut std::collections::BTreeSet<String>,
) -> Result<Option<Receipt>> {
    let journal = root.join(JOURNAL);
    match journal.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(_) if recover => (),
        _ => return Err(ApiError::internal()),
    }
    let r: Receipt = read_file(&journal)?;
    let h = m.retention.as_ref().ok_or_else(ApiError::internal)?;
    if r.name != m.name
        || r.stream_uuid != h.stream_uuid
        || r.active != m.current()
        || r.number == 0
        || !valid_uuid(&r.tx)
        || !valid_uuid(&r.candidate)
        || r.sealed_at == 0
        || (r.number == 1) != (r.candidate == h.stream_uuid)
    {
        return Err(ApiError::internal());
    }
    if r.number == h.first {
        if r.candidate != m.uuid
            || m.following.first() != Some(&r.successor)
            || h.sealed_at.first() != Some(&r.sealed_at)
        {
            return Err(ApiError::internal());
        }
    } else if r.number.checked_add(1) == Some(h.first)
        && m.uuid == r.successor
        && !m.ids().any(|id| id == r.candidate)
    {
        allowed.insert(data(r.number as usize, &r.candidate));
    } else {
        return Err(ApiError::internal());
    }
    allowed.insert(JOURNAL.into());
    Ok(Some(r))
}

pub(super) fn quarantine(
    root: &Dir,
    m: &mut Manifest,
    mut sync: impl FnMut(&Dir) -> std::io::Result<()>,
) -> Result<()> {
    let h = m.retention.as_mut().ok_or_else(ApiError::internal)?;
    let receipt = Receipt {
        tx: generate_id()?,
        name: m.name.clone(),
        stream_uuid: h.stream_uuid.clone(),
        active: m.following.last().ok_or_else(ApiError::internal)?.clone(),
        candidate: m.uuid.clone(),
        number: h.first,
        successor: m.following.first().ok_or_else(ApiError::internal)?.clone(),
        sealed_at: *h.sealed_at.first().ok_or_else(ApiError::internal)?,
    };
    let dest = receipt.dest(root)?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dest)?;
    rollover::persist(&dest, "receipt.json", &receipt)?;
    sync(&dest)?;
    sync(root.parent().ok_or_else(ApiError::internal)?)?;
    rollover::persist(root, JOURNAL, &receipt)?;
    sync(root)?;
    h.first = h.first.checked_add(1).ok_or_else(ApiError::internal)?;
    h.sealed_at.remove(0);
    m.uuid = m.following.remove(0);
    rollover::persist(root, FILE, m)?;
    sync(root)?;
    receipt.finish(root, m, sync)
}
