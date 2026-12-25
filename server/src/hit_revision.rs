//! `version` and `seq_no_primary_term` of a search: what a client needs to
//! guard a write to a hit without reading the document again.
use super::{ApiError, Result, invalid};
use rustsearch_core::{Revision, SearchResult};
use serde_json::{Value, json};

#[derive(Clone, Copy, Default)]
pub(crate) struct Wanted {
    version: bool,
    revision: bool,
}

pub(crate) struct Found(Wanted, Vec<(u64, Option<Revision>)>);

impl Wanted {
    pub(crate) fn take(body: &mut Value) -> Result<Self> {
        let mut flag = |name: &str| match body.as_object_mut().and_then(|b| b.remove(name)) {
            None => Ok(false),
            Some(Value::Bool(value)) => Ok(value),
            Some(_) => Err(invalid("version and seq_no_primary_term must be booleans")),
        };
        Ok(Self {
            version: flag("version")?,
            revision: flag("seq_no_primary_term")?,
        })
    }

    /// Note them before the response takes the hits apart.
    pub(crate) fn note(self, result: &SearchResult) -> Found {
        let wanted = self.version || self.revision;
        let hits = result.hits.iter().filter(|_| wanted);
        Found(self, hits.map(|hit| hit.stored).collect())
    }
}

impl Found {
    pub(crate) fn apply(self, out: &mut Value) -> Result<()> {
        let Self(wanted, found) = self;
        if found.is_empty() {
            return Ok(());
        }
        let hits = out["hits"]["hits"]
            .as_array_mut()
            .filter(|hits| hits.len() == found.len())
            .ok_or_else(ApiError::internal)?;
        for (hit, (version, revision)) in hits.iter_mut().zip(found) {
            if wanted.version {
                hit["_version"] = json!(version);
            }
            // A document from before revisions has none until it is replaced.
            if let Some(revision) = revision.filter(|_| wanted.revision) {
                hit["_seq_no"] = json!(revision.seq_no);
                hit["_primary_term"] = json!(revision.primary_term);
            }
        }
        Ok(())
    }
}
