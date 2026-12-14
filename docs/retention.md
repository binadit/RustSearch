# Retire one sealed stream generation

RustSearch is designed as an alternative to OpenSearch for local full-text search.

This local extension is for a standalone Unix catalog on a private
filesystem that supports atomic rename and durable directory sync. It
requires admin privileges when authentication is configured. Keep a
stopped backup of the complete catalog and retain the original events.
Only use a trusted server clock.

The operator picks an age for each request. There is no scheduler,
automatic expiry, disk reclamation or secure erase. Only the oldest
sealed generation can move offline. The active generation always stays
online. Before applying changes, pause producers and coordinate with
readers that need a stable result set.

## Preview

Send `POST /_rustsearch/streams/events/retention` without URL options.
Replace `events` with one exact logical name. The JSON body limit is
1 KiB. A preview is the default.

```json
{"keep_for_days":30}
```

Use a whole number from 1 to 3650. Each day is 86,400 seconds. The
response reports `dry_run`, `keep_for_days`, `action`, `active_uuid`,
`candidate_uuid`, `sealed_at` and `eligible_at`. Times are UTC Unix
seconds, or null until known. The candidate UUID is null if there
is no sealed generation.

| Action | Meaning |
| --- | --- |
| `none` | No sealed generation is present. |
| `initialize` | Start the clock for all previously sealed generations. |
| `wait` | The oldest sealed generation has not reached the requested age. |
| `quarantine` | One sealed generation is eligible to move offline. |

A preview does not start the clock. The first explicit initialization
upgrades the existing stream to manifest format 3. Older builds cannot
open this catalog. Previously sealed generations are dated from this
activation, regardless of event timestamps or file dates. Future
rollovers record the sealing time. The server rounds the start up to
a whole second. The selected age is an operator input on each call,
not a permanently enforced minimum.

## Apply one action

For `initialize` or `quarantine`, repeat the POST with the following
headers. Replace the quoted value with the preview's `active_uuid`.

```http
If-Match: "11111111111111111111111111111111"
X-RustSearch-Stream-Retention: true
Content-Type: application/json
```

Use the exact action and candidate UUID from the preview. For example,
to initialize the clock, send

```json
{"keep_for_days":30,"dry_run":false,"action":"initialize","candidate_uuid":"22222222222222222222222222222222"}
```

To quarantine an eligible generation later, obtain a fresh preview and
use `"action":"quarantine"` with its two UUIDs. A successful response
describes the action just performed. Preview again for the next state.
HTTP 412 means the identity or action changed. Never replace UUIDs on
a blind retry. HTTP 429 can occur if another reader still holds the
generation. Retry the preview once that reader finishes.

## Storage and recovery

The first generation can move offline without renaming the original
stream root. The remaining generation numbers never change. The next
rollover increments the highest issued number. Only online backings
count toward the 16-generation and 32-index limits. The stream retains
its [rolled search and deletion restrictions](streams.md) even when one
backing remains.

Catalog mutations serialize while active reads and writes drain. The
server reserves the stream name, closes the selected writer and creates
an exclusive directory named `.retired-generation-<uuid>-<transaction>`
beside the stream root. A receipt records the stream and backing identities.
After syncing the intent and committing the replacement manifest, the
server moves the selected backing to the directory's `payload` and syncs
both locations. Quarantined data consumes disk space outside active
statistics. Preserve receipts and payloads together.

A failed sync or lost reply can leave an uncertain outcome. Stop writes
and restart on the same filesystem. Before the manifest commit the old
generation remains online. After commit, recovery completes or verifies
the move. A receipt without a payload can remain after an interrupted
attempt. Missing or conflicting recovery evidence blocks startup. Never
merge catalogs, delete journals or restore an older backup into a live
directory. Reconcile all retired UUIDs before serving a restored catalog.
