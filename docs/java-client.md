# Java client compatibility probe

RustSearch is designed as an alternative to OpenSearch for local full-text search.

The [Java probe](../benchmarks/java/Probe.java) uses the official `org.opensearch.client:opensearch-java:3.11.0` typed client, its Apache HttpClient 5 transport and Java records. The same client code runs against RustSearch and optional OpenSearch reference ports. There is no custom response mapper or proxy.

Use the current `main` build. The published `0.2.0-beta.1` binary lacks response fields required by this client. The probe needs Bash, JDK 21 and Maven 3.9. The first run downloads Maven dependencies into `target/java/repo`. Build output and the temporary RustSearch directory stay under `target/java`. Java and Maven are test tools only.

## Run locally

From the repository root with `java` and `mvn` on PATH:

```sh
cargo build --locked -p rustsearch-server
bash benchmarks/java/run.sh target/debug/rustsearch
```

The [runner](../benchmarks/java/run.sh) starts the specified executable on a free loopback port using a new data directory. It stops that process and removes the directory on exit. To compare against OpenSearch, start a disposable local reference instance with plain HTTP and no authentication. Supply its port as a second argument.

```sh
bash benchmarks/java/run.sh target/debug/rustsearch 19263
```

Each server receives writes to a new, randomly named index. The probe deletes that index after the test. Only use disposable instances. The runner does not stop the reference server.

## What this checks

- Explicit mappings, index acknowledgement, index existence and cleanup.
- A missing ID returns `found() == false`. Creating a duplicate ID raises a transport exception with status 409. A subsequent GET must return the original record.
- Two writes with refresh enabled return typed responses and the index contains two records.
- Phrase search returns exactly one expected ID and the original typed record. The Java client automatically sends `typed_keys=true` on this request.
- A second search with `size: 0` returns typed `stats`, `value_count`, `avg`, `min`, `max` and `sum` results. A keyword terms bucket contains two tickets and one distinct owner, checked through the client's typed cardinality accessor.
- Deleting a document changes the result of its existence check.

A successful run prints one line per server. The reference environment uses OpenSearch 3.9.0. With `typed_keys=true`, RustSearch prefixes response names with their result types. For example, the wire response contains `stats#times`, `sterms#teams` and `cardinality#owners`. The client exposes these as `times`, `teams` and `owners`. Typed terms require a keyword field. A numeric terms field returns HTTP 400, even though numeric metric aggregations are supported. Requests that omit `typed_keys` or set it to false keep the original labels.

This test does not check bulk responses, authentication, cancellation, compression, TLS, version discovery or cluster behavior. See [the other client probes](clients.md) for additional coverage.
