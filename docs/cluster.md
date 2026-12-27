# Replicate writes across a local group (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`--cluster FILE` starts one member of a group of RustSearch processes on Unix. Every member keeps a full copy of every index. One member leads. It applies a write only after a majority of members stored it in their [consensus log](replication.md#keep-a-members-term-vote-and-log-on-disk), and every member applies the same writes in the same order.

This is an experimental building block for loopback tests. Members can [encrypt what they send each other](#encrypt-traffic-between-members). Clients use HTTP or [HTTPS](tls.md#a-write-group-and-its-router). A [router](shards.md) can spread an index over several groups. Members change one at a time, through the leader. Do not use it for data you cannot rebuild.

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
- `secret` has 32 to 1024 bytes. Peers send it to each other and compare it in constant time. Without `tls` it travels in clear text over loopback.
- A new group has 1, 3, 5 or 7 members. Every `peer` and `http` address is a distinct loopback address with a fixed port.
- `--bind` must equal the member's own `http` address.
- Optional `retain` sets how many applied log entries a member keeps for peers that fall behind. The default is 4096. Allowed values are 1 to 1000000.
- Optional `witness` names a file outside the data directory that [recognizes an older copy](#recognize-an-older-copy) of that directory.
- `--cluster` excludes `--translog`, `--failover`, `--publish`, `--follow` and `--restore`. `--auth-file` works as on a standalone server. Give every member the same file.

A new member needs a data directory without indexes. It creates `.consensus` for its term, vote and log, `.cluster-applied` for its position and `.cluster-identity` with a random value. Afterwards the directory opens only with `--cluster`, the same group and the same member ID. Once members change, `.cluster-members` holds the current list.

The file names the founders. After a change the log decides who is a member. A member reaches every member that its own file lists at the address in that file, and any other member at the address given when it was added.

## Encrypt traffic between members

With `tls` in the cluster file every connection between members uses TLS 1.3 with certificates on both sides. This covers log entries, votes and the transfer of a group's state.

```json
"tls": {"cert": "member-1.crt", "key": "member-1.key", "ca": "group-ca.crt"}
```

Paths are relative to the cluster file. Create one authority for the group and one certificate per member. Its subject alternative name must be `member-ID.group-GROUP`, with the ID and the group from the cluster file:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 365 \
  -subj /CN=group -keyout group-ca.key -out group-ca.crt
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN=member-1 \
  -keyout member-1.key -out member-1.csr
echo 'subjectAltName=DNS:member-1.group-5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e' > member-1.ext
openssl x509 -req -in member-1.csr -CA group-ca.crt -CAkey group-ca.key -CAcreateserial \
  -days 365 -extfile member-1.ext -out member-1.crt
chmod 600 member-1.key
```

- A certificate speaks for one member of one group. A member that dials another checks that name, and a member that is dialed checks that the number in the greeting belongs to the certificate. The shared secret is checked as well.
- A member does not start with a certificate of another member, group or authority, with a key that does not fit or with a key file that is not mode 0600.
- Keep `group-ca.key` away from the members. Whoever holds it can create a member's certificate. Use an authority for this purpose only.
- All members use `tls` or none does. A plain member and one with TLS do not exchange anything, so changing this setting needs a stop of the whole group. A member without `tls` still sends the shared secret in clear text to every address in its file. Choose a new secret when you turn `tls` on.
- Files are read once at start. There is no revocation list. Replace certificates before they expire by restarting one member at a time. To change the authority, put the old and the new one together in the `ca` file first.
- Requests of clients and of a [router](shards.md) are not covered. Members can serve them over [HTTPS](tls.md#a-write-group-and-its-router).

## A member is its directory

The leader logs the identity of the first process it hears under each member ID. `GET /_rustsearch/replication` shows `"seated":true` for that member. From then on every member ignores a process that presents another identity under that ID: its votes, its confirmations and its requests for the group's state.

This matters when a member loses its disk. Started again on an empty directory it has forgotten its vote and its log. If its vote counted, it could help elect a leader that lacks acknowledged writes. The group ignores it instead and lists it under `rejected`. [Replace it](#replace-a-lost-member) by a member with a new ID.

- Never start a member on an empty directory to get it back under its old ID. Do not rely on the group to refuse it: before a member is seated, nothing tells its first process from a second one.
- A directory restored from an older copy keeps its identity but lost entries it confirmed, and perhaps a vote. Never restore a member's directory from a copy. The leader that heard those confirmations lists such a member under `rolled_back`, reports it on stderr, sends it no entries and does not count it for new writes. [Replace it](#replace-a-lost-member). If the current directory still exists, starting that one again clears the report.
- Without a [witness](#recognize-an-older-copy) only that leader can tell. When it is gone or has lost the lead, the restored member looks like one that is merely behind. It then receives what it misses, but its vote may already have helped to elect a leader without the lost entries.
- Deleting `.cluster-identity` makes the member a stranger to its own group.

### Recognize an older copy

After 0.2.0-beta.3 a member can keep a small file apart from its data directory:

```json
{"witness": "/another/disk/member-1.witness"}
```

This line goes next to `id` in the cluster file. A relative path starts at the directory of that file. The member writes its term, its vote and the end of its log there before it answers a peer. When it starts on a directory that holds less, it refuses and changes nothing. That also works when the leader that heard its confirmations is gone.

- Give every member its own witness. Put it where a restore of the data directory does not touch it. A copy of the whole disk or virtual machine takes the witness back too, and then nothing is noticed.
- The first start with this line creates the file. From then on the directory opens only with it: a member without the line, without the file or with the file of another directory does not start. So a lost data directory cannot come back empty under its old ID either.
- After a refusal start the current directory, if you still have it. Otherwise [replace the member](#replace-a-lost-member). Never delete or edit the witness or `.cluster-witnessed` in the data directory to get a member started.
- It costs one extra synchronized write of 89 bytes per stored change of the log.
- The file holds no documents and no secret.

## What a group accepts

Send writes to the leader. `GET /_rustsearch/replication` on any member reports it.

```json
{"role":"member","member":2,"term":4,"leader":"http://127.0.0.1:19201","commit":21,"applied":21,"last":21,"base":0,"adopted":0,"reused":0,"members":[{"id":1,"http":"http://127.0.0.1:19201","seated":true},{"id":2,"http":"http://127.0.0.1:19202","seated":true},{"id":3,"http":"http://127.0.0.1:19203","seated":true}],"voter":true,"rejected":[],"error":false}
```

| Field | Meaning |
| --- | --- |
| role | `leader` or `member`. An isolated leader can report `leader` until it hears a newer term. |
| leader | HTTP address from the cluster file, or null while unknown. |
| commit, applied, last | Log positions: confirmed by a majority, applied to the local indexes and stored locally. |
| base | Position of the last log entry this member dropped. |
| adopted | How often this process replaced its indexes by a peer's state. |
| reused | How many documents the latest adoption took from this member's own files. |
| members | The members as this one knows them, including a change that is logged but not confirmed. `seated` tells whether the group recorded the member's identity. |
| voter | False on a member that was removed, and on a new one until it adopted the group's state. |
| rejected | Members whose latest connection to this one presented a wrong identity. Each member reports only what it saw itself. |
| rolled_back | On a leader, members that miss entries they confirmed to it. [Replace them](#a-member-is-its-directory). |
| error | True after the member stopped applying its log. Restart it. |

The leader accepts:

- `PUT /{index}` with explicit mappings and `DELETE /{index}`
- a [write block](block.md#in-a-write-group) with `PUT /{index}/_block/write` and its removal with `PUT /{index}/_settings`
- index-scoped `_doc`, `_create`, `_update` and `_bulk` writes, including `if_seq_no` and `if_primary_term`
- with `--backup-root` or `--backup-s3`, [snapshots](snapshots.md#in-a-write-group) of its indexes, but no restore
- [`_delete_by_query`](delete-by-query.md) and [`_update_by_query`](update-by-query.md) on one index, one log entry per batch

Each request becomes one log entry of at most 32 MiB. `_version`, `_seq_no` and `_primary_term` are equal on all members, so a revision read from one leader guards a write on the next.

Every other change returns HTTP 400: automatic index creation, templates, aliases, rollover, reindex, pipelines, data streams, global bulk, flush, segment merges and resumable imports. `_refresh` reloads the readers of the member that receives it. Searches and reads work on every member. A [point in time](pit.md) belongs to the member that opened it and ends with that process. A member can be behind, and an isolated former leader serves its last applied state. For read-after-write use the current leader and compare `applied` with `last`.

## Failures

| Response | Outcome | Action |
| --- | --- | --- |
| 503 `cluster_not_leader` | Not applied. | Use the leader named in the reason. There is no redirect. |
| 503 `cluster_write_pending` | Not applied. An earlier entry for this index or a change of members is unresolved. | Wait for a majority, then retry. |
| 503 `cluster_member_failed` | Not applied here. | Restart the member and inspect its storage. |
| 500 `publication_uncertain` | Unknown. The entry is logged but no majority confirmed it within 10 seconds. | Once a leader has a majority again, read the affected IDs and revisions from it before any retry. |
| 409 | Not applied. The revision or the index changed first. | Read again and reconcile. |

A leader without a majority never acknowledges a write. Its logged entry either commits after the majority returns or is replaced by the new leader's entries. Until then it blocks further writes to that index on that member.

A group of three keeps accepting writes with one member down or isolated. With two down, nothing is acknowledged until a majority is back. A returning member receives the missing entries and replays them in order, including index removal and re-creation.

## Replace a lost member

`POST /_rustsearch/cluster/members` on the leader adds one member or removes one. It needs the admin grant when authentication is on. The change is a log entry. It is acknowledged once a majority of the changed group stored it, and it decides who votes from the moment a member logs it.

To replace member 3 of three after it lost its disk:

1. Stop what is left of member 3. Find the leader with `GET /_rustsearch/replication`.
2. Remove the lost member on the leader.

   ```sh
   curl -sS -X POST http://127.0.0.1:19201/_rustsearch/cluster/members \
     -H 'Content-Type: application/json' -d '{"remove":3}'
   ```

   The group now has two members and needs both for every write.
3. Add the new member under an ID that the group never used, with addresses no member uses.

   ```sh
   curl -sS -X POST http://127.0.0.1:19201/_rustsearch/cluster/members \
     -H 'Content-Type: application/json' \
     -d '{"add":{"id":4,"peer":"127.0.0.1:19304","http":"127.0.0.1:19204"}}'
   ```

4. Give the new member a private file with `"join": true`, the same `group` and `secret`, its own entry and the current members.

   ```json
   {
     "group": "5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e",
     "id": 4,
     "join": true,
     "secret": "replace with at least 32 random characters",
     "members": [
       {"id": 1, "peer": "127.0.0.1:19301", "http": "127.0.0.1:19201"},
       {"id": 2, "peer": "127.0.0.1:19302", "http": "127.0.0.1:19202"},
       {"id": 4, "peer": "127.0.0.1:19304", "http": "127.0.0.1:19204"}
     ]
   }
   ```

5. Start it on an empty directory with `--bind` set to its `http` address. It asks for no vote and confirms no write until the leader has logged its identity and sent it the state of the group. Wait until its status shows `"voter":true` and `applied` equal to the leader's `last`.

Keep the files of the other members as they are, and keep `join` in the new member's file. After a restart every member reads the current list from its directory.

Rules the leader enforces with HTTP 400:

- One request adds one member or removes one.
- A member ID is used once. A new ID is higher than every ID the group ever had, including removed ones. IDs end at 255.
- A group has 1 to 7 members with distinct loopback addresses.
- The leader cannot remove itself. Stop it, wait for the next leader and ask that one.

Other answers:

| Response | Outcome | Action |
| --- | --- | --- |
| 503 `cluster_not_leader` | Not applied. | Ask the leader. |
| 503 `cluster_write_pending` | Not applied. An earlier change, or the first entry of a new leader, is not confirmed yet. | Retry after a moment. |
| 500 `publication_uncertain` | Unknown. The change is logged but no majority of the changed group confirmed it within 10 seconds. | Read `members` from the leader before any retry. The change can still take effect. |

While a change is logged but not confirmed, the leader refuses every write with `cluster_write_pending`.

Remove first, then add. Adding first makes a group of four that needs three members, and the lost one cannot confirm anything. An even group tolerates no more failures than the odd group one smaller.

A removed member that still runs shows `"voter":false`. The others ignore its requests for votes while they hear a leader. Stop it. Its ID is spent, so its directory cannot join again.

## Change the version of a group

Restart one member at a time with the new binary, the leader last. Before each step require that `GET /_rustsearch/replication` on every member names the same leader, reports no error and shows `applied` equal to `last` once writes pause. Writes stop briefly when the leader restarts.

The format of peer messages carries a version, but members do not negotiate one. Test the exact pair of revisions on disposable data first:

```sh
node benchmarks/cluster-upgrade.mjs OLD_BINARY NEW_BINARY
```

The check moves three members to the new binary, back to the old one and forward again, with three writers and with SIGKILL instead of an orderly stop. It requires that each version led a group with both versions, that all members end with equal documents and revisions, that every acknowledged write is present and that no refused write is. On 20 December 2026 it passed for debug builds of 7c2555f and ad8c051 on one host. Both revisions use the same peer and log format, so this does not show that a change of format works. It writes documents one at a time to one index. It does not cover index creation or removal in a mixed group, and it is not part of `check.sh`, because it needs a second binary.

## Log length and members that fall far behind

Once a member has applied twice `retain` entries beyond its base, it drops all but the last `retain` of them. Memory and the log file stay bounded by that window plus whatever is not applied yet.

A member that needs entries the leader dropped receives the leader's applied state instead:

1. The leader freezes a consistent view of every index between two applied entries and streams it over a separate peer connection, with one checksum over the whole stream.
2. The receiver first says up to which sequence number it has each index. The leader then sends only newer documents, and for the rest just the sequence numbers that still exist. An index the receiver lacks, or that was removed and created again, is sent whole.
3. The receiver stores the stream in its data directory, checks it and builds an exact copy of every index in a staging directory: documents, `_version`, `_seq_no`, `_primary_term`, deletion history and sequence counter.
4. Its member thread adopts the copy only if the position is beyond what it committed and its own log does not already hold it. It then records the decision, replaces its consensus log, replaces all index directories and records the position.
5. A restart at any point finishes the replacement or discards the staged copy. The member never serves a mix.

Adoption removes every local index, including ones the leader no longer has. Open point-in-time views end. A write that this member logged as a former leader and that falls at or below the adopted position reports `publication_uncertain`.

The copy of an index that the receiver already had starts from hard links to its own segment files, so unchanged documents are neither sent, stored nor indexed again. The leader sends a count and a checksum over the ID, source, version and sequence number of every document. If the result does not match, the receiver throws it away and asks for everything the next time. The leader still reads all of its documents for this.

The stream and what is new in the copy need disk on the receiver next to the current indexes. For a member that starts empty that is twice the catalog. A transfer that breaks off starts again. A leader sends to one peer at a time per member and retries after a second. While a member waits for the state it keeps hearing its leader, so a transfer may take longer than the time after which a member asks for votes. The `0.2.0-beta.2` prerelease and builds of main before 25 December 2026 lack this: a transfer of more than about a second could then fail over and over and keep replacing the leader.

To fill an empty group from a snapshot, see the [group restore drill](restore-drill.md#restore-onto-an-empty-local-write-group-main-only).

Earlier versions, `0.2.0-beta.2` among them, know only complete states. A leader notices that and sends one, and such a leader sends one to every member.

`node benchmarks/cluster-transfer.mjs BINARY DOCUMENTS` measures a transfer to an empty member and one to a member that missed changes to 1% of the documents. With a release build and 200,000 documents of 20 words on a busy Apple laptop these took 5.8 and 1.9 seconds, including the start of the process. That is one run, not a benchmark. The second transfer took 197,999 documents from the member's own files. A second binary as third argument runs the other two members on another version.

## Limits

- Members change one at a time and only through a leader with a majority. A group that lost its majority for good cannot be repaired in place. There is no forced change. What a remaining member holds can be [copied into a new group](shards.md#rescue-an-index-from-a-group-without-a-majority), possibly without the last acknowledged writes.
- A member that returns from an older copy of its directory is detected by its own [witness file](#recognize-an-older-copy), or else [only by the leader](#a-member-is-its-directory) that heard it confirm the missing entries.
- A new member is a voter from the moment the change is logged, before it holds any data. Until it caught up, the group tolerates one failure less than its size suggests.
- State transfer to an empty member copies the whole catalog and needs free disk for it twice on the receiver.
- All addresses are loopback. Peer traffic is encrypted only with `tls`, and client traffic only with `--tls-cert`.
- One group holds every document of its indexes. A [router](shards.md) can place documents over several groups with a fixed shard count. No automatic rebalancing, snapshot transfer or cross-cluster search. Upgrades between different peer formats are not supported.
- A burst of more than 32,768 deletions inside the deletion history window delays every member until the history expires.
- Elections run on short fixed timers. On an overloaded machine the lead can change without a fault, and writes then get 503 `cluster_not_leader` more often. Offer such a write again to the new leader.
- One unresolved entry blocks writes per index, so throughput is one confirmed request at a time per index.

## Evidence

`node benchmarks/cluster-witness.mjs target/debug/rustsearch` puts a member's directory back from an older copy while the leader is gone and the third member missed the last confirmed write. Without a witness the two elect a leader and that write is lost. With one the member refuses to start, and its current directory brings the write back. Before that, twelve rounds of SIGKILL under writes, four of them on all members at once, must never be mistaken for an old copy. Unit tests cover older terms, votes and logs, an exchanged or missing file and a damaged record.


`server/tests/cluster.rs` runs three members in one process: refusal on a non-leader, equal documents and revision tokens on all members, loss and return of the leader, and refusal of unsafe files and foreign directories. With `retain` set to 4, a member that missed some 30 entries, an index removal and an index creation adopts the leader's state, later leads the group, honors a revision read before the transfer and continues the version of a deleted ID.

Unit tests send a real stream and then replay it with a changed byte at every seventh offset and cut at every eleventh. Each one is refused and leaves no file. They also interrupt the directory replacement after each step and require the same final state.

The same test runs a second time with `tls`, state transfer included. `node benchmarks/cluster-tls.mjs target/debug/rustsearch` creates certificates with the commands above and records everything three processes send each other. Without TLS the recording contains the shared secret, a field name and a document. With TLS it contains none of them, while a member that fell behind still adopts the state. In the round without TLS the relay also holds the transfer for six seconds, and the member must still adopt that state. A process with the right secret and number but without a certificate, or with one of another authority, hears no leader and receives no writes. Unit tests check that a certificate does not speak for another member or group. Deliberate defects that accepted any certificate for any number, asked for no client certificate or skipped the check at the start each made a test fail.

`node benchmarks/cluster-partition.mjs target/debug/rustsearch` starts three processes on fresh loopback data and reaches every peer through a local relay. Every member runs with the same `--auth-file`, and a missing token, a reader's write and a reader's status request are refused on each. With four concurrent writers it isolates a follower, isolates the leader, cuts links in one direction, kills the leader, kills two members and kills all three with SIGKILL. After each fault it requires that all members hold identical documents and revisions, that every acknowledged write is present, that no refused write was applied and that an uncertain write was applied on all members or on none. The probe sets `retain` to 6. One round keeps a member down for 20 acknowledged writes and requires that it adopts the leader's state. Another kills that member six times at random moments within 600 ms of its start, during transfer and replacement. Every member must keep a bounded log.

Deliberate defects in a scratch build made the probe fail: applying a replayed batch twice, reporting an unconfirmed write as refused and recording the position before applying. Four more made the transfer tests fail: keeping indexes the adopted state lacks, swapping version and sequence number, not recording the adopted position and accepting a damaged stream.

The consensus model underneath covers membership change. `cargo test --locked -p rustsearch-server --lib consensus::` runs 300 seeded schedules that add and remove voting members among message loss, duplication, partitions, restarts and dropped log prefixes. A new member starts with nothing and adopts a snapshot that names the voters. The schedules require one leader per term, one history, every acknowledged entry and convergence of the final voters. Removed members keep asking for votes and must not depose the leader. A directed test replaces a lost member by a new identity and then loses the old leader as well. Ten deliberate rule breaks each made a test fail. Allowing two uncommitted changes at once made members disagree on an entry.

The same file replaces a lost member in a running group. The leader refuses a change that names two steps, its own removal, a spent ID or a non-loopback address, and a non-leader refuses every change. After the removal two members still commit. Member 4 starts empty, adopts the state, shows the same documents and elects a leader together with one founder once the old leader stops. Its membership survives a restart. The lost member then returns with its old directory and neither raises the term nor accepts a write.

A second test loses a member's directory after a write that only this member and the leader confirmed. Started again on an empty directory with its old file, it and the member that missed the write stay without a leader for four seconds and refuse writes. With the old leader back the write is still there. Asking to join under the old ID gets no state either, also once the leader has dropped the entries it would need.

A third test puts a follower's directory back from a copy made five writes earlier. The leader reports that member and the other two still accept writes. In the consensus model the same step first made the leader resend one message without end: 11800 messages in 60 ticks. The model now also requires that the member's silence commits nothing and that its current directory clears the report. A member that is only behind must not be reported. Deliberate defects that kept resending, never cleared the report, forgot the confirmation or counted every refusal each made a test fail.

`node benchmarks/cluster-replace.mjs target/debug/rustsearch` runs the replacement between processes with three concurrent writers. It deletes a follower's directory, removes that member, adds member 4 and kills it four times at random moments while it joins. It then stops the leader, removes it, adds member 5 and starts the removed leader again next to the group. At the end the three members hold identical documents and revisions, every acknowledged write and no refused one, before and after a restart of all three.

Deliberate defects in a scratch build: accepting a wrong identity, sending state to a member with a wrong identity, forgetting seats on a change of members, letting a later identity replace a seat, allowing a spent ID, not storing the identity, not storing the adopted members and ignoring the file's addresses each made a test or a probe fail. Not storing an applied change made the replacement probe fail after the restart. Two more went unnoticed, because another rule covers them: a leader that tries to remove itself is also refused by the consensus model, and remembering an earlier identity after a rejection only matters to a leader process that heard both.

`node benchmarks/cluster-transfer.mjs target/debug/rustsearch 450000` loads documents while one member is stopped and measures how long that member takes to adopt them. In one run on 25 December 2026 with a debug build on a shared machine, 450,000 documents of 20 words took 37 seconds without an election. The receiver confirms only after it built its indexes. A sender that stops waiting after 30 seconds does not make the receiver throw away a complete state.

Not tested: separate hosts, real networks, power loss, disk faults, a full disk during a transfer, clock steps, catalogs above 450,000 small documents, groups of five or seven processes, mixed versions, a change of members during a partition between processes and a witness file on another disk.
