# Assess an exported migration inventory offline

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `node tools/assess.mjs inventory.json` with a stable, operator-owned
local file on Linux or macOS. Run `node benchmarks/assess.mjs` to test with
synthetic metadata only. The tool uses Node's standard library. It opens
one input for reading and sends a JSON report to stdout. It has no client,
credentials, script engine, database connection or import step.

## Input

Wrap the physical index entries of a saved Get Index response under
`indices`. A saved Get Mapping response also works, with settings unknown.
Remove unrelated metadata before running. Never include documents, tokens
or passwords. Treat an export containing scripts as confidential. Replacing
script bodies with a nonempty placeholder gives the same report.

```json
{
  "indices": {
    "sample": {
      "mappings": {
        "properties": {
          "title": {"type": "text", "analyzer": "standard"},
          "code": {"type": "keyword"}
        }
      },
      "settings": {"index": {"number_of_shards": "2"}}
    }
  },
  "scripts": [{"lang": "painless", "source": "redacted"}],
  "plugins": [{"name": "example"}]
}
```

- Supply 1 to 128 index objects. Each optional `mappings`, `settings` or
  `aliases` section must be an object. Use plain mapping properties.
- Optional `scripts` accepts up to 1,024 objects with nonempty string
  `lang` and `source`, directly or inside `script`. Optional `plugins`
  accepts up to 1,024 objects with a nonempty string `name`. Count each
  supplied entry, including repeats across nodes. Other script and plugin
  attributes are ignored. Only supply empty arrays for confirmed empty lists.
- Use one nonempty regular UTF-8 JSON file of at most 1 MiB, with up to 48
  nested containers and 32,768 object members in total. Duplicate keys,
  including escaped equivalents, are rejected. Keep the parent directory
  trusted. A final symlink is rejected. Size and timestamps are checked
  during reading, which cannot guarantee a consistent concurrent snapshot.

## Intermediate report v1

The example produces this report, formatted here for readability.

```json
{
  "format": "rustsearch-assessment-v1",
  "extra_sections": 0,
  "scripts": {"count": 1, "painless": 1, "other": 0},
  "plugins": {"count": 1},
  "indices": [{
    "position": 1,
    "fields": 2,
    "types": {"text": 1, "keyword": 1},
    "analyzers": {"other": 1},
    "settings": {"analysis": 0, "topology": 1, "generated": 0, "other": 0},
    "unsupported": {"analyzer": 1},
    "review": {"text_analysis": 1}
  }]
}
```

All counts are nonnegative integers. Missing counters within an assessed
group mean zero. Absent scripts, plugins and settings become `null`.
Missing mappings give `fields: null` and empty type and analyzer counters.
A supplied mapping without properties also reports `empty_mapping`.
Do not infer absence from unknown sections. `extra_sections` counts
additional top-level keys. A report contains only fixed labels, counts
and one-based index positions in JavaScript object enumeration order.
Canonical integer keys precede other names in ascending numeric order.
Keep the original file privately for lookup. Export names, script bodies,
analyzer configuration, source values and file paths are never included.

| Counter | Interpretation and next step |
| --- | --- |
| `fields`, `types` | Count declared fields, including nested parents and recognized text keyword subfields. Object containers count in types only. Unknown field types count as other. An unsupported definition can hide descendants. |
| `analyzers` | Default text analysis, native RustSearch profiles or other explicit leaf analyzers. Compare tokens for all text. Custom analysis definitions need separate review even when the profile name matches. |
| `settings` | Count analysis keys, shard or replica topology, generated metadata and other keys. Nested index settings count one key per block. Flat analysis settings count per supplied key. Translate settings separately. |
| `unsupported` | Counts of detected structural problems. Check mapping and field options, type, analyzer, multi-field shape, path names and collisions, nested children, vectors and limits. Several findings can apply to one field. |
| `review` | Inspect text, date, vector and nested semantics, aliases and other metadata. Review every script and plugin. The tool never assumes a script can be translated to a [checked increment](increment.md). |

The structural pass checks up to 256 mapped fields, 128 UTF-8 bytes and
16 parts per field path, 16 direct nested children across all paths and
four top-level vectors of 1 through 2,048 dimensions. These are target
limits. The inventory can report larger definitions. It recognizes the
text analyzer names `rs_fold_v1`, `rs_nl_stem_v1` and `rs_en_stem_v1`.
Input number parsing uses JavaScript precision. Use the actual target
mapping validator before importing. An empty findings object cannot
establish compatibility, plugin equivalence or query behavior.

Exit 0 means the inventory was assessed, including any findings. Output
is one newline-terminated JSON object up to 256 KiB. Invalid input or a
limit violation returns exit 1, a fixed diagnostic and no partial report.
Keep stdout separate from the input file. Before migrating, independently
check document counts, content hashes, deletions, rights and concurrent
changes. This inventory contains no evidence about those properties.

For a scoped source, use the [HTTPS assessment](assess-https.md) to check one index without writing raw metadata to disk.

## Review settings before reproducing a workload

On main, the existing `settings.other` total also has review flags for
selected source keys. Inspect the original values privately. A flag
indicates a key was present, even when its value is false or disabled.

| Entry in `review` | Keys after removing one optional index prefix | Check on the target |
| --- | --- | --- |
| `plugin_settings` | `plugins` or `opendistro` | Identify the extension, version, settings owner and required grants. |
| `ingest_pipeline` | `default_pipeline`, `final_pipeline` | Compare transformed writes and failure handling. |
| `search_pipeline` | `search.default_pipeline` or a nested `search` object with `default_pipeline` | Compare filtered counts with an authorized reader. |
| `vector_settings` | `knn` | Check vector dimensions, similarity and recall. |
| `access_blocks` | `blocks` | Recheck read and write restrictions independently of credentials. |

Plugin, vector and block prefixes also match dotted descendants. One
nested block counts once, while flat keys count individually. These are
review hints, not effective configuration or permission decisions. The
inventory does not fetch cluster settings, expand defaults or apply
settings. Missing or forbidden settings remain unknown. The offline and
scoped HTTPS fixtures use synthetic values and verify redaction.
