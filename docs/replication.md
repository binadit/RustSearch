# Local replication and snapshot recovery

RustSearch is designed as an alternative to OpenSearch for local full-text search.

This preview supports one publishing process and read-only followers on a trusted local filesystem. Each process runs its own search index. This is asynchronous snapshot replication. It does not elect a leader, distribute shards, transfer data over HTTP or provide quorum durability.

## Run two nodes

In a fresh private directory, start the publisher. Use different paths for the data, the shared feed and each follower. Restrict access to all these directories. The snapshot contains every original document in clear text, including data inaccessible to individual API tokens.

```sh
umask 077
mkdir -p "$HOME/.local/share/rustsearch/cluster"
cd "$HOME/.local/share/rustsearch/cluster"
rustsearch --data primary --publish feed --bind 127.0.0.1:19264
```

In a second terminal, start a follower once the first snapshot exists.

```sh
cd "$HOME/.local/share/rustsearch/cluster"
rustsearch --data reader --follow feed --bind 127.0.0.1:19265
```

Use a dedicated empty reader directory. Configure `--auth-file` separately on each process if required. The follower rejects writes even from an admin. For each node query `GET /_rustsearch/replication`. The roles are primary, replica or standalone. For a publishing pair compare the generation IDs and check both error flags.

```sh
curl -fsS -X PUT -H 'Content-Type: application/json' http://127.0.0.1:19264/books/_doc/1 -d '{"title":"An atlas"}'
curl -fsS http://127.0.0.1:19264/_rustsearch/replication
curl -fsS http://127.0.0.1:19265/_rustsearch/replication
curl -fsS http://127.0.0.1:19265/books/_source/1
```

A write can succeed before it reaches the feed. Poll for the document you wrote before relying on a follower. Equal generation IDs alone do not prove that the primary is alive or that recent changes were exported.

## Bind a new feed to one publisher on main

For a fresh, empty feed use this command instead of the first command
above. Keep the writer's existing data directory when restarting.

```sh
rustsearch --data primary --publish-bound dedicated-feed --bind 127.0.0.1:19264
```

Use `--follow dedicated-feed` on readers. The snapshot format is unchanged.
The embedded entry point is `rustsearch_server::bound_publisher_app`.
No HTTP configuration is needed.

Under the catalog and feed locks, the publisher creates or reuses a
random 128-bit ID in the catalog's `.publisher-id` file. A new feed
must be empty apart from an empty publisher lock. The server persists
the same ID in the feed's `.publisher-id` and `.publisher.lock` before
the first snapshot. A restart checks the IDs and confirms the feed
directory sync before publication. A different catalog, an inconsistent
binding, or plain `--publish` against a bound feed fails before publishing.
The copy in the lock prevents a missing feed marker alone from silently
enabling legacy writes. Keep all three files intact.

To switch from an unbound feed, stop the publisher, retain the original
feed, and start the same catalog with `--publish-bound` at a new path.
Point readers at the new feed and verify the generation and recent
documents. To roll back, stop the new writer and use a separate legacy
feed. Older executables ignore the binding. Do not mix publisher versions
on a bound feed. If the binding cannot be confirmed after an interruption,
preserve the directory for inspection and recover from verified data
using a fresh feed.

The ID detects accidental writer changes between restarts on a trusted
local filesystem. A copied catalog can have the same ID. The binding
does not authenticate writers or snapshots, prevent filesystem changes,
pin readers to a feed, elect a leader or coordinate hosts. Keep exclusive
operator control of catalog and feed paths.

## Restart a follower on main

Always restart a reader with `--follow` and the intended feed. After the first successful snapshot load, the server records the role in `.follower.json` before listening. Reusing that directory for standalone writes, `--publish` or `--failover` now fails before opening a feed. An invalid marker also blocks startup. If the first snapshot cannot load, the server leaves a new directory unmarked.

Older readers left no role marker. Upgrade and start each one with `--follow` first. Keep the marker intact and never downgrade a reader in place. It protects the local reader directory only. Plain `--publish` leaves an unbound feed available to another writer after shutdown. Restrict feed write access to the intended publisher. To recover a writer, restore a verified snapshot into a new directory and reconcile later writes.

## Snapshot compatibility on main

Upgrade followers before the publisher. New readers accept legacy `rs1-` and current `rs2-` generations. Older readers cannot read rs2. An older running follower can keep serving stale data when the writer changes format. Verify `error: false`, check the new generation prefix and read back a recent document and its version.

Each rs2 index includes live source versions and a required deletion history from the same committed reader state. The original expiry times are absolute. Keep system clocks aligned. An expired deletion no longer blocks stale writes. Older snapshots contain no history and restored documents start at version 1. In both formats the restored index issues new local revision tokens. Read fresh tokens from the new writer before attempting conditional updates.

Back up the last trusted rs1 file before switching publishers if you need to roll back to an older binary. Use an isolated feed and a fresh destination for recovery. Reconcile subsequent changes from your authoritative source before resuming writes. A snapshot excludes local aliases, import ownership markers and authentication configuration. Never resume an import on a restored copy.

## Behavior during failure

- The publisher takes an exclusive writer lock on the feed. Use a new dedicated feed for each dataset. Never reuse an existing feed with a different primary. A publisher replaces the feed snapshot on startup.
- A background thread polls for changes at one-second intervals. Each changed generation requires a full export and reader rebuild. Budget disk space for both generations plus the feed. A snapshot is consistent per index. Separate indexes can reflect different instants.
- The follower verifies record structure and CRC32 before switching its local indexes together. CRC32 detects accidental damage. Only read trusted files. A corrupt new snapshot leaves the running follower on its last good generation and triggers retries.
- If the publisher stops, a running follower may keep returning stale data. A follower restarting from scratch needs a valid snapshot. Followers never promote automatically. Never start multiple writers against the same dataset.

## Restore to a new primary

Quiesce writes and verify final records have reached the follower. Keep an independent copy of the authoritative input and any subsequent operations. From the cluster directory copy the complete snapshot to a new location while the feed is intact.

```sh
mkdir -m 700 backup-01
cp feed/current.rsnap backup-01/books.rsnap
rustsearch --data recovered-01 --restore backup-01/books.rsnap
rustsearch --data recovered-01 --bind 127.0.0.1:19266
```

The destination must not exist. Recovery validates the snapshot, rebuilds indexes in a temporary directory, checks that they reopen and then moves them into place. It preserves dynamic and explicit mapping modes. Verify counts, document IDs, field types and searches. Replay any missing writes before switching traffic. Keep the old data and server binary for rollback. To resume replication, stop the old publisher and use a new feed directory for the recovered instance.

Run `bash benchmarks/replication.sh /path/to/rustsearch` for the local failure and restore test.

## Local process failover (main only)

Use a dedicated local directory, a fixed loopback port and an [auth file](installation.md). Run this command in two terminals as the same user, starting the second after the first reports readiness.

```sh
rustsearch --failover --data "$HOME/.local/share/rustsearch/ha" \
  --bind 127.0.0.1:19264 --auth-file "$HOME/.config/rustsearch/keys"
```

The first process serves requests. The second prints a waiting message and blocks on the same exclusive filesystem lock as the writer. On exit or crash of the writer, the kernel releases the lock. The standby reopens the indexes, reloads the auth file and binds the port. It reports standalone mode. Check authenticated health and a known document, then start a replacement standby. Allow for a connection gap and verify uncertain writes by ID before retrying.

The first run pins the address and canonical credential file path in `.failover.json` without storing credentials there. Keep that path stable. Stop both processes before changing configuration. To leave this mode, stop the standby first, stop the writer, back up the directory and move the marker outside the directory before restarting with explicit authentication. Older binaries ignore this marker. Never edit or remove lock files.

A hung process can retain the lock. There is no host, disk or network failover, quorum or live copying in this mode. Use only a trusted local filesystem. Do not combine with publishing, following or restoring. Run `bash benchmarks/failover.sh target/debug/rustsearch` for the disposable crash and credential reload test.

## Rehearse a reader-first upgrade

Run `bash benchmarks/snapshot-upgrade.sh target/debug/rustsearch /path/to/rs1-cli` with trusted binaries. The comparison used an rs1 executable built from 5c98549. It starts with a new follower reading a legacy feed. Version 88 initially appears as 1 because the old feed omits versions. After upgrading the publisher against its original data directory, the same running follower must read version 88. The test also checks that the old executable refuses rs2 recovery and that the new one can still restore a saved rs1 file.

See the [local recovery drill](restore-drill.md) for a timed restore and reconciliation of later writes.

For local incremental storage of frozen rs2 files, see [chunked backups](backup-rs2.md). Keep the manifest digest separately.

See the [downgrade drill](downgrade.md) for replay into a separate legacy installation from a frozen rs1 snapshot.

Use the [local generation monitor](replication-monitor.md) to compare an authenticated publisher with a replica before investigating delayed delivery.

## Rehearse delayed delivery on main

Run `bash benchmarks/feed-interruption.sh target/debug/rustsearch` on a development machine with Bash, curl and jq. The probe uses disposable loopback processes with separate outbound and inbound directories. It stops copying snapshots while the publisher updates one record and deletes another. A frozen but valid inbox reports `error: false` despite serving stale data. Removing the inbound snapshot sets the error flag while the last good view remains readable.

The test checks that a second publisher cannot take over a live feed and that even an admin cannot write to the replica before, during or after the interruption. Delivering the newer snapshot atomically must clear the error, expose version 17 and remove the deleted record. This models a local delivery interruption. It does not exercise a network partition, leader election or cross-host durability.

## Reconcile a killed publisher on main

Run `node benchmarks/publisher-loss.mjs target/debug/rustsearch` on a disposable Unix development host. The optional `RUSTSEARCH_TEST_COMMIT_CRASH=1 ./check.sh` run also includes this test. It starts three local processes. One reader follows the publishing directory directly. The second keeps its initial snapshot while the writer acknowledges an update and a deletion. It kills the writer during a subsequent 128-document bulk create, after a new term dictionary appears. The test requires the pre-commit revision to remain unchanged. Missing that timing window fails the test.

The delayed reader must retain its old view and refuse writes. The connected reader must see both changes before and after the writer exits and still reject writes. The probe then kills this reader. The restarted writer must preserve the acknowledged versions and reject stale retries. The probe checks every interrupted ID before replaying the absent batch, then replays with one reader offline and the other stale. After reader restart and delivery it compares sources and versions across all three processes and checks that both readers report the delivered generation. In a real outage, a lost response leaves the commit outcome unknown. Reconcile IDs and versions against the authoritative source before any retry. This test covers two local process crashes with storage intact. A successful write while neither reader is current demonstrates the absence of a synchronous majority requirement. It does not demonstrate power loss, automatic promotion or a distributed quorum.

## Pin the publisher when following transferred snapshots

This optional mode on main guards against accidental delivery from a
different trusted catalog. Use a fresh feed and fresh reader directory.
The publisher can reuse its own data directory. Start it with the following
command, then use a second terminal for the reader after publication.

```sh
umask 077
rustsearch --data primary --publish-identified dedicated-rs3 --bind 127.0.0.1:19264
```

Obtain the 32 lowercase hex characters from the **trusted primary data
directory** via an independent channel. Record that value once. Never
derive the expected value from the delivered snapshot or its inbox.

```sh
expected=$(cat primary/.publisher-id)
rustsearch --data reader-rs3 --follow dedicated-rs3 --expect-publisher "$expected" --bind 127.0.0.1:19265
```

A separate private inbox may receive the complete `current.rsnap` via
atomic replacement. The `rs3-` header includes the generation and publisher
ID under the snapshot CRC. Each poll checks the publisher in the opened
file before taking the unchanged-generation shortcut. New generations
require a valid checksum before installation. If delivery fails, the
reader keeps its last installed state, reports a replication error and
retries. An unchanged generation does not revalidate the payload.

The publisher lock records the format. A populated bound feed cannot
switch formats in place. After successful first synchronization, the
reader persists a version 2 role marker containing the expected publisher.
Restarts require the same ID and a matching snapshot before readiness.
The embedded functions are `identified_publisher_app` and
`identified_follower_app`. The generation monitor understands rs3.

Ordinary publication and `--publish-bound` still produce rs2. Plain
`--follow`, unpinned `--restore` and the rs2 incremental backup tool do not accept
rs3. Keep the existing backup workflow separate. To roll back, stop
the new processes, use a separate rs2 feed and reader directory, and
verify the data before redirecting reads. Never strip role markers.

Cloned catalogs can share an ID. The CRC and public identifier provide
no cryptographic authentication, replay prevention, distributed lease
or quorum. Keep directories private and transport trusted. Run
`node benchmarks/identified-feed.mjs target/debug/rustsearch` for the
two-publisher interruption, wrong delivery, restart and catch-up test.

### Recover an identified snapshot

Use a complete, verified rs3 file from a trusted source, an independently
recorded publisher ID and a new destination in a private directory.
Quiesce other activity in that directory during restore.

```sh
rustsearch --data recovered-rs3 --restore backup-01/books.rsnap --expect-publisher "$expected"
```

The embedded entry point is `restore_identified_snapshot`. Both require
the expected ID and check the checksum before publication. A missing
or different ID, a legacy snapshot with this option, or an existing
destination fails. Plain `--restore` still accepts only rs1 and rs2.
Restore identifies the input only. The new catalog does not inherit
publisher identity or credentials. Configure access again and reconcile
writes newer than the backup. Stop or isolate the former writer before
cutover. Check version expiry and read back fresh revision tokens.

Run `node benchmarks/identified-restore.mjs target/debug/rustsearch`
to verify that the rs2 backup tool accepts rs2 and rejects rs3 without publishing chunks. It also checks five restore refusals, preserved live and deletion versions, stale
writes and a subsequent recreation in a disposable local process.

## Plan shard placement for a frozen dataset

On main, use the local Node helper to plan a fixed set of virtual shards.
Node names identify destinations in your own configuration. They are never
interpreted as URLs or credentials.

```js
import {shardPlan} from './tools/shard-plan.mjs';
const a = shardPlan(['east', 'north', 'south'], 64, 2);
const b = shardPlan(['east', 'north', 'south', 'west'], 64, 2);
console.log(a.route('item-0')); // shard 10, nodes north and south
console.log(a.changes(b)); // ordered before and after placements
```

Use 1 to 32 unique lowercase ASCII node labels, starting with a letter
and followed by up to 31 letters, digits or hyphens. Choose a power of
two from 1 to 4096 for the shard count. Copies include the preferred
destination and must fit on distinct nodes. Keep shard count and ID
encoding fixed. The planner refuses comparisons across shard counts.

For a nonempty Unicode ID of up to 512 UTF-8 bytes, take the low bits
of the first big-endian 32-bit word of SHA-256 over `route-v1:` followed
by the exact UTF-8 ID. For each shard, sort nodes by descending SHA-256
of `place-v1:<decimal shard>:<label>` with ascending ASCII label as
tie-breaker. This unweighted rendezvous scheme minimizes membership
churn. It cannot balance hot keys or account for capacity or fault zones.
The first node is a preference, never a lease or an elected leader.

Run `node benchmarks/shard-plan.mjs target/debug/rustsearch` to rehearse
with four disposable loopback servers. The test freezes 256 synthetic rows,
creates two copies on three servers and checks every assigned ID and source.
It stages 124 additional copies on the fourth server, then validates the
expanded placement and the original placement again. Old copies remain.
Only query assigned copies. Summing all physical counts would double count
replicas and include retired placements. The helper does no network I/O,
membership discovery, routing of live writes, quorum or automatic failover.
A change plan assumes an authoritative frozen input and independent
verification before switching clients. It is not OpenSearch shard routing.

### Read a frozen batch from all assigned copies

`await readCopies(plan, 'items', ids, read)` from the same module takes 1 to
256 distinct IDs. Supply a trusted `read(node, index, body)` callback that
sends the generated body to the authorized node's `POST /items/_mget`
and returns `{status, body}` with the raw UTF-8 response as a Uint8Array.
Map each label to a distinct, preconfigured destination. Apply the same
reader rights, verify transport, refuse redirects, set deadlines and
limit bytes while receiving. The helper checks sizes after receipt
(4 MiB per node, 16 MiB total). It sends one batch per participating
node sequentially. Use Node 24+.

The result contains sources in input order only when every requested
copy is found with the expected index, position, ID and matching JSON
source. Object key order can differ. This subset accepts canonical safe
integers only, including metadata numbers. Decimal and exponent tokens
are refused to avoid silent rounding. Local revision numbers need not
agree. A denial, missing copy, divergent source or incomplete batch
rejects with `Shard read incomplete` and no partial result.

The four-process probe also checks an unstaged fourth node, a denied
index and a divergent fourth copy. The old layout remains readable.
Equal copies can all be stale. This compares a frozen selection only.
It provides no shared snapshot, latest-write guarantee or automatic repair.

### Reconcile counts across assigned copies

Use `await countCopies(plan, 'items', count)` from the shard planner
with a trusted `count(node, index, body)` callback returning parsed
`{status, body}` from a scoped `POST /items/_count`. Enforce transport
limits and deadlines in the callback. Keep the dataset frozen. Every
document must have exactly one numeric `shard` field set from its ID
by the same routing plan. Use a long mapping. Check the source IDs and
assignments independently before using this result.

The helper makes a separate exact range query per assigned copy, up to
256 requests in sequence. It adds each shard's count once after agreement.
It rejects incomplete single-shard responses, disagreement, unsafe integer
totals and oversized plans with `Shard count incomplete`. The rehearsal
expects 256 logical records regardless of the retained physical copies
before and after expansion. A missing fourth dataset or a divergent shard
assignment fails the check. Rows outside the assigned ranges are invisible,
and equal counts alone cannot prove identical IDs or freshness.

### Merge a sorted page across frozen shards

`await searchCopies(plan, 'items', {kind:'active',size:10}, search)`
uses the same callback and raw byte limits as `readCopies`, with scoped
`POST /items/_search` on each assigned copy. Keep the same frozen single
numeric shard field. Also supply a single keyword `kind` and a single
safe integer long `rank` on every document. The kind filter starts with
a lowercase ASCII letter followed by up to 63 lowercase ASCII letters,
digits, underscores or hyphens. Size is 1 to 100. At most 256 requests
run sequentially.

Every assigned copy must return an exact total and the same ordered
page of IDs and sources for its shard. The helper adds totals once per
shard and merges the first page by ascending rank and then UTF-8 ID
bytes. It returns `{total,hits:[{id,source}]}`. No scores are compared.
An incomplete, timed out, denied, misordered or divergent page rejects
with `Shard search incomplete`. Differences beyond a shard's requested
page with unchanged totals can go undetected. The four-process test
checks 170 matching records against a local sorted oracle, including
ties, retained old copies, an altered rank and rollback. This is a
client-side first-page comparison without a distributed read snapshot.

## Exercise durable local votes in Rust

The Unix-only `rustsearch_server::ballot` module is an experimental
three-voter model. No server role, HTTP request, snapshot or CLI command
uses it. Run the synthetic tests from the workspace root.

```sh
cargo test --locked -p rustsearch-server --lib ballot
```

Use a dedicated empty local directory per voter with a stable path and
an already durable parent entry. Fix the nonzero 16-byte group ID and
assign member IDs 1, 2 and 3 exactly once. Bootstrap each directory once
with `Voter::initialize`. On restart use only `Voter::open` with the
original identity. Stop on lost state. Never initialize a replacement
for a lost vote, restore a stale copy or clone a member directory.
The caller must enforce this identity assignment. The module locks
each directory locally and assumes trusted, exclusive storage with
working file locks, rename and directory synchronization.

- `observe(term)` persists a higher term with no vote. Observing an
  equal or older term preserves the current choice.
- `vote(term, candidate)` grants one candidate per positive term.
  Repeating that choice succeeds. Stale or conflicting requests return
  false. Invalid members and storage errors return errors.
- Each change writes a checksummed 34-byte record, syncs its file,
  publishes it and syncs the directory before confirmation. A storage
  failure blocks further use of that handle. Reopen to check the visible
  state and retry directory sync. CRC32 only detects accidental changes.
- `majority` requires two distinct matching voters in the supplied set
  and refuses a conclusion on duplicate, foreign or unconfirmed voters.
  A visible newer term prevents an older majority result. Reachability
  is supplied by the test. A hidden higher term cannot be inferred.

Tests include abrupt child process termination after confirmation,
reopening without a vote in a new term, interrupted directory sync,
corruption, minority isolation and a change of candidate. These tests
exercise local files with the OS still running. A majority here is a
point-in-time observation with no authority to write. Network transport,
authenticated membership, replicated log freshness, leader fencing,
committed writes across partitions and power loss remain untested.

### Compare synthetic log positions before voting

Use `request_vote(term, candidate, local, proposed)` in the model when
the caller can supply trustworthy last-entry positions. Both are built
with `LogPosition::new(last_term, last_index)`. The empty log is (0, 0).
Otherwise both numbers are positive. Pin the local log while evaluating
the request. Its last term cannot exceed the voter's current term. This
model expects a candidate to start a new election before appending
entries for that term, so its last entry must precede the election term.

The last entry term is compared first. A longer log ending in an older
term loses. Within one last-entry term, an equal or greater index is
required. A valid newer election term is persisted even on rejection
for lag. A later eligible candidate can receive the still-unused vote.
Invalid positions are rejected before changing state. An existing vote
for a different candidate still blocks a second vote in the same term.

The lower-level `vote` primitive skips the position check. Only the
election term and vote survive reopening. The caller must reload the
actual log separately. The tests supply positions directly and exercise
a restart after rejection. They do not authenticate a position, replicate
entries, prove log consistency or authorize a write.

### Compare durable local histories after voting

The Unix library helper `ballot::matching_majority(group, term, candidate, pairs)`
takes a slice of borrowed voter and [journal](commit-durability.md#standalone-journal)
pairs. Supply a trusted, fixed assignment of each voter to its own directory
and journal. The helper cannot authenticate that assignment. Hold all handles
throughout the check. Wait for successful local publication or reconcile
uncertain entries before comparing.

At least two of the three distinct voters must be present, including the
candidate. All supplied voters must have voted for it in this term. Every
supplied journal must end in that term and agree on the entire checkpoint
chain and payload bytes. An extra divergent member therefore prevents a
positive observation even if two others agree. Repeated handles, duplicate
voter IDs, foreign groups and uncertain storage are errors.

Run `cargo test --locked -p rustsearch-server --lib matching_logs` to check
restart, loss of a member, newer votes, stale histories and mismatching
earlier records. This local observation expires immediately. It cannot
establish commitment, authorize writes, fence remote leaders, or repair logs.

Run the opt-in three-process rehearsal with
`cargo test --locked -p rustsearch-server --test local_partition -- --ignored --exact lose_one_writer`.
The parent sends identical synthetic batches to local workers. After all
three acknowledge the first batch, one acknowledges the second. The parent
kills the lagging worker before delivering that batch to the remaining
worker. It then reopens each private voter and journal, checks the two
matching copies, rejects a vote for the stale third member and explicitly
replays the missing record. Catch-up cannot restore the old term's majority.
The parent controls delivery and replay. No network partition, disk loss
or live replication protocol is simulated by the workers.

## Simulate a replicated log in Rust

The library module `rustsearch_server::consensus` holds a deterministic
state machine in the style of Raft for a fixed group of 1, 3, 5 or 7
members. It elects one leader per term, replicates opaque entries and
reports an entry as committed once a majority holds it beneath an entry
of the leader's own term. No CLI option, HTTP route, catalog, index
write or transaction log uses it. It opens no socket or file and reads
no clock. The experimental [local write group](cluster.md) drives it
between processes.

The caller owns everything outside the rules.

1. Create each member with `Node::restore` from its durable term, vote,
   base and log, the last index its state machine applied and a seed
   that differs between members. Inconsistent state is refused.
2. Call `tick` at a steady rate. A member that hears no leader for 10
   to 19 ticks starts an election. A leader sends every 2 ticks.
3. Pass each received message to `step` with its sender. Call `propose`
   on the leader with a non-empty payload. Other members refuse and
   name the leader they last accepted.
4. Each call returns a `Ready`. Persist the term and vote when
   `hard_changed` is set. Replace durable entries from `log_from` on.
   Only then send `messages`. Apply `committed` in order, exactly once.
5. A proposal succeeded only when its index is later committed with
   the term it was given. Another term at that index means it was lost.
   Until then the outcome is unknown.
6. To shorten the log, make the state machine durable through an
   applied index, then call `compact` with it. The position of the last
   dropped entry becomes the base.
7. A leader that no longer holds what a member needs sends `Install`
   with a committed position it has applied. Deliver that message only
   together with the leader's state through exactly that position. If
   the returned `Ready` has `reset`, replace the state machine by the
   delivered state and the durable log by that base before sending.

Run `cargo test --locked -p rustsearch-server --lib consensus`. The
randomized test runs 300 seeded schedules each for three and five
members. A schedule mixes delivery, loss, duplication and reordering of
messages, ticks, proposals, restarts from persisted state and arbitrary
partitions. Every step checks that a term has one leader, that no
member hides a state change, that applied entries are never rewritten
and that all members apply the same entry at each index. Members also
drop random applied prefixes. A member may adopt only a committed
position beyond what it applied, and a leader may offer only what it
applied itself. After the links are restored every member must hold the
same entries after its base, with each acknowledged payload exactly
once.

Directed tests cover a leader cut off with a minority, whose three
unacknowledged entries are discarded after it rejoins, and the schedule
in figure 8 of the Raft paper, where entries of an earlier term reach a
majority and are still replaced. Five deliberate rule changes were
checked while writing the tests and each one fails them: counting an
earlier term toward commitment, voting without comparing logs, voting
twice in a term, committing beyond the confirmed prefix and keeping a
conflicting entry. A further directed test cuts off a member until the
others dropped what it lacks. Five more rule changes each fail the
tests: adopting a position below the commit index, offering the
unapplied tail, keeping old entries after adopting, accepting a
position from a later term than the sender's, and refusing entries that
start below the base. The last one stops convergence instead of
failing an assertion, so its test is bounded.

This is a model, not a cluster. The simulation is single-threaded and
persists synchronously. It does not test a network, clocks, concurrent
application to an index or process loss. Membership cannot change.
The model drops and adopts positions only. Building, moving and
installing the state behind a position is the caller's work. The
[write group](cluster.md#log-length-and-members-that-fall-far-behind)
does that for its indexes.
There is no pre-vote, leader lease, read barrier or
check that a leader still reaches a majority. A leader cut off from the
others keeps its role and accepts proposals that never commit.

### Keep a member's term, vote and log on disk

On Unix, `consensus::store::Store` keeps one member's state in a
private directory that already exists. Use a trusted local filesystem
with working locks and sync, and keep the path stable.

1. Call `Store::initialize` once per member with the group's nonzero
   16-byte ID and the member ID. The directory must be empty. Never
   initialize a replacement for a lost member. It would vote again in
   terms where the lost member already voted.
2. After every `Ready`, call `persist` before sending its messages. A
   changed term or vote replaces the 34-byte `state` file through a
   synchronized rename. Changed entries are written to `log` and
   synchronized. A checksummed record of the new end follows in its own
   sync. The term goes first because an entry can carry it.
3. After any error drop the node and the store. `Store::open` returns
   the term, vote and entries for `Node::restore`. Supply the last
   applied index from the state machine's own durable record.

Each entry is one frame with its index, term, the CRC of the previous
frame and a CRC32 over the whole frame. Two alternating records hold
the confirmed end, the entry count and the last CRC. Reopening treats
the two parts of the file differently.

| Found | Result |
| --- | --- |
| A damaged, missing or reordered frame inside the recorded extent | Refuse to open |
| Complete frames that continue the chain past the recorded end | Keep them and record the new end |
| Any other bytes past the last such frame | Remove them |
| One unreadable record of the end | Use the other, then apply the rules above |
| Both records unreadable, a damaged state file, another group or member | Refuse to open |

An interrupted append therefore never looks like damage, and a single
flipped bit in an acknowledged entry never looks like an interrupted
append. Replacing a conflicting suffix first records the shorter end,
then writes, then records the new end.

`Store::compact` stores what `Node::compact` dropped, and `persist`
stores an adopted base. Both write a complete new log file, synchronize
it and rename it over the old one. Its header carries the base index
and term, the checksum the first retained frame chains from and its own
checksum. A log that never dropped anything keeps the short header.

`cargo test --locked -p rustsearch-server --lib consensus::store`
changes one bit in every byte of both files, with and without a base,
cuts an append at every length and tears a record of the end at every
length. The randomized
simulation also runs four schedules against real directories and
compares the reopened state with its model at each restart.

The store detects accidental damage only. It cannot notice a file
replaced by an older valid copy or a removed final frame together with
its record. Entries are limited to 64 MiB and are all held in memory.
An ordinary append costs two file syncs. These tests interrupt nothing
at the device level, so power loss remains untested here too.
