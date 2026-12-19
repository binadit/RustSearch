# Replicate writes across a local group (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`--cluster FILE` starts one member of a fixed group of RustSearch processes on Unix. Every member keeps a full copy of every index. One member leads. It applies a write only after a majority of members stored it in their [consensus log](replication.md#keep-a-members-term-vote-and-log-on-disk), and every member applies the same writes in the same order.

This is an experimental building block for loopback tests. It has no shards, no membership changes and no TLS. Do not use it for data you cannot rebuild.

## Start three members

Create one private file per member. Only `id` differs.

```json
{
  "group": "5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e",
  "id": 1,
  "secret": "replace with at least 32 random characters",
  "members": [
    {"id": 1, "peer": "127.0.0.1:19301", "http": "127.0.0.1:19201"},
    {"id": 2, "peer": "127.0.0.1:19302", "http": "127.0.0.1:19202"},
    {"id": 3, "peer": "127.0.0.1:19303", "http": "127.0.0.1:19203"}
  ]
}
```

```sh
chmod 600 member-1.json
rustsearch --data data-1 --bind 127.0.0.1:19201 --cluster member-1.json
```

- The file must be a regular file with mode 0600 of at most 64 KiB.
- `group` is 32 hexadecimal digits and not all zero. Generate a new value per group.
- `secret` has 32 to 1024 bytes. Peers send it in clear text over loopback and compare it in constant time.
- A group has 1, 3, 5 or 7 members. Every `peer` and `http` address is a distinct loopback address with a fixed port.
- `--bind` must equal the member's own `http` address.
- Optional `retain` sets how many applied log entries a member keeps for peers that fall behind. The default is 4096. Allowed values are 1 to 1000000.
- `--cluster` excludes `--translog`, `--failover`, `--publish`, `--follow` and `--restore`. `--auth-file` works as on a standalone server. Give every member the same file.

A new member needs a data directory without indexes. It creates `.consensus` for its term, vote and log and `.cluster-applied` for its position. Afterwards the directory opens only with `--cluster`, the same group and the same member ID.

Never start a member on an empty directory to replace one that lost its disk. That member forgot its vote and its log, so the group can elect a leader that lacks acknowledged writes. There is no supported way to replace a member yet.

## What a group accepts

Send writes to the leader. `GET /_rustsearch/replication` on any member reports it.

```json
{"role":"member","member":2,"term":4,"leader":"http://127.0.0.1:19201","commit":18,"applied":18,"last":18,"base":0,"adopted":0,"error":false}
```

| Field | Meaning |
| --- | --- |
| role | `leader` or `member`. An isolated leader can report `leader` until it hears a newer term. |
| leader | HTTP address from the cluster file, or null while unknown. |
| commit, applied, last | Log positions: confirmed by a majority, applied to the local indexes and stored locally. |
| base | Position of the last log entry this member dropped. |
| adopted | How often this process replaced its indexes by a peer's state. |
| error | True after the member stopped applying its log. Restart it. |

The leader accepts:

- `PUT /{index}` with explicit mappings and `DELETE /{index}`
- index-scoped `_doc`, `_create`, `_update` and `_bulk` writes, including `if_seq_no` and `if_primary_term`

Each request becomes one log entry of at most 32 MiB. `_version`, `_seq_no` and `_primary_term` are equal on all members, so a revision read from one leader guards a write on the next.

Every other change returns HTTP 400: automatic index creation, templates, aliases, rollover, reindex, pipelines, data streams, global bulk, refresh, flush and resumable imports. Searches and reads work on every member. A member can be behind, and an isolated former leader serves its last applied state. For read-after-write use the current leader and compare `applied` with `last`.

## Failures

| Response | Outcome | Action |
| --- | --- | --- |
| 503 `cluster_not_leader` | Not applied. | Use the leader named in the reason. There is no redirect. |
| 503 `cluster_write_pending` | Not applied. An earlier entry for this index is unresolved. | Wait for a majority, then retry. |
| 503 `cluster_member_failed` | Not applied here. | Restart the member and inspect its storage. |
| 500 `publication_uncertain` | Unknown. The entry is logged but no majority confirmed it within 10 seconds. | Once a leader has a majority again, read the affected IDs and revisions from it before any retry. |
| 409 | Not applied. The revision or the index changed first. | Read again and reconcile. |

A leader without a majority never acknowledges a write. Its logged entry either commits after the majority returns or is replaced by the new leader's entries. Until then it blocks further writes to that index on that member.

A group of three keeps accepting writes with one member down or isolated. With two down, nothing is acknowledged until a majority is back. A returning member receives the missing entries and replays them in order, including index removal and re-creation.

## Log length and members that fall far behind

Once a member has applied twice `retain` entries beyond its base, it drops all but the last `retain` of them. Memory and the log file stay bounded by that window plus whatever is not applied yet.

A member that needs entries the leader dropped receives the leader's applied state instead:

1. The leader freezes a consistent view of every index between two applied entries and streams it over a separate peer connection, with one checksum over the whole stream.
2. The receiver stores the stream in its data directory, checks it and builds an exact copy of every index in a staging directory: documents, `_version`, `_seq_no`, `_primary_term`, deletion history and sequence counter.
3. Its member thread adopts the copy only if the position is beyond what it committed and its own log does not already hold it. It then records the decision, replaces its consensus log, replaces all index directories and records the position.
4. A restart at any point finishes the replacement or discards the staged copy. The member never serves a mix.

Adoption removes every local index, including ones the leader no longer has. Open point-in-time views end. A write that this member logged as a former leader and that falls at or below the adopted position reports `publication_uncertain`.

The transfer holds one stream of the complete catalog on the receiver's disk next to the staged copy and the current indexes. It is not incremental and not resumable. A leader sends to one peer at a time per member and retries after a second.

To fill an empty group from a snapshot, see the [group restore drill](restore-drill.md#restore-onto-an-empty-local-write-group-main-only).

## Limits

- Membership is fixed. Members cannot be added, removed or replaced. The consensus model underneath can change one voting member at a time, but the write group does not use that yet.
- A member still cannot be replaced. State transfer serves a member that kept its own vote and log.
- State transfer copies the whole catalog and needs free disk for it twice on the receiver.
- All addresses are loopback. Peer traffic is neither encrypted nor authenticated beyond the shared secret.
- No shards, rebalancing, rolling upgrade, snapshot transfer or cross-cluster search.
- A burst of more than 32,768 deletions inside the deletion history window delays every member until the history expires.
- One unresolved entry blocks writes per index, so throughput is one confirmed request at a time per index.

## Evidence

`server/tests/cluster.rs` runs three members in one process: refusal on a non-leader, equal documents and revision tokens on all members, loss and return of the leader, and refusal of unsafe files and foreign directories. With `retain` set to 4, a member that missed some 30 entries, an index removal and an index creation adopts the leader's state, later leads the group, honors a revision read before the transfer and continues the version of a deleted ID.

Unit tests send a real stream and then replay it with a changed byte at every seventh offset and cut at every eleventh. Each one is refused and leaves no file. They also interrupt the directory replacement after each step and require the same final state.

`node benchmarks/cluster-partition.mjs target/debug/rustsearch` starts three processes on fresh loopback data and reaches every peer through a local relay. Every member runs with the same `--auth-file`, and a missing token, a reader's write and a reader's status request are refused on each. With four concurrent writers it isolates a follower, isolates the leader, cuts links in one direction, kills the leader, kills two members and kills all three with SIGKILL. After each fault it requires that all members hold identical documents and revisions, that every acknowledged write is present, that no refused write was applied and that an uncertain write was applied on all members or on none. The probe sets `retain` to 6. One round keeps a member down for 20 acknowledged writes and requires that it adopts the leader's state. Another kills that member six times at random moments within 600 ms of its start, during transfer and replacement. Every member must keep a bounded log.

Deliberate defects in a scratch build made the probe fail: applying a replayed batch twice, reporting an unconfirmed write as refused and recording the position before applying. Four more made the transfer tests fail: keeping indexes the adopted state lacks, swapping version and sequence number, not recording the adopted position and accepting a damaged stream.

The consensus model also covers membership change, which the write group does not use yet. `cargo test --locked -p rustsearch-server --lib consensus::` runs 300 seeded schedules that add and remove voting members among message loss, duplication, partitions, restarts and dropped log prefixes. A new member starts with nothing and adopts a snapshot that names the voters. The schedules require one leader per term, one history, every acknowledged entry and convergence of the final voters. Removed members keep asking for votes and must not depose the leader. A directed test replaces a lost member by a new identity and then loses the old leader as well. Ten deliberate rule breaks each made a test fail. Allowing two uncommitted changes at once made members disagree on an entry.

Not tested: separate hosts, real networks, power loss, disk faults, a full disk during a transfer, clock steps, large catalogs, groups of five or seven processes and mixed versions.
