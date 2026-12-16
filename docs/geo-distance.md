# Filter locations by radius

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, find shops within two kilometers of a point. Use a separate
top-level `keyword` mapping for coordinates. An OpenSearch source using
`geo_point` must be remapped and reindexed. Convert objects and arrays of
numbers to latitude-first strings before importing. A GeoJSON position
normally lists longitude first.

```http
PUT /shops
Content-Type: application/json

{"mappings":{"properties":{"location":{"type":"keyword"},"brand":{"type":"keyword"}}}}
```

```http
PUT /shops/_doc/1
Content-Type: application/json

{"brand":"demo","location":"52.37,4.90"}
```

```http
POST /shops/_search
Content-Type: application/json

{
  "query": {
    "bool": {
      "filter": [
        {"term": {"brand": "demo"}},
        {"geo_distance": {"distance": "2km", "location": {"lat": 52.37, "lon": 4.9}}}
      ]
    }
  }
}
```

Use one radius at the top level of `query` or in its `bool.filter`.
The filter selects matches before paging and aggregation. It adds no
relevance score. Use an ordinary supported sort for stable display.
Distance sorting, returned distances and spatial indexes are outside
this implementation.

## Coordinates and boundaries

- Supply a positive decimal distance with digits on both sides of any
  decimal point. Append `m` or `km` without spaces. The entire value
  is at most 32 bytes and the radius cannot exceed 20,016,000 meters.
- Supply numeric center coordinates. Latitude ranges from -90 to 90 and
  longitude from -180 to 180, inclusive. The stored field uses the same
  ranges. Use one string or several strings. Any point inside the radius
  matches the document once. Missing and null values contribute no point.
- The spherical haversine calculation uses radius 6,371,008.7714 meters.
  The computed distance must be less than or equal to the requested radius.
  Floating-point rounding and coordinate storage can change answers on the
  boundary. This calculation does not account for altitude or road distance.
- Keyword writes do not validate geography. Validate before ingest. One
  malformed live value can cause HTTP 400 even outside other query filters.
  A direct keyword field is required. A virtual `.keyword` subfield will
  not work.

## Work limits

Budget per physical index for 100,000 document slots including deleted
slots, 100,000 live coordinate values, 64 bytes per value, 4 MiB total
coordinate bytes and 4,096 distinct matching strings. Narrowing another
clause or reducing page size does not reduce the coordinate scan.
Over-budget queries fail without partial results.

Run `node benchmarks/geo-distance.mjs PORT SECOND_PORT` on disposable
loopback engines. The test maps the same strings as RustSearch keywords
and OpenSearch geo_points. It compares expected IDs and counts across
the antimeridian, near the pole and in city searches. Fixtures leave a
margin around radius boundaries.
