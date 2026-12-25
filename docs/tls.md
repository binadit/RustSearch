# Serve HTTPS with a local certificate

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, a standalone server, a [member of a write group](cluster.md) and a [shard router](shards.md) can serve HTTPS instead of plain HTTP. Pass a PEM certificate chain and its private key together.

```sh
rustsearch --data ./data --bind 127.0.0.1:9200 \
  --tls-cert /path/to/server.crt --tls-key /path/to/server.key \
  --auth-file /path/to/tokens
```

The server then prints `RustSearch listening on https://127.0.0.1:9200`. Clients must trust the certificate, or the authority that signed it, and connect with a name or address in its subject alternative names. A self-signed certificate for local tests:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 30 \
  -subj /CN=localhost -addext subjectAltName=IP:127.0.0.1,DNS:localhost \
  -keyout server.key -out server.crt
chmod 600 server.key
```

## A write group and its router

Start every member of a [write group](cluster.md) with `--tls-cert` and `--tls-key` next to `--cluster`. The leader address in replies and in `GET /_rustsearch/replication` then starts with `https://`. A member assumes that the whole group does the same.

A [router](shards.md) takes the same two options for its own clients. To reach members over HTTPS, name the authority that issued their certificates in the route file. The path is relative to that file.

```text
tls-ca member-ca.crt
shard 0 127.0.0.1:19201 127.0.0.1:19202 127.0.0.1:19203
```

- The setting applies to all members of the file. The router checks each certificate against the authority and the member's IP address before it sends the caller's token or a body. A member that fails this check counts as unreachable. The first failure is reported on stderr.
- Every member needs a certificate that the authority issued, with its IP address as subject alternative name. The self-signed certificate above is an authority itself, and the router refuses it as a member's certificate. It can issue one. Give that a different subject, because some clients take a certificate with equal subject and issuer for self-signed:

  ```sh
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN=member \
    -keyout member.key -out member.csr
  echo 'subjectAltName=IP:127.0.0.1' > member.ext
  openssl x509 -req -in member.csr -CA server.crt -CAkey server.key -CAcreateserial \
    -days 30 -extfile member.ext -out member.crt
  chmod 600 member.key
  ```

- All members are on loopback, so this name does not tell one member from another.
- The [copy tool](shards.md#change-the-number-of-shards) speaks plain HTTP and refuses a route file with `tls-ca`.

## What is checked

- Both options or neither. A missing or unreadable file, a file without a certificate, a key in place of a certificate and a key that belongs to another certificate stop the start before anything listens.
- TLS 1.3 and 1.2 with the rustls defaults and the ring provider. The ring provider offers no post-quantum key exchange. Client certificates are not requested.
- Each handshake runs on its own with a deadline of 10 seconds, and at most 256 are pending. A client that never completes one does not hold up others. Plain HTTP on the HTTPS port gets no HTTP answer.
- With an auth file the dashboard keeps working: a browser origin must use `https://` and the same host and port. An `http://` origin is refused.

## Limits

- The listener stays on loopback. Exposure to a network remains disabled until the remaining security work in the [plan](plan.md) is done.
- Not available with `--failover`. Traffic between members of a write group has [its own setting](cluster.md#encrypt-traffic-between-members). Replication feeds and restore are files and are unaffected.
- The certificate is read once at start. To replace it, restart the server.
- Reading the key file follows normal file permissions. Keep it private.

## Evidence

`server/tests/tls.rs` serves the API through the HTTPS listener, keeps answering while one client never starts a handshake and another sends plain HTTP, refuses a client that does not trust the certificate and checks seven refused file combinations. `node benchmarks/tls.mjs target/debug/rustsearch` starts the binary with fresh certificates and tokens. It checks ten refused starts, authenticated writes and searches over HTTPS, both origins, an untrusted certificate, plain HTTP and a restart over the same data. It also starts two shards and a router over HTTPS and checks where documents land. A router that trusts another authority, and one with a recording impostor in place of a member, answer 503, and the impostor receives neither the token nor a request. Two deliberate defects each made a check fail: an `http://` origin accepted under TLS and handshakes run inside the accept loop.
