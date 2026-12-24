# Serve HTTPS with a local certificate

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, a standalone server can serve HTTPS instead of plain HTTP. Pass a PEM certificate chain and its private key together.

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

## What is checked

- Both options or neither. A missing or unreadable file, a file without a certificate, a key in place of a certificate and a key that belongs to another certificate stop the start before anything listens.
- TLS 1.3 and 1.2 with the rustls defaults and the ring provider. The ring provider offers no post-quantum key exchange. Client certificates are not requested.
- Each handshake runs on its own with a deadline of 10 seconds, and at most 256 are pending. A client that never completes one does not hold up others. Plain HTTP on the HTTPS port gets no HTTP answer.
- With an auth file the dashboard keeps working: a browser origin must use `https://` and the same host and port. An `http://` origin is refused.

## Limits

- The listener stays on loopback. Exposure to a network remains disabled until the remaining security work in the [plan](plan.md) is done.
- Not available with `--route`, `--cluster` or `--failover`. Members, routers and the failover pair talk plain HTTP to each other. Replication feeds and restore are files and are unaffected.
- The certificate is read once at start. To replace it, restart the server.
- Reading the key file follows normal file permissions. Keep it private.

## Evidence

`server/tests/tls.rs` serves the API through the HTTPS listener, keeps answering while one client never starts a handshake and another sends plain HTTP, refuses a client that does not trust the certificate and checks seven refused file combinations. `node benchmarks/tls.mjs target/debug/rustsearch` starts the binary with fresh certificates and tokens. It checks eight refused starts, authenticated writes and searches over HTTPS, both origins, an untrusted certificate, plain HTTP and a restart over the same data. Two deliberate defects each made a check fail: an `http://` origin accepted under TLS and handshakes run inside the accept loop.
