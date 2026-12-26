// Compare terms with metrics or an order, and numeric ranges, with buckets
// computed here from the same rows. With a second port the same checks run
// against a disposable OpenSearch. Creates and removes one uniquely named
// index per server.
import assert from 'node:assert/strict';
import {randomBytes} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok((ports.length === 1 || ports.length === 2) && ports.every(port => /^[1-9]\d{0,4}$/.test(port)),
  'Usage: node benchmarks/bucket-metrics.mjs PORT [OPENSEARCH_PORT]');
const index = `bucket-metrics-${randomBytes(6).toString('hex')}`;
const brands = ['Acme', 'Borg', 'acme', 'Delta', 'Echo', 'Foxtrot', 'Golf'];
const rows = Array.from({length: 700}, (_, n) => ({
  id: `d${n}`,
  // Some rows have no brand and some have several, with a repeated one.
  brand: n % 11 === 0 ? null : n % 13 === 0 ? [brands[n % 7], brands[n % 5], brands[n % 7]] : brands[(n * n) % 7],
  // Golf never has a price. A price can occur twice in one row.
  price: (n * n) % 7 === 6 || n % 17 === 0 ? null : n % 19 === 0 ? [n % 90, n % 90, 200] : (n * 37) % 250 - 20,
  rating: n % 6 === 0 ? null : (n % 41) / 4,
  live: n % 3 !== 0,
  at: n % 23 === 0 ? null : new Date(Date.UTC(2026, (n * 5) % 9 + (n % 9 === 4 ? 3 : 0), 1 + n % 28, n % 24)).toISOString()
}));
const list = value => value === null ? [] : [value].flat();
const near = (a, b, label) => {
  if (typeof b === 'number' && typeof a === 'number') assert.ok(Math.abs(a - b) <= 1e-9 * Math.max(1, Math.abs(b)), `${label}: ${a} is not ${b}`);
  else if (b !== null && typeof b === 'object') { assert.deepEqual(Object.keys(a).sort(), Object.keys(b).sort(), label); for (const key of Object.keys(b)) near(a[key], b[key], `${label}.${key}`); }
  else assert.equal(a, b, label);
};
// Every metric of a set of rows.
function measure(docs, metrics = {}) {
  return Object.fromEntries(Object.entries(metrics).map(([name, spec]) => {
    const [kind] = Object.keys(spec), values = docs.flatMap(row => list(row[spec[kind].field]));
    const sum = values.reduce((a, b) => a + b, 0), count = values.length;
    const all = {count, sum, min: count ? Math.min(...values) : null, max: count ? Math.max(...values) : null, avg: count ? sum / count : null};
    if (kind === 'cardinality') return [name, {value: new Set(values).size}];
    return [name, kind === 'stats' ? all : {value: all[kind === 'value_count' ? 'count' : kind]}];
  }));
}
const text = (a, b) => a < b ? -1 : a > b ? 1 : 0;
function terms(docs, field, metrics, order = {_count: 'desc'}, size = 10) {
  const keys = [...new Set(docs.flatMap(row => list(row[field])))];
  const all = keys.map(key => {
    const own = docs.filter(row => list(row[field]).includes(key));
    return {key, doc_count: own.length, ...measure(own, metrics)};
  });
  const [path] = Object.keys(order), sign = order[path] === 'desc' ? -1 : 1;
  const value = row => path === '_count' ? row.doc_count : path.includes('.') ? row[path.split('.')[0]][path.split('.')[1]] : row[path].value;
  all.sort((a, b) => {
    if (path === '_key') return sign * text(a.key, b.key);
    const [x, y] = [value(a), value(b)];
    return (x === null) - (y === null) || (x === null ? 0 : sign * (x - y)) || text(a.key, b.key);
  });
  return {buckets: all.slice(0, size), sum_other_doc_count: all.slice(size).reduce((sum, row) => sum + row.doc_count, 0)};
}
const label = value => value === undefined ? '*' : Number.isInteger(value) ? `${value}.0` : String(value);
function ranges(docs, field, wanted, metrics) {
  const low = range => range.from ?? -Infinity, high = range => range.to ?? Infinity;
  return {buckets: [...wanted].sort((a, b) => low(a) - low(b) || high(a) - high(b) || 0).map(range => {
    const own = docs.filter(row => list(row[field]).some(value => value >= low(range) && value < high(range)));
    const {key = `${label(range.from)}-${label(range.to)}`, ...bounds} = range;
    return {key, ...bounds, doc_count: own.length, ...measure(own, metrics)};
  })};
}
// Periods of one date field, whose keys and bounds are shown in UTC.
function periods(docs, field, wanted, metrics) {
  const time = value => value === undefined ? undefined : Date.parse(value);
  const shown = value => value === undefined ? '*' : new Date(value).toISOString();
  const numbers = wanted.map(({key, from, to}) => ({
    key: key ?? `${shown(from)}-${shown(to)}`,
    ...(from === undefined ? {} : {from: time(from)}), ...(to === undefined ? {} : {to: time(to)})
  }));
  const times = docs.map(row => ({...row, [field]: list(row[field]).map(time)}));
  return {buckets: ranges(times, field, numbers, metrics).buckets.map(row => ({
    ...row, ...(row.from === undefined ? {} : {from_as_string: shown(row.from)}), ...(row.to === undefined ? {} : {to_as_string: shown(row.to)})
  }))};
}
// Steps from the first to the last, also the empty ones between them.
function steps(docs, field, bin, bucket, least, metrics) {
  const bins = docs.map(row => list(row[field]).map(bin)), all = bins.flat();
  if (!all.length) return {buckets: []};
  const [first, last] = [Math.min(...all), Math.max(...all)];
  return {buckets: Array.from({length: last - first + 1}, (_, n) => first + n).map(step => {
    const own = docs.filter((_, n) => bins[n].includes(step));
    return {...bucket(step), doc_count: own.length, ...measure(own, metrics)};
  }).filter(row => row.doc_count >= least)};
}
const month = value => new Date(value).getUTCMonth();
const start = n => { const at = Date.UTC(2026, n, 1); return {key: at, key_as_string: new Date(at).toISOString()}; };
const metrics = {
  mean: {avg: {field: 'price'}}, low: {min: {field: 'price'}}, high: {max: {field: 'price'}}, total: {sum: {field: 'price'}},
  prices: {value_count: {field: 'price'}}, all: {stats: {field: 'rating'}},
  brands: {cardinality: {field: 'brand'}}, amounts: {cardinality: {field: 'price'}}
};
let compared = 0, refusals = 0;

async function check(port, own) {
  const send = async (method, path, body, type = 'application/json') => {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      ...(body === undefined ? {} : {body: typeof body === 'string' ? body : JSON.stringify(body), headers: {'content-type': type}})
    });
    return {status: response.status, body: await response.json().catch(() => null)};
  };
  const made = await send('PUT', `/${index}`, {mappings: {properties: {brand: {type: 'keyword'}, price: {type: 'long'}, rating: {type: 'double'}, live: {type: 'boolean'}, at: {type: 'date'}}}});
  assert.equal(made.status, 200, JSON.stringify(made.body));
  try {
    // Several requests, so that a bucket spans segments.
    for (let at = 0; at < rows.length; at += 100) {
      const load = rows.slice(at, at + 100).map(({id, ...row}) => `${JSON.stringify({index: {_id: id}})}\n${JSON.stringify(row)}\n`).join('');
      const loaded = await send('POST', `/${index}/_bulk?refresh=true`, load, 'application/x-ndjson');
      assert.deepEqual([loaded.status, loaded.body.errors], [200, false]);
    }
    const expect = async (query, agg, wanted) => {
      const reply = await send('POST', `/${index}/_search`, {size: 0, query, aggs: {x: agg}});
      const name = JSON.stringify(agg);
      assert.equal(reply.status, 200, `${name} ${JSON.stringify(reply.body)}`);
      const got = reply.body.aggregations.x;
      delete got.doc_count_error_upper_bound;
      near(got, wanted, name);
      compared++;
    };
    const live = {term: {live: true}}, all = {match_all: {}}, none = {term: {brand: 'absent'}};
    for (const [query, docs] of [[all, rows], [live, rows.filter(row => row.live)], [none, []]]) {
      await expect(query, {terms: {field: 'brand'}, aggs: metrics}, terms(docs, 'brand', metrics));
      for (const [path, size] of [['_count', 3], ['_key', 4], ['mean', 7], ['mean', 2], ['total', 3], ['prices', 2], ['amounts', 3], ['brands', 3], ['all.avg', 3], ['all.max', 4], ['all.count', 5]]) {
        for (const way of ['asc', 'desc']) {
          const order = {[path]: way};
          // OpenSearch ranks a minimum or maximum without values as infinite.
          await expect(query, {terms: {field: 'brand', size, order}, aggs: metrics}, terms(docs, 'brand', metrics, order, size));
        }
      }
      for (const order of [{_key: 'desc'}, {_count: 'asc'}]) await expect(query, {terms: {field: 'brand', size: 3, order}}, terms(docs, 'brand', {}, order, 3));
      const tied = {field: 'brand', size: 3, order: [{_count: 'desc'}, {_key: 'asc'}]};
      await expect(query, {terms: tied}, terms(docs, 'brand', {}, {_count: 'desc'}, 3));
      const bands = [{from: 50, to: 100}, {to: 50}, {from: 100}, {key: 'zero', from: 0, to: 0}, {from: 40, to: 60.5}, {from: 1000, to: 2000}, {key: 'below', to: 0}];
      await expect(query, {range: {field: 'price', ranges: bands}}, ranges(docs, 'price', bands, {}));
      await expect(query, {range: {field: 'price', ranges: bands}, aggs: metrics}, ranges(docs, 'price', bands, metrics));
      const stars = [{to: 2.5}, {from: 2.5, to: 7.25}, {from: 7.25}];
      await expect(query, {range: {field: 'rating', ranges: stars}, aggs: {mean: metrics.mean}}, ranges(docs, 'rating', stars, {mean: metrics.mean}));
      const quarters = [{from: '2026-04-01', to: '2026-07-01'}, {to: '2026-04-01'}, {key: 'late', from: '2026-07-01T02:00:00+02:00'}, {from: '2026-02-01T00:00:00.500Z', to: '2026-05-01'}, {from: '1900-01-01', to: '1900-01-01'}];
      await expect(query, {date_range: {field: 'at', ranges: quarters}}, periods(docs, 'at', quarters, {}));
      await expect(query, {date_range: {field: 'at', ranges: quarters}, aggs: metrics}, periods(docs, 'at', quarters, metrics));
      const models = {amounts: metrics.amounts};
      await expect(query, {terms: {field: 'brand'}, aggs: models}, terms(docs, 'brand', models));
      for (const field of ['brand', 'price']) await expect(query, {cardinality: {field}}, {value: new Set(docs.flatMap(row => list(row[field]))).size});
      const cheap = row => list(row.price).some(value => value < 40);
      const filters = {
        cheap: [{range: {price: {lt: 40}}}, cheap],
        acme: [{term: {brand: 'Acme'}}, row => list(row.brand).includes('Acme')],
        either: [{bool: {should: [{range: {price: {lt: 40}}}, {term: {live: true}}], must_not: [{terms: {brand: ['Borg', 'Echo']}}]}},
          row => (cheap(row) || row.live) && !list(row.brand).some(brand => ['Borg', 'Echo'].includes(brand))],
        day: [{range: {at: {gte: '2026-01-01T00:00:00Z'}}}, row => list(row.at).some(at => new Date(at) >= new Date('2026-01-01T00:00:00Z'))],
        id: [{term: {_id: rows[5].id}}, row => row.id === rows[5].id],
        moment: [{term: {at: rows.find(row => list(row.at).length).at}}, row => list(row.at).some(at => new Date(at).getTime() === new Date(list(rows.find(other => list(other.at).length).at)[0]).getTime())],
        never: [{term: {brand: 'absent'}}, () => false]
      };
      const bucket = accept => { const own = docs.filter(accept); return {doc_count: own.length, ...measure(own, metrics)}; };
      for (const [filter, accept] of Object.values(filters)) await expect(query, {filter, aggs: metrics}, bucket(accept));
      await expect(query, {filters: {filters: Object.fromEntries(Object.entries(filters).map(([name, [filter]]) => [name, filter]))}, aggs: metrics},
        {buckets: Object.fromEntries(Object.entries(filters).map(([name, [, accept]]) => [name, bucket(accept)]))});
      for (const field of ['brand', 'price', 'at']) await expect(query, {missing: {field}, aggs: metrics}, bucket(row => list(row[field]).length === 0));
      for (const least of [0, 1, 80]) {
        await expect(query, {histogram: {field: 'price', interval: 25, min_doc_count: least}, aggs: metrics},
          steps(docs, 'price', value => Math.floor(value / 25), n => ({key: n * 25}), least, metrics));
        await expect(query, {date_histogram: {field: 'at', calendar_interval: 'month', min_doc_count: least}, aggs: metrics},
          steps(docs, 'at', month, start, least, metrics));
      }
    }
    const summed = await send('POST', `/${index}/_search`, {size: 0, aggs: {
      m: {date_histogram: {field: 'at', calendar_interval: 'month'}, aggs: {mean: metrics.mean}}, s: {sum_bucket: {buckets_path: 'm>_count'}}
    }});
    assert.equal(summed.body.aggregations.s.value, rows.filter(row => row.at).length);
    const typed = await send('POST', `/${index}/_search?typed_keys=true`, {size: 0, aggs: {
      a: {terms: {field: 'brand', order: {mean: 'desc'}, size: 2}, aggs: {mean: metrics.mean}},
      b: {range: {field: 'price', ranges: [{to: 5}]}, aggs: {all: metrics.all}},
      c: {date_histogram: {field: 'at', calendar_interval: 'month'}, aggs: {total: metrics.total}},
      h: {date_range: {field: 'at', ranges: [{to: '2026-04-01'}]}},
      d: {missing: {field: 'brand'}}, e: {filters: {filters: {one: {match_all: {}}}}}, f: {filter: {match_all: {}}}, g: metrics.amounts
    }});
    assert.deepEqual(Object.keys(typed.body.aggregations).sort(), ['cardinality#g', 'date_histogram#c', 'date_range#h', 'filter#f', 'filters#e', 'missing#d', 'range#b', 'sterms#a']);
    assert.deepEqual(typed.body.aggregations['sterms#a'].buckets.map(row => row['avg#mean'].value),
      terms(rows, 'brand', {mean: metrics.mean}, {mean: 'desc'}, 2).buckets.map(row => row.mean.value));
    assert.ok(typed.body.aggregations['range#b'].buckets[0]['stats#all'].count > 0);

    const refused = [
      {terms: {field: 'brand', order: {absent: 'asc'}}},
      {terms: {field: 'brand', order: {_count: 'up'}}},
      {terms: {field: 'brand', size: 0, order: {_key: 'asc'}}},
      {range: {field: 'price'}},
      {range: {field: 'brand', ranges: [{to: 5}]}}
    ];
    if (own) refused.push(
      {histogram: {field: 'price', interval: 25}, aggs: {mean: metrics.mean, run: {cumulative_sum: {buckets_path: '_count'}}}},
      {date_histogram: {field: 'at', calendar_interval: 'month'}, aggs: {key_as_string: metrics.mean}},
      {date_histogram: {field: 'at', calendar_interval: 'month'}, aggs: {deeper: {terms: {field: 'brand'}}}},
      {terms: {field: 'brand', order: {all: 'asc'}}, aggs: metrics},
      {terms: {field: 'brand', order: {'all.sum_of_squares': 'asc'}}, aggs: metrics},
      {terms: {field: 'brand', order: {'mean.value': 'asc'}}, aggs: metrics},
      {terms: {field: 'brand', order: [{_count: 'desc'}, {mean: 'asc'}]}, aggs: metrics},
      {terms: {field: 'brand', order: []}},
      {terms: {field: 'brand', order: {_key: 'asc', _count: 'asc'}}},
      {terms: {field: 'brand', order: {_key: 'asc'}, size: 10001}},
      {terms: {field: 'price', order: {_key: 'asc'}}},
      {terms: {field: 'absent', order: {_key: 'asc'}}},
      {terms: {field: 'brand', min_doc_count: 2}, aggs: metrics},
      {terms: {field: 'brand'}, aggs: {doc_count: metrics.mean}},
      {terms: {field: 'brand'}, aggs: {key: metrics.mean}},
      {cardinality: {field: 'rating'}},
      {cardinality: {field: 'live'}},
      {cardinality: {field: 'brand', precision_threshold: 100}},
      {missing: {field: 'absent'}},
      {filters: {filters: [{match_all: {}}]}},
      {filters: {filters: {}}},
      {filters: {filters: {a: {match_all: {}}}, other_bucket: true}},
      {filters: {filters: Object.fromEntries(Array.from({length: 17}, (_, n) => [`f${n}`, {match_all: {}}]))}},
      {filter: {prefix: {brand: {value: 'A'}}}},
      {filter: {geo_distance: {distance: '1km', brand: '1,1'}}},
      {filters: {filters: Object.fromEntries(Array.from({length: 3}, (_, n) => [`f${n}`, {bool: {filter: Array.from({length: 22}, () => ({match_all: {}}))}}]))}},
      {filter: {fuzzy: {brand: {value: 'Acmee', fuzziness: 1}}}},
      {filter: {match_all: {}}, missing: {field: 'brand'}},
      {terms: {field: 'brand'}, aggs: {deeper: {terms: {field: 'brand'}}}},
      {terms: {field: 'brand'}, aggs: {wrong: {avg: {field: 'brand'}}}},
      {terms: {field: 'brand'}, aggs: Object.fromEntries(Array.from({length: 17}, (_, n) => [`m${n}`, metrics.mean]))},
      {date_range: {field: 'price', ranges: [{to: '2026-01-01'}]}},
      {date_range: {field: 'at', ranges: [{to: 'now-1d'}]}},
      {date_range: {field: 'at', ranges: [{to: 1767225600000}]}},
      {date_range: {field: 'at', ranges: [{from: '2026-02-01', to: '2026-01-01'}]}},
      {date_range: {field: 'at', ranges: [{to: '2026-01-01T00:00:00.0005Z'}]}},
      {date_range: {field: 'at', ranges: [{to: '2026-01-01'}], format: 'yyyy'}},
      {date_range: {field: 'at', ranges: [{to: '2026-01-01'}]}, aggs: {from_as_string: metrics.mean}},
      {range: {field: 'at', ranges: [{to: 5}]}},
      {range: {field: 'price', ranges: []}},
      {range: {field: 'price', ranges: [{}]}},
      {range: {field: 'price', ranges: [{from: 5, to: 4}]}},
      {range: {field: 'price', ranges: [{from: '5'}]}},
      {range: {field: 'price', ranges: [{from: 5, mask: 1}]}},
      {range: {field: 'price', ranges: [{to: 5}], keyed: true}},
      {range: {field: 'price', ranges: Array.from({length: 65}, (_, n) => ({from: n}))}}
    );
    for (const agg of refused) {
      const reply = await send('POST', `/${index}/_search`, {size: 0, aggs: {x: agg}});
      assert.equal(reply.status, 400, `${JSON.stringify(agg)} ${reply.status}`);
      refusals++;
    }
  } finally {
    await send('DELETE', `/${index}`);
  }
}
for (const [at, port] of ports.entries()) await check(port, at === 0);
console.log(`Bucket metrics passed on ${ports.length} server(s): ${compared} aggregations equal to the generated rows, ${refusals} refusals`);
