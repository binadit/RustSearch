# Verify local segment checksums offline

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use this check on a trusted, stopped local catalog or a consistent offline
copy. Stop all writers, failover processes and external file changes first.
A full check reads every active segment file of one physical index. Allow
enough time and disk bandwidth. No running server or API token is needed.
Restrict filesystem access to the operator.

```sh
rustsearch --data /path/to/stopped-copy --verify-index catalog
```

Supply only the data directory and one existing physical index name.
Aliases, data streams, backing generations and wildcard selections are
unsupported. The command takes an exclusive, nonblocking lock on the
existing `.rustsearch.lock` file opened read-only. It refuses to create a
missing catalog or lock. For a dynamic index it follows only the generation
named by `CURRENT`. It never starts a listener, opens a writer, runs garbage
collection or attempts a repair.

## Interpret the result

Exit status 0 produces one JSON object. A possible result is
`{"segments":1,"files":6,"bytes":9368}`. The byte count covers the verified
component files, including their footers. An empty index can report three
zeros. A nonzero exit means the check did not establish success. Causes
include an active catalog, an invalid name or generation, unreadable data,
malformed metadata, unsupported files and checksum mismatches. Output omits
source content, paths and per-file details.

The check requires regular `meta.json` and `.managed.json` files of at most
16 MiB each. It reads the committed segment list and derives each required
component path independently of the managed file list. For each segment it
checks the postings, positions, term dictionary, stored documents, fast
fields and field norms. Segments with deletes also require the active
delete mask. Every component must be a regular file, listed as managed,
with a readable footer and matching Tantivy CRC. A missing registration
fails the check even if the corresponding file exists.

On main the offline check and writer reopen also validate the current
commit payload when present. The next sequence number must fit a
nonnegative signed 64-bit integer and the primary term must be between
1 and 2^52 inclusive. The check validates deletion history size, IDs and
nonzero expiry timestamps before discarding expired entries on writer
open. It accepts all historical unsigned 64-bit deletion versions.
It does not compare expiry with the current clock during validation.

Older indexes can lack a payload or deletion history. A missing payload
cannot be distinguished from an older format by this check. It does not
compare the clock to every stored revision, verify document contents or
cover snapshot files, unused files, prior generations or other indexes. A CRC cannot prove
authenticity or detect every change. Use only a trusted local filesystem
with working advisory locks. The operating system may update read access
times. Concurrent modifications outside the catalog lock are unsafe with
memory-mapped files.

On failure, preserve the original files, confirm the catalog is stopped
and investigate on a separate copy. Verify a known-good backup and compare
its document contents and revisions before considering a recovery.

## Reproduce the checks

Run `cargo test --locked -p rustsearch-server --test verify_index`.
Also run `cargo test --locked -p rustsearch-core --lib commit_payload`
for clock bounds, older payloads and unchanged metadata on refusal.
The tests operate on disposable synthetic catalogs. They change bytes in
each component type, truncate files, omit metadata or registrations,
exercise invalid generations and check lock contention. Before and after
each CLI invocation the test compares directory entries, file contents,
modification times, read-only flags, symlink targets and Unix inode numbers.
The inventory includes the catalog and Tantivy lock files.
