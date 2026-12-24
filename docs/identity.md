# Accept tokens of an identity provider

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, a server can accept JSON Web Tokens issued by an external identity provider next to, or instead of, the tokens of an [auth file](../README.md#control-local-access). RustSearch checks each token against public keys in a local file. It never contacts the provider.

```sh
rustsearch --data ./data --identity-file /path/to/identity.json [--auth-file /path/to/tokens]
```

The file must be a private regular file with mode `0600`, like the auth file:

```json
{
  "issuer": "https://login.example.org/tenant",
  "audience": "rustsearch",
  "claim": "groups",
  "keys": [
    {"kty": "EC", "crv": "P-256", "kid": "2026-12", "x": "...", "y": "..."},
    {"kty": "RSA", "kid": "rsa-1", "n": "...", "e": "AQAB"}
  ],
  "roles": {
    "support-readers": "read:tickets",
    "support-editors": "read:tickets write:tickets",
    "search-operators": "admin"
  }
}
```

- `keys` holds 1 to 16 public keys in JWK form with unique `kid`: P-256 keys for ES256 and RSA keys of 2048 to 8192 bits for RS256. Copy them from the provider's published key set. A key with private members, `use` other than `sig` or an `alg` that does not match is refused.
- `claim` names the token claim with group names, `groups` by default. It may hold an array of strings or one string.
- `roles` maps 1 to 64 group names to `admin`, `monitor` or a list of `read:INDEX` and `write:INDEX` grants. Filter and single-document grants are only available in the auth file.

Clients send the token as `Authorization: Bearer <token>`.

## What a token must satisfy

- Three base64url parts without padding, at most 8 KiB. The header names `alg` `ES256` or `RS256` and a `kid` from the file. `none`, HMAC algorithms, an `alg` that does not fit the key, `crit`, and keys or key links inside the token are refused. `typ` may be absent, `JWT` or `at+jwt`.
- A valid signature, `iss` equal to `issuer`, `aud` equal to or containing `audience`, a numeric `exp` and a nonempty `sub`. `exp` and `nbf` allow 60 seconds of clock difference.
- Anything else returns HTTP 401. A valid token whose groups map to no grant returns HTTP 403. Groups that map to `monitor` together with index grants are ambiguous and also return 403. Grants of several groups add up, and `admin` covers everything.

The [audit trail](audit-trail.md) names such a caller `idp:` followed by the matched groups, for example `idp:support-readers`. It never records the subject or the token. A [point in time](pit.md) or scroll opened with a provider token belongs to its issuer and subject: a later token of the same person can continue it, a token of another person gets 404.

## Limits

- Keys are read once at start. When the provider rotates its keys, write the new key set to the file and restart. Tokens are not revoked before they expire.
- No discovery document, key download, token introspection or refresh. No encrypted tokens.
- Not tested with a real identity provider. The tests create their own keys and tokens in the standard format.
- A router takes no identity file. Members of a write group check tokens like any server.

## Evidence

`server/tests/identity.rs` checks the mapped grants, 23 invalid tokens, clock tolerance and 15 refused identity files. `node benchmarks/identity.mjs target/debug/rustsearch` starts the binary with an ES256 and an RS256 key created by Node.js. It checks reads and writes per group, 4 refused starts, 10 invalid tokens, PIT ownership per subject and the audit trail. A deliberate defect that skipped the RS256 signature made the probe fail.
