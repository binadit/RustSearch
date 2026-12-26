# Keep a durable local audit trail

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, the Unix CLI can record every request in one private file
before it runs. The option is off by default and requires
[`--auth-file`](rotation.md).

```sh
umask 077
rustsearch --data ./data --auth-file ./keys --audit-file ./audit.log
```

The server creates the file with mode 0600 or continues an existing one.
A file with other permissions, a directory or a damaged file stops the
start. Nothing is repaired or removed.

## What is recorded

Each line is an eight-digit checksum, a space and one JSON object.

```text
5f0c2a91 {"action":"_search","caller":"west-desk","event":"request","index":"tickets","method":"POST","role":"filter","seq":41,"unix_ms":1797441600123}
9b77e0d4 {"action":"_search","caller":"west-desk","event":"response","index":"tickets","method":"POST","request":41,"role":"filter","seq":42,"status":200,"unix_ms":1797441600125}
```

| Field | Meaning |
| --- | --- |
| seq | Counts from 1 without gaps. |
| event | start, close, request, response, denied, [reload](rotation.md#reload-grants-without-a-restart) or, on main, [keys](identity.md#read-the-published-keys). |
| caller | The grant's name, or `line-N` for the Nth grant of the auth file. For a token of an [identity provider](identity.md), `idp:` followed by the matched groups joined with `+`. null without a valid token. |
| role | admin, monitor, scoped, filter, view or source. null without a valid token. |
| method | GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS or OTHER. `-` on a reload or keys record. |
| index | The first path segment when it is one canonical index name. Otherwise null. |
| action | The route keyword such as `_search`, `_doc` or `_cat`. Otherwise null. |
| status | The HTTP status of a response or denial. |
| request | On a response, the seq of its request record. |
| torn | On a start, the length of a cut-off line just before it. |

Name a grant by adding `name:LABEL` as the last field of its line in the
auth file. A label holds 1 to 32 lowercase letters, digits, underscores
or hyphens, starts with a letter or digit, is unique and does not start
with `line-`. Without names, a rotation or reload that reorders lines changes what
`line-N` means. Keep each version of the auth file's names with the trail.

The trail never contains tokens, headers, URL parameters, document IDs,
query text, request or response bodies, error details or index names
outside the canonical form. Index names and traffic patterns remain
sensitive. Restrict access to the file.

## Order and durability

1. A request without a valid token, without the needed grant or from a
   non-local origin gets one `denied` record. It does not run.
2. An allowed request gets a `request` record. The handler starts only
   after that record has been written and synchronized.
3. The response leaves only after its `response` record has been
   synchronized. Records that wait at the same moment share one write.
4. A request record without a response record means the process stopped
   in between. The request may or may not have taken effect.

When a write to the trail fails, the server stops serving. A request
that has not started returns HTTP 500 with type `audit_unavailable` and
does nothing. A request that already ran returns HTTP 500 with type
`audit_incomplete`. Read the affected state before any retry. Every
later request returns `audit_unavailable` until the operator fixes the
storage and restarts the CLI.

## Sign the trail

The checksums detect damage. They do not stop someone who can write the file and recomputes them. With a key every record also carries an Ed25519 signature.

```sh
rustsearch --create-audit-key ./audit.key
rustsearch --data ./data --auth-file ./keys --audit-file ./signed.log --audit-key ./audit.key
```

The first command creates a new file with mode 0600 and prints the public key. It never replaces a file. Keep the public key where the trail is reviewed. It verifies a trail and cannot write one.

- Each line ends with a space and 128 hex characters. The signature covers the record, its checksum and the previous signature, so records of another trail or another moment do not fit.
- A trail is signed from its first record to its last. The server refuses to continue a signed file without its key, with another key, or an unsigned file with a key. Start a new file to begin signing or to change the key.
- The key is read once at start and needs the same private file mode as the auth file.

```sh
rustsearch --verify-audit ./signed.log --audit-public-key HEX --audit-checkpoint SEQ:SIGNATURE
```

`checkpoint` in the output is the number and signature of the last record. Store it on another machine after each review and pass it next time. Verification then fails when records up to that point were removed or the whole file was replaced by an older one. Without a checkpoint, removed records at the end go unnoticed.

A signature proves that the holder of the key wrote the record. Someone who controls the server account can read the key and sign false records from then on. Records before the last stored checkpoint stay protected.

## Verify the file

```sh
rustsearch --verify-audit ./audit.log
```

The command reads the file offline and prints the number of records, the
last seq, the number of torn lines, how the file [connects to others](#rotate-the-file), the bytes of an unfinished last line, whether signatures are `none`, `unchecked` or `valid`, and a checkpoint for a signed file. It exits nonzero when a checksum,
a sequence number or the line structure does not fit. Each checksum
covers the previous one, so an edited, removed, inserted or reordered
record is detected.

A crash can cut off the last line. The next start leaves those bytes in
place and writes a `start` record that names their length. Only such a
named line is accepted during verification. If a second crash interrupts
that start record itself, the file no longer verifies. Keep it and start
with a new file.

## Rotate the file

After 0.2.0-beta.3 a running server can go on in a new file:

```sh
mv ./audit.log ./audit-2026-12.log
kill -HUP "$PID"
rustsearch --verify-audit ./audit-2026-12.log
```

- The server writes a last record with event `close` to the moved file, creates a new one under the old name and prints `RustSearch continues its audit trail in a new file`. Until then it writes to the moved file, so no record is lost. Move it within the same file system.
- `seq` continues in the new file, because a response can follow there on a request in the old one.
- The first record of the new file has `follows`: the end of the file before it. `--verify-audit` prints `follows`, `end` and `closed` for each file. The files belong together when `follows` equals the `end` of the one before. In a signed trail that is the last signature, so a removed or replaced file shows up. Without a signature it is a checksum, which detects a mistake and not an attacker.
- A closed file is never continued. If another file stands under the old name, the server keeps writing to the moved one and says so on stderr.
- SIGHUP also [reloads the grants](rotation.md#reload-grants-without-a-restart). With `--failover` it does neither.
- A process that dies while it creates the new file can leave one without `follows`.

## Evidence

Run `node benchmarks/audit-trail.mjs target/debug/rustsearch`. It starts
disposable loopback servers with fresh tokens and synthetic data.

- 15 requests by four grants and two anonymous callers each leave the
  expected caller, role, index, action and status. The record is in the
  file when the response arrives.
- 120 concurrent requests leave 120 request and 120 response records.
- After SIGKILL under write load, every write that was answered has its
  response record. The restart continues the chain behind a torn line.
- Tokens, document IDs, query words, body text and URL parameters are
  absent from the file.
- Seven kinds of damage fail verification and stop the next start: a
  changed status, a changed caller, a removed, swapped or inserted
  record, a torn line in the middle and foreign text. The damaged file
  is left unchanged.

- In a signed trail, a hidden refusal, a changed caller and stripped
  signatures pass the recomputed checksums and fail with the public key.
  A trail cut back to its first records fails with a checkpoint. The
  server does not continue a signed file without its key.

Ten deliberate defects in the implementation each make the probe or
the unit tests fail. Run
`cargo test --locked -p rustsearch-server --bin rustsearch trail::` for
a failing device and the verification rules.

## Limits

- The checksum chain detects accidental damage and simple edits. It is
  not a signature. Someone who can write the file can recompute it, and
  removing complete records from the end is not detected. Sign the trail
  and keep checkpoints elsewhere when that matters.
- Records are not sent to another machine. Losing the disk loses the
  trail.
- A start with a key checks every signature in the file first. Start a
  new file from time to time.
- Synchronization uses the operating system's file sync on one local
  disk. Power loss has not been tested.
- Each request waits for two synchronized writes. In 300 sequential
  count requests on a laptop SSD with a debug build on 19 December 2026,
  the median rose from about 2 ms to about 12 ms. Measure before relying
  on it under load.
- The file grows until you [rotate](#rotate-the-file) it. In 0.2.0-beta.3 that needs a stop.
- Document IDs are left out, so the trail shows who read or wrote in an
  index and not which document.
- Members of a [local write group](cluster.md) each keep their own file.
  The embedded router and the MCP adapter record nothing.
- No client certificates. A caller is whoever holds the token.
