# Compare effective access before a migration

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `node tools/compare-access.mjs access.json` on a local Linux or macOS
machine with Node.js 22.13 or newer. It reads one operator-prepared file
and prints counts. It never contacts either deployment or reads the CLI
key file. Do not supply credentials, role definitions or personal data.

## Establish the scope first

1. Independently inventory the identities and physical indexes on both
   sides. Use the union, including principals and indexes that exist on
   only one side. Map corresponding names to consistent, non-secret
   labels. Keep the crosswalk private. Do this before collecting decisions.
2. Resolve effective access separately for each side, accounting for
   inherited privileges and denials. Verify the same operations on the
   same kind of physical resource. Use isolated synthetic data for write
   probes. Only enter `false` for a confirmed denial. An unavailable
   service, absent identity, missing index or inconclusive check cannot
   establish denial. Leave unresolved rows out so comparison fails.
3. Include exactly one row per identity and index pair in both lists.
   Both actions require booleans. A write grant does not imply a read
   grant. Freeze policy changes while collecting both inventories.
4. Save the private file in a trusted directory. Do not edit or replace
   it during comparison. The following example grants an extra write
   permission on the target.

```json
{
  "format": "rustsearch-access-v1",
  "identities": ["person-1"],
  "indices": ["catalog"],
  "source": [
    {"identity":"person-1","index":"catalog","read":true,"write":false}
  ],
  "target": [
    {"identity":"person-1","index":"catalog","read":true,"write":true}
  ]
}
```

## Interpret the result

```json
{"identities":1,"indices":1,"pairs":1,"read":{"gained":0,"lost":0},"write":{"gained":1,"lost":0}}
```

- Exit 0 means the supplied read and write decisions agree across the
  declared scope. The tool cannot detect an identity or index left out
  of the original scope list entirely.
- Exit 2 means at least one decision differs. Each gain goes from false
  to true. Each loss goes from true to false. Review both before cutover.
  Counts are independent, so a gain cannot cancel out a loss elsewhere.
- Exit 1 means incomplete or invalid evidence. There is no partial
  report. The CLI prints a fixed error without paths, identities,
  index names, secrets or input values.

Rows can be in any order. Keys and labels are case-sensitive. Supply
1 through 256 distinct labels per axis, up to 4,096 pairs. Identity
labels match `[A-Za-z0-9][A-Za-z0-9_.-]{0,62}`. Physical index labels
match `[a-z0-9][a-z0-9_.-]{0,127}` excluding `healthz`. Use a regular
UTF-8 JSON file up to 1 MiB. Duplicate keys, extra properties, duplicate
pairs, wildcards, final symlinks and unknown labels are rejected.
Parsing permits three container levels and 196,608 structural tokens.

This comparison covers binary, whole-index document read and write
decisions. Do not reduce partial privileges, field masks, document
filters, create-only rights or context-dependent policies to booleans.
Assess those separately, along with aliases, streams, administration,
deletion, network access and global endpoints. Agreement does not
prove that the operator inventory is complete or that real policies
remain unchanged.

## Reproduce the synthetic test

Run `cargo build --locked -p rustsearch-server` followed by
`node benchmarks/compare-access.mjs`. The benchmark starts a disposable
authenticated CLI and creates two synthetic physical indexes. It checks
actual GET and PUT access with two scoped tokens. Only HTTP 403 counts
as denial. The benchmark contrasts the observed target decisions with
a fixed synthetic source, then checks equality, omissions on both sides,
duplicates, redaction and bounds. The comparator itself stays offline.

To compare effective read access on one trusted pair of local endpoints, use [read probes](compare-reads.md).
