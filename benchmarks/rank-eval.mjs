// Idle disposable loopback servers only. Compares ranking evaluation with
// scores computed here from the hits of an ordinary search.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/rank-eval.mjs PORT [SECOND_PORT]');
const near = (a, b, label) => assert.ok(Math.abs(a - b) < 1e-9, `${label}: ${a} is not ${b}`);
const gain = ratings => ratings.reduce((sum, rating, at) => sum + (rating === null ? 0 : (2 ** rating - 1) / Math.log2(at + 2)), 0);
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
  async function send(method, path, body) {
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(60000),
      headers: {'Content-Type': 'application/json'}, body: body === undefined ? undefined : JSON.stringify(body)
    });
    return {status: response.status, data: await response.json()};
  }
  const name = 'ranked-' + randomUUID();
  assert.equal((await send('PUT', '/' + name, {settings: {number_of_shards: 1, number_of_replicas: 0},
    mappings: {properties: {t: {type: 'text'}, k: {type: 'keyword'}}}})).status, 200);
  let checked = 0;
  try {
    // Lengths differ, so that every score and with it the order is unique.
    for (let n = 0; n < 8; n++) {
      const t = ['red', ...Array.from({length: n * 3}, (_, i) => 'word' + i), ...(n % 2 ? ['bike'] : [])].join(' ');
      assert.equal((await send('PUT', `/${name}/_doc/${n}?refresh=true`, {t, k: 'a'})).status, 201);
    }
    const rate = rows => Object.entries(rows).map(([_id, rating]) => ({_index: name, _id, rating}));
    const requests = [
      {id: 'red', request: {query: {match: {t: 'red'}}}, ratings: rate({1: 3, 2: 1, 5: 2, 7: 0, 99: 3})},
      {id: 'bike', request: {query: {match: {t: 'bike'}}}, ratings: rate({3: 1, 0: 2})},
      {id: 'nothing', request: {query: {match: {t: 'absent'}}}, ratings: rate({3: 1})},
      {id: 'unrated', request: {query: {term: {k: 'a'}}}, ratings: []}
    ];
    const order = {};
    for (const {id, request} of requests) {
      const found = await send('POST', `/${name}/_search`, {...request, size: 100});
      assert.equal(found.status, 200);
      order[id] = found.data.hits.hits;
    }
    assert.equal(order.red.length, 8);
    assert.equal(order.bike.length, 4);
    const metrics = [
      ['precision', {}], ['precision', {k: 3}], ['precision', {k: 5, relevant_rating_threshold: 2}], ['precision', {k: 6, ignore_unlabeled: true}],
      ['recall', {}], ['recall', {k: 3, relevant_rating_threshold: 2}], ['mean_reciprocal_rank', {}], ['mean_reciprocal_rank', {k: 2, relevant_rating_threshold: 3}],
      ['dcg', {}], ['dcg', {k: 4}], ['dcg', {k: 5, normalize: true}]
    ];
    for (const [kind, options] of metrics) {
      const k = options.k ?? 10, floor = options.relevant_rating_threshold ?? 1;
      const reply = await send('POST', `/${name}/_rank_eval`, {requests, metric: {[kind]: options}});
      assert.equal(reply.status, 200, JSON.stringify(reply.data));
      assert.deepEqual(reply.data.failures, {});
      assert.deepEqual(Object.keys(reply.data.details).sort(), requests.map(row => row.id).sort());
      let sum = 0;
      for (const {id, ratings} of requests) {
        const known = new Map(ratings.map(row => [row._id, row.rating]));
        const all = order[id].slice(0, k), rows = all.map(hit => known.get(hit._id) ?? null), label = `${port} ${kind} ${JSON.stringify(options)} ${id}`;
        const good = rows.filter(rating => rating !== null && rating >= floor).length;
        const detail = reply.data.details[id], made = detail.metric_details[kind];
        // The term query scores all documents alike, so its order is free.
        if (id !== 'unrated') {
          assert.deepEqual(detail.hits.map(row => [row.hit._index, row.hit._id, row.rating]), all.map((hit, at) => [name, hit._id, rows[at]]), label);
          assert.deepEqual(detail.unrated_docs.map(row => row._id).sort(), all.filter((_, at) => rows[at] === null).map(hit => hit._id).sort(), label);
        } else assert.equal(detail.unrated_docs.length, all.length);
        let expected = 0;
        if (kind === 'precision') {
          const seen = options.ignore_unlabeled ? rows.filter(rating => rating !== null).length : rows.length;
          expected = seen ? good / seen : 0;
          assert.deepEqual(made, {relevant_docs_retrieved: good, docs_retrieved: seen}, label);
        } else if (kind === 'recall') {
          const relevant = ratings.filter(row => row.rating >= floor).length;
          expected = relevant ? good / relevant : 0;
          assert.deepEqual(made, {relevant_docs_retrieved: good, relevant_docs: relevant}, label);
        } else if (kind === 'mean_reciprocal_rank') {
          const first = rows.findIndex(rating => rating !== null && rating >= floor) + 1;
          expected = first ? 1 / first : 0;
          assert.deepEqual(made, {first_relevant: first || -1}, label);
        } else {
          const dcg = gain(rows), ideal = gain(ratings.map(row => row.rating).sort((a, b) => b - a).slice(0, rows.length));
          expected = options.normalize ? (ideal ? dcg / ideal : 0) : dcg;
          near(made.dcg, dcg, label);
          assert.equal(made.unrated_docs, rows.filter(rating => rating === null).length, label);
          if (options.normalize && ideal) {
            near(made.ideal_dcg, ideal, label);
            near(made.normalized_dcg, expected, label);
          }
        }
        near(detail.metric_score, expected, label);
        sum += expected;
        checked++;
      }
      near(reply.data.metric_score, sum / requests.length, `${port} ${kind} mean`);
    }
    const body = {requests: [requests[0]], metric: {precision: {k: 2}}};
    assert.deepEqual((await send('POST', `/${name}/_rank_eval`, body)).data.details.red.metric_score,
      (await send('POST', `/${name}/_rank_eval`, {...body, metric: {precision: {k: 2, relevant_rating_threshold: 1}}})).data.details.red.metric_score);
    for (const wrong of [{}, {requests: [requests[0]]}, {...body, metric: {}}, {...body, metric: {nope: {}}}, {...body, metric: {precision: {k: 0}}},
      {...body, requests: [{...requests[0], ratings: [...requests[0].ratings, ...rate({1: 2})]}]}]) {
      assert.equal((await send('POST', `/${name}/_rank_eval`, wrong)).status, 400, JSON.stringify(wrong));
    }
    // OpenSearch reports a missing index inside a successful answer.
    const absent = await send('POST', `/absent-${name}/_rank_eval`, body);
    const reference = (await send('GET', '/')).data.version.distribution === 'opensearch';
    assert.deepEqual(reference ? [absent.status, absent.data.failures.red.error.type] : [absent.status, absent.data.error.type],
      [reference ? 200 : 404, 'index_not_found_exception']);
  } finally {
    assert.equal((await send('DELETE', '/' + name)).status, 200);
  }
  console.log(port, `ranking evaluation passed: ${checked} scores and 7 refusals`);
}
