//! Strict JSON column selection shared by the CAT tables.
use super::{Result, invalid};

pub(super) enum Table {
    Count,
    Indices,
    Aliases,
    Shards,
    Segments,
    Health,
    Templates,
    Nodes,
    Manager,
    Plugins,
    Pending,
    Tasks,
    Repositories,
    Snapshots,
    Recovery,
    Allocation,
    Replication,
    Attributes,
    Fielddata,
}

impl Table {
    /// Each column starts with its default spelling. Alternate spellings
    /// retain the requested JSON key, even when selecting the same value.
    fn schema(&self) -> &'static [&'static [&'static str]] {
        match self {
            Self::Indices => &[
                &["index", "i", "idx"],
                &["docs.count", "dc", "docsCount"],
                &["status", "s"],
                &["health", "h"],
            ],
            Self::Count => &[
                &["epoch", "t", "time"],
                &["timestamp", "ts", "hms", "hhmmss"],
                &["count", "dc", "docs.count", "docsCount"],
            ],
            Self::Health => &[
                &["epoch", "t", "time"],
                &["timestamp", "ts", "hms", "hhmmss"],
                &["cluster", "cl"],
                &["status", "st"],
                &["node.total", "nt", "nodeTotal"],
                &["node.data", "nd", "nodeData"],
                &["shards", "sh", "shards.total", "shardsTotal"],
                &["pri", "p", "shards.primary", "shardsPrimary"],
                &["relo", "r", "shards.relocating", "shardsRelocating"],
                &["init", "i", "shards.initializing", "shardsInitializing"],
                &["unassign", "u", "shards.unassigned", "shardsUnassigned"],
                &["active_shards_percent", "asp", "activeShardsPercent"],
            ],
            Self::Templates => &[
                &["name", "n"],
                &["index_patterns", "t"],
                &["order", "o", "p"],
                &["version", "v"],
                &["composed_of", "c"],
            ],
            Self::Nodes => &[
                &["node.role", "r", "role", "nodeRole"],
                &["node.roles", "rs", "all.roles", "nodeRoles"],
                &["cluster_manager", "cm", "m"],
                &["name", "n"],
                &["version", "v"],
            ],
            Self::Manager => &[&["id"], &["node", "n"]],
            Self::Plugins => &[
                &["name", "n"],
                &["component", "c"],
                &["version", "v"],
                &["description", "d"],
            ],
            Self::Tasks => &[
                &["action", "ac"],
                &["task_id", "ti"],
                &["parent_task_id", "pti"],
                &["type", "ty"],
                &["start_time", "start"],
                &["timestamp", "ts", "hms", "hhmmss"],
                &["running_time", "time"],
                &["node", "n"],
            ],
            Self::Repositories => &[&["id", "repoId"], &["type", "t"]],
            Self::Snapshots => &[
                &["id", "snapshot"],
                &["status", "s"],
                &["start_epoch", "ste", "startEpoch"],
                &["start_time", "sti", "startTime"],
                &["end_epoch", "ete", "endEpoch"],
                &["end_time", "eti", "endTime"],
                &["duration", "dur"],
                &["indices", "i"],
                &["successful_shards", "ss"],
                &["failed_shards", "fs"],
                &["total_shards", "ts"],
            ],
            Self::Recovery => &[
                &["index", "i", "idx"],
                &["shard", "s", "sh"],
                &["stage", "st"],
                &["target_node", "tnode"],
            ],
            Self::Allocation => &[&["shards", "s"], &["node", "n"]],
            Self::Replication => &[
                &["shardId", "s"],
                &["target_node", "tnode"],
                &["target_host", "thost"],
                &["checkpoints_behind", "cpb"],
                &["bytes_behind", "bb"],
                &["current_lag", "clag"],
                &["last_completed_lag", "lcl"],
                &["rejected_requests", "rr"],
            ],
            Self::Attributes => &[
                &["node", "name"],
                &["attr", "attr.name"],
                &["value", "attr.value"],
            ],
            Self::Fielddata => &[
                &["id"],
                &["host", "h"],
                &["ip"],
                &["node", "n"],
                &["field", "f"],
                &["size", "s"],
            ],
            Self::Pending => &[
                &["insertOrder", "o"],
                &["timeInQueue", "t"],
                &["priority", "p"],
                &["source", "s"],
            ],
            Self::Shards => &[
                &["index", "i", "idx"],
                &["shard", "s", "sh"],
                &["prirep", "p", "pr", "primaryOrReplica"],
                &["state", "st"],
                &["docs", "d", "dc"],
                &["node", "n"],
            ],
            Self::Segments => &[
                &["index", "i", "idx"],
                &["shard", "s", "sh"],
                &["prirep", "p", "pr", "primaryOrReplica"],
                &["segment", "seg"],
                &["docs.count", "dc", "docsCount"],
                &["docs.deleted", "dd", "docsDeleted"],
                &["size", "si"],
                &["searchable", "is", "isSearchable"],
            ],
            Self::Aliases => &[
                &["alias", "a"],
                &["index", "i", "idx"],
                &["filter", "f", "fi"],
                &["routing.index", "ri", "routingIndex"],
                &["routing.search", "rs", "routingSearch"],
                &["is_write_index", "w", "isWriteIndex"],
            ],
        }
    }

    pub(super) fn columns(
        &self,
        options: &[(String, String)],
    ) -> Result<Vec<(&'static str, &'static str)>> {
        let mut format = false;
        let mut columns = None;
        let mut timestamps = None;
        for (key, value) in options {
            match key.as_str() {
                "format" if !format && value == "json" => format = true,
                "h" if columns.is_none() => columns = Some(value.as_str()),
                "ts" if matches!(self, Self::Count | Self::Health) && timestamps.is_none() => {
                    timestamps = Some(
                        value
                            .parse::<bool>()
                            .map_err(|_| invalid("expected boolean ts"))?,
                    );
                }
                _ => return Err(invalid("unsupported or repeated CAT parameter")),
            }
        }
        // The dashboard has always allowed /_cat/indices without options.
        if !(format || matches!(self, Self::Indices) && options.is_empty()) {
            return Err(invalid("CAT requires format=json"));
        }
        let mut selected = Vec::new();
        if let Some(list) = columns {
            for column in list.split(',') {
                if selected.iter().any(|(key, _)| *key == column) {
                    return Err(invalid("duplicate CAT column"));
                }
                let pair = self
                    .schema()
                    .iter()
                    .find_map(|names| {
                        names
                            .iter()
                            .find(|&&name| name == column)
                            .map(|&name| (name, names[0]))
                    })
                    .ok_or_else(|| invalid("unsupported CAT column"))?;
                selected.push(pair);
            }
        } else {
            selected.extend(self.schema().iter().map(|names| (names[0], names[0])));
        }
        if timestamps == Some(false) {
            selected.retain(|&(_, kind)| !matches!(kind, "epoch" | "timestamp"));
        }
        if selected.is_empty() {
            return Err(invalid("no visible CAT columns"));
        }
        Ok(selected)
    }
}
