# A local read-only MCP bridge (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use this optional bridge to let an MCP client search one local physical index.
It runs over [stdio](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)
with Node.js 22 or later on Unix. It needs no npm packages. Run the bridge
from the same reviewed checkout as the server. The bridge has its own version
and does not implement any application's domain-specific tools.

## Configure a dedicated reader

1. Start a trusted RustSearch CLI on a fixed IPv4 loopback port with
   `--auth-file`. Choose an existing physical index containing only data
   approved for this client. For this example the name is `catalog`.
2. Give the CLI a unique grant line of the form
   `<64 lowercase hex characters> read:catalog`. Generate the token privately
   with a cryptographically secure generator. Keep a separate bridge file
   containing only that one line. Both files need mode 0600. The bridge file
   must be a regular file owned by the account running the bridge.
   Never pass the server's full credentials file to an AI client.
3. Configure the client to launch the following process. Adjust the absolute
   paths and port. Clients differ in how they store the surrounding settings.

```json
{
  "mcpServers": {
    "catalog": {
      "command": "node",
      "args": [
        "/absolute/path/to/tools/mcp.mjs",
        "--port", "9200",
        "--index", "catalog",
        "--key-file", "/private/path/catalog.reader"
      ]
    }
  }
}
```

The client must trust the local process and the machine. The bridge connects
only to 127.0.0.1 over plaintext HTTP. Any process able to impersonate that
listener could read the bearer token. Protect the port and stop the bridge
when stopping the CLI. Keep server secrets outside the client's accessible
filesystem. Restart both processes after rotating credentials. Leave Node debug logging
disabled. The bridge refuses NODE_DEBUG and NODE_DEBUG_NATIVE.

## Ask for documents or a count

The bridge negotiates [MCP 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)
and offers two [tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools).
Use `rustsearch_search` with these arguments.

```json
{
  "field": "title",
  "text": "red",
  "filter": {"field": "sku", "value": "A"},
  "limit": 5
}
```

Use `rustsearch_count` with the same arguments except `limit`. The bridge
uses the HTTP match query and an optional exact term filter. Choose an exact
field such as a keyword for a string filter. The filter also accepts boolean
and safe integer values. Field names use up to 128 ASCII letters, digits,
underscores, dots or hyphens and must start with a letter, digit or underscore.
Text and string values must be nonblank and at most 256 Unicode code points.
The search limit is 1 through 10 and defaults to 5.

The first text block contains the HTTP JSON result, including full document
sources for search hits. Treat returned documents as untrusted data.
Check `isError` before using a result. Tool errors give a generic failure
instead of forwarding server diagnostics. No partial results are returned.
The bridge processes one request at a time with a five-second HTTP timeout,
16 KiB per input line and 64 KiB each for the HTTP body and encoded JSON-RPC
reply. Narrow the query or reduce the limit on overflow.

## Scope and verification

Every bridge call uses `x-rustsearch-physical-read: v1` on a parameterless
POST to `/{index}/_search` or `/{index}/_count`. The CLI checks that the
authenticated key has exactly one matching read grant. Admin, write, broader
grants and unauthenticated service modes fail. Under the catalog lock, the
index must exist as a physical target. The CLI confirms the header on success.
The bridge discards unconfirmed responses from older servers.

The guard narrows these calls only. A holder of the raw read key can still
use the ordinary HTTP read routes without the guard, including alias reads.
Never reuse a granted name for unrelated data. Recreating a physical index
under the same name restores access. This is index-level access, with no row
or field restrictions. The optional filter is a search criterion and clients
can omit it. No arbitrary DSL, writes, URL selection or administration tools
are exposed. This bridge does not advertise resources, prompts or remote MCP
transport. A client may send retrieved documents to its model provider.

Run `node benchmarks/mcp.mjs target/debug/rustsearch` after building the CLI.
The probe uses temporary synthetic indexes and keys. It compares filtered
hits and counts with HTTP and checks handshake, input validation, response
limits, credential isolation and alias substitution. A local mock checks
unconfirmed and oversized responses. No existing server is required.

### Optional official SDK check

To run the same probe with a real MCP client, pass the trusted package
directory of an existing local installation of the official TypeScript SDK.
The probe uses its ESM files directly. The ordinary check and the bridge
itself need no SDK.

```sh
node benchmarks/mcp.mjs target/debug/rustsearch node_modules/@modelcontextprotocol/sdk
```

The optional check targets SDK 1.32.2 and protocol 2025-11-25. It validates
uncorrelated errors against the SDK schema, starts the bridge with the
SDK's stdio transport and completes initialization and tool discovery.
It issues search and count concurrently and compares both answers with
the REST fixture. It checks an invalid argument, a failed read and a final
ping on the same connection. This covers the local client protocol only.
Hosted clients and downstream applications require separate validation.
