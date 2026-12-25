# Search with a template (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

A template is a search body with named places for values. An application sends only the values. The server fills them in and runs the result as an ordinary search.

## Example

Use a disposable local instance without authentication and an index with a text field `subject` and a keyword field `team`.

```sh
base=http://127.0.0.1:19264
curl -fsS -X PUT "$base/_scripts/find-tickets" -H 'Content-Type: application/json' -d '{
  "script": {"lang": "mustache", "source":
    "{\"size\":{{size}}{{^size}}10{{/size}},\"query\":{\"bool\":{\"must\":{\"match\":{\"subject\":\"{{words}}\"}}{{#teams}},\"filter\":{\"terms\":{\"team\":{{#toJson}}teams{{/toJson}}}}{{/teams}}}}}"}
}'
curl -fsS -X POST "$base/_render/template/find-tickets" -H 'Content-Type: application/json' \
  -d '{"params": {"words": "printer", "size": 5}}'
curl -fsS -X POST "$base/tickets/_search/template" -H 'Content-Type: application/json' \
  -d '{"id": "find-tickets", "params": {"words": "printer", "size": 5}}'
```

The second request shows the search without running it.

## Routes

| Request | Body | Grant |
| --- | --- | --- |
| GET or POST `/{index}/_search/template` | `source` or `id`, and `params` | `read:{index}` |
| GET or POST `/{index}/_msearch/template` | NDJSON pairs of a header and such a request | `read:{index}` |
| GET or POST `/_msearch/template` | The same with an index in every header | admin |
| GET or POST `/_render/template` and `/_render/template/{id}` | `source` or `id`, and `params` | admin |
| GET, PUT, POST and DELETE `/_scripts/{id}` | `{"script":{"lang":"mustache","source":...}}` | admin |

URL options, time limits, grants and limits are those of [the search](search-forms.md) or [multi-search](global-msearch.md) itself. Tokens with a filter, view or edit grant get 403. A read token can run every stored template on its own index by name, but cannot read or change the definition.

## Tags

| Tag | Result |
| --- | --- |
| `{{name}}`, `{{a.b}}`, `{{list.0}}` | The value. Text is escaped for use inside a JSON string. Write the quotes in the template. |
| `{{#toJson}}name{{/toJson}}` | The value as JSON, also for a list or an object. |
| `{{#join}}name{{/join}}` | The items of a list with commas between them. |
| `{{#name}}...{{/name}}` | The part once for a value, or once per item of a list. `{{.}}` is the item, and a field of the item comes before a parameter with the same name. |
| `{{^name}}...{{/name}}` | The part when the value is missing, null, false, empty text or an empty list. Use it for defaults. |
| `{{! text }}` | Nothing. |

- A missing parameter becomes empty text. A `term` on empty text finds nothing, so give a default or leave the clause out with a section.
- Any other tag returns 400: unescaped values, partials, other delimiters, `join` with a delimiter and `url`. So does `{{name}}` on a list or an object.
- A source is text or an object. In an object every tag sits inside a string. Use text when a number or a list must be filled in.
- The result must be one JSON object that the search route accepts.

## Security

A text value cannot end the JSON string around it, so quotes in user input stay text. This holds only for tags between quotes. Never build the source from user input: put that in `params`. A template is not an access policy. A caller with a read grant can also send any other search.

## Limits

- 16 KiB per source, 64 KiB per request, 1 MiB per rendered search and per rendered batch, 16 nested sections and 100,000 rendering steps.
- 64 stored templates in the local file `.search-templates.json`. They survive a restart. Damaged definitions stop the start. Snapshots do not contain them. Followers and members of a [write group](cluster.md) refuse to store them, and a [shard router](shards.md) does not take templates.
- Only `mustache`. No Painless or other scripts, no context in the path and no search over all indexes through `/_search/template`.
- In a multi-search one faulty or unknown template refuses the whole batch before anything runs.

## Check

`node benchmarks/search-template.mjs PORT` runs six searches as a stored template, an inline template, a rendered body and in both multi-search routes, and compares the document IDs with a list made by hand. It also compares 12 renderings. It creates and removes one random index and one random template. It passed on RustSearch and OpenSearch 3.9.0 on 25 December 2026.
