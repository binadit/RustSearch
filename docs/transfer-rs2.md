# Transfer a verified rs2 snapshot between offline stores

RustSearch is designed as an alternative to OpenSearch for local full-text search.

[transfer-rs2.mjs](../tools/transfer-rs2.mjs) sends one complete snapshot
as a binary stream. The receiver adds missing objects to an
[incremental backup store](backup-rs2.md). Network use is the full snapshot
size on every transfer. Unrelated manifests and chunks stay at the source.

## Before transferring

- Install the same trusted tools on both machines with Node.js 22.13 or
  newer on Linux or macOS. Include `backup-rs2.mjs` and its dependencies.
- Use offline stores owned by the operator with mode 0700, stable physical
  paths without symlinks, private writable parents and no concurrent writers.
  Pre-create the receiving store. Neither tool locks the directory.
- Record the 64 lowercase hex characters of the SHA-256 manifest ID separately
  from the backup. Verify the expected ID through a trusted channel. A hash
  alone does not authenticate a sender.
- Allow one snapshot size at the sender and up to three at the receiver
  (incoming file, private validation store and new destination objects),
  plus manifests, filesystem blocks and inodes. The inherited limit is
  256 MiB per snapshot. Staging uses private siblings of the store.
  Reserve additional space for separate restore checks.

## Example with an existing SSH setup

This Bash example assumes a previously verified SSH host key, a dedicated
account configured under the local SSH alias `backup-peer` and fixed paths.
Keep credentials in existing SSH configuration. The tools accept no login
parameters and launch no SSH process. Prefer an account restricted to a
fixed receiving command with an independently pinned expected ID.
Do not interpolate untrusted paths or remote commands.

```bash
set -euo pipefail
umask 077
[[ "$MANIFEST" =~ ^[0-9a-f]{64}$ ]] || exit 1
node tools/transfer-rs2.mjs send /srv/backup/source "$MANIFEST" |
  ssh -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ForwardAgent=no \
    -o ClearAllForwardings=yes backup-peer \
    "node /opt/rustsearch/tools/transfer-rs2.mjs receive /srv/backup/store $MANIFEST"
```

Keep binary stdout private. Avoid terminal output, logging, PTYs and text
conversion. Configure transport timeouts independently. The sender validates
the manifest, chunks, complete SHA-256 and rs2 framing before emitting bytes.
The receiver validates a private copy and compares its canonical manifest
before publishing anything to the destination. Existing objects are verified
and reused. No existing file is replaced or pruned. An identical second
transfer reports zero `new_bytes`.

## Interpret the result

- Exit 0 on both ends and matching receiver JSON `manifest` confirm publication.
  Verify recovery separately with `backup-rs2.mjs restore`, a fresh RustSearch
  data directory and application checks.
- Exit 1 indicates rejection or incomplete transfer. An invalid stream cannot
  publish a manifest. Check the digest, permissions, free space and input.
- Receiver exit 2 means publication is uncertain. Inspect the destination
  before retrying. Unreferenced chunks or a complete manifest may exist.
  A lost SSH connection, process kill or missing confirmation also leaves the
  remote outcome unknown. Check the receiving host even if only the local
  sender reported a failure. Interrupted runs may leave private staging files.

## Reproduce without a network

```sh
node benchmarks/transfer-rs2.mjs target/debug/rustsearch
```

The [local drill](../benchmarks/transfer-rs2.mjs) uses a pipe and temporary
stores. It checks two synthetic revisions, exact byte reconstruction, native
offline restore, reuse on retry, rejection of a lost byte, corruption, an
incorrect manifest, links and damaged existing objects, plus simulated
directory sync failure. It does not test SSH, remote disks or network recovery.

## Two-host rehearsal

An additional test sent two synthetic files over SSH from macOS to a
separate Linux x86-64 build host. The receiver ran as a non-root user in
an isolated container with one CPU and 768 MiB of memory. Each Linux
restore used a fresh data path. Both snapshots returned over SSH with
identical SHA-256 digests and byte-for-byte comparisons.

| Transfer | Stream bytes | New chunk bytes | Reused bytes | Seconds |
| --- | ---: | ---: | ---: | ---: |
| First | 378743 | 378743 | 0 | 3.009 |
| Second | 378778 | 119802 | 258976 | 1.996 |
| Second repeated | 378778 | 0 | 378778 | 2.649 |

These are single observations including SSH overhead. The test covered
offline restoration on one remote node. Distributed recovery, automatic
scheduling and failure detection were outside this test.
