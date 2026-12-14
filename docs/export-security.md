# Test HTTPS export with OpenSearch Security

RustSearch is designed as an alternative to OpenSearch for local full-text search.

[This optional test](../benchmarks/export-security.mjs) starts a separate
OpenSearch 3.9.0 process with the official Security plugin. It uses only
synthetic data, a one-day self-signed certificate with IP SAN 127.0.0.1
and randomly generated credentials. It does not accept a running endpoint
or operator credentials. Do not copy the fixture settings into production.

## Isolated environment

Use a disposable non-root Linux container with only loopback networking,
no published ports and no host credentials. The tested configuration used
Fedora 44, two CPUs, 2 GiB memory, a private executable 900 MiB tmpfs,
Node.js 24.14.0 and the OpenSearch bundle's own JDK. Keep input files
read-only and provide a fresh writable temporary directory. Outside the
container, verify the official distribution's SHA-512 before extracting
it. Use a fresh distribution tree, never a live configuration or data
directory.

Mount the extracted bundle at `/fixture/x64`, Node at `/fixture/node`,
and the repository's `benchmarks` and `tools` directories under `/fixture`.
Run the following inside the isolated environment.

```sh
export OPENSEARCH_JAVA_HOME=/fixture/x64/jdk
/fixture/node /fixture/benchmarks/export-security.mjs /fixture/x64 /fixture/x64
```

The first argument supplies binaries, base configuration, modules and
libraries. The second supplies only the matching Security plugin and its
configuration. Both can point to the same unmodified bundle. The script
copies these inputs into a private temporary tree, invokes the bundled
JDK to generate TLS material and uses the plugin's own password library
to generate bcrypt hashes. Normal cleanup stops the child and removes
the private tree. Discard the container after each test, including any
interruption.

## Acceptance checks

A fixture administrator creates two single-document indexes. A separate
reader gets read permissions for `visible`. The following checks run.

- HTTPS mapping and settings access on `visible` succeeds. The test role also grants `indices:monitor/settings/get` for that index.
- Mapping, settings and document reads on `denied` return HTTP 403.
- An attempt to replace the document on `visible` returns HTTP 403.
- The [metadata assessment](assess-https.md) confirms the keyword field and settings on the permitted index. It exits 1 without a report on the denied index.
- The [exporter](export.md) runs with `--https` and a private reader
  configuration. Its permitted export passes the v1 integrity checks and
  contains the expected document and source. Its denied run exits 1 and
  publishes no output file.

The fixture proves these specific operations with one local user database
and two indexes. It does not discover effective permissions, test external
identity providers or establish document-level or field-level behavior.

## Compare effective reads on both engines

To run the optional [read comparison](compare-reads.md), also mount a
trusted, executable RustSearch Linux CLI at `/fixture/rustsearch`.
Use the same isolated environment and JDK as above.

```sh
/fixture/node /fixture/benchmarks/export-security.mjs /fixture/x64 /fixture/x64 /fixture/rustsearch
```

The test seeds a separate authenticated target with two physical indexes.
A reader with matching grants and one with reversed grants exercise four
cases for both the mapping and document `a`. Access stays allowed, stays
denied, is gained or is lost. Each comparison must report exactly the
expected counts. This tests observed read decisions on the selected
resources. It cannot certify complete role equivalence or field visibility.
