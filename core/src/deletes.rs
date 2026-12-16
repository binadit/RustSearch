//! Delete history belongs to the same Tantivy commit as the rows and sequence
//! counter. No hidden documents can leak into match_all, scoring or aggregation.
use super::{Error, Result, Revision, validate_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const TTL_MS: u64 = 60_000;
const MAX_ENTRIES: usize = 32_768;
const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Marker {
    pub version: u64,
    expires_ms: u64,
}

pub(super) type History = BTreeMap<String, Marker>;

pub(super) fn now_ms() -> Result<u64> {
    use std::time::SystemTime;
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| Error::WriterUnavailable)?
        .as_millis()
        .try_into()
        .map_err(|_| Error::WriterUnavailable)
}

impl Marker {
    pub fn new(version: u64, now: u64) -> Self {
        Self {
            version,
            expires_ms: now.saturating_add(TTL_MS),
        }
    }

    pub fn active(self, now: u64) -> bool {
        now < self.expires_ms
    }
}

pub(super) fn load(data: &str, now: u64) -> Result<(Revision, History)> {
    let (clock, mut deleted) = decode(data)?;
    deleted.retain(|_, marker| marker.active(now));
    Ok((clock, deleted))
}

// Validate the committed bytes before applying expiration. The offline
// verifier and writer must agree even if the wall clock moved backwards.
pub(super) fn decode(data: &str) -> Result<(Revision, History)> {
    #[derive(Deserialize)]
    struct Payload {
        #[serde(flatten)]
        clock: Revision,
        #[serde(default)]
        deleted: History,
    }
    if data.len() > MAX_BYTES {
        return Err(Error::Corrupt);
    }
    let Payload { clock, deleted } = serde_json::from_str(data).map_err(|_| Error::Corrupt)?;
    // Revision::fresh has always used 52 random bits plus one. The first
    // versioned writer allowed the full u64 marker range, including zero.
    if !(1..=(1_u64 << 52)).contains(&clock.primary_term)
        || clock.seq_no > i64::MAX as u64
        || deleted.len() > MAX_ENTRIES
        || deleted
            .iter()
            .any(|(id, marker)| validate_id(id).is_err() || marker.expires_ms == 0)
    {
        return Err(Error::Corrupt);
    }
    Ok((clock, deleted))
}

/// Validate the entire input before discarding expired entries. Even an old
/// snapshot must meet the same byte and count limits as a live commit.
pub(super) fn restored(
    clock: Revision,
    value: serde_json::Value,
    now: u64,
) -> Result<(History, String)> {
    if value.as_object().ok_or(Error::Corrupt)?.len() > MAX_ENTRIES {
        return Err(Error::DeleteCapacity);
    }
    let mut history: History = serde_json::from_value(value).map_err(|_| Error::Corrupt)?;
    for (id, marker) in &history {
        validate_id(id)?;
        if marker.version > i64::MAX as u64
            || marker.expires_ms == 0
            || marker.expires_ms > now.saturating_add(TTL_MS)
        {
            return Err(Error::Corrupt);
        }
    }
    let encoded = payload(clock, &history)?;
    let count = history.len();
    history.retain(|_, marker| marker.active(now));
    let encoded = if count == history.len() {
        encoded
    } else {
        payload(clock, &history)?
    };
    Ok((history, encoded))
}

pub(super) fn payload(clock: Revision, deleted: &History) -> Result<String> {
    #[derive(Serialize)]
    struct Payload<'a> {
        #[serde(flatten)]
        clock: Revision,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        deleted: &'a History,
    }
    // Bound the encoded bytes too: control characters may expand sixfold.
    struct Limited(Vec<u8>);
    impl std::io::Write for Limited {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            if data.len() > MAX_BYTES - self.0.len() {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            self.0.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    if deleted.len() > MAX_ENTRIES {
        return Err(Error::DeleteCapacity);
    }
    let mut buffer = Limited(Vec::new());
    serde_json::to_writer(&mut buffer, &Payload { clock, deleted })
        .map_err(|_| Error::DeleteCapacity)?;
    String::from_utf8(buffer.0).map_err(|_| Error::Corrupt)
}

#[test]
fn old_clock_and_expiration_are_stable_across_rewrites() {
    let (clock, mut deleted) = load(r#"{"seq_no":7,"primary_term":1}"#, 0).unwrap();
    assert!(deleted.is_empty());
    deleted.insert("a".into(), Marker::new(0, 100));
    let bytes = payload(clock, &deleted).unwrap();
    let (saved, history) = load(&bytes, 60_099).unwrap();
    assert_eq!(saved, clock);
    assert_eq!(history["a"].version, 0);
    assert!(
        load(&payload(saved, &history).unwrap(), 60_100)
            .unwrap()
            .1
            .is_empty()
    );
}

#[test]
fn commit_payload_bounds_preserve_legacy_versions() {
    use serde_json::json;
    let valid = json!({
        "seq_no":i64::MAX,"primary_term":1_u64<<52,
        "deleted":{
            "a":{"version":0,"expires_ms":u64::MAX},
            "b":{"version":u64::MAX,"expires_ms":u64::MAX}
        }
    });
    let (clock, history) = load(&valid.to_string(), 1).unwrap();
    assert_eq!(clock.seq_no, i64::MAX as u64);
    assert_eq!(history["a"].version, 0);
    assert_eq!(history["b"].version, u64::MAX);
    for (field, value) in [
        ("primary_term", 0),
        ("primary_term", (1_u64 << 52) + 1),
        ("seq_no", i64::MAX as u64 + 1),
    ] {
        let mut bad = valid.clone();
        bad[field] = json!(value);
        assert!(
            matches!(load(&bad.to_string(), 1), Err(Error::Corrupt)),
            "{field}"
        );
    }
    let mut bad = valid;
    bad["deleted"]["a"]["expires_ms"] = json!(0);
    assert!(matches!(load(&bad.to_string(), 1), Err(Error::Corrupt)));
}
