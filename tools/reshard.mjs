// Copy one index from the shards of one route file to the shards of another.
// The source must not receive writes while this runs. With --block the tool
// sees to that itself and leaves the source blocked. With --live it blocks
// only at the end, for what changed since. The copy keeps IDs, sources and
// versions. An old shard can also be one standalone server. Running it again continues an interrupted copy.
// Usage: node tools/reshard.mjs OLD_ROUTE_FILE NEW_ROUTE_FILE NEW_ROUTER_PORT INDEX LONG_FIELD [--block | --live | --without-majority]
// An admin token, when needed, is read from RUSTSEARCH_TOKEN.
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';

export class Refused extends Error {}
const stop = reason => { throw new Refused(reason); };

// MurmurHash3, 32 bits, seed 0, over the UTF-16 little-endian ID, as a
// signed number modulo the shard count.
export function shardOf(id, shards) {
  const bytes = Buffer.from(id, 'utf16le');
  const mix = k => {
    k = Math.imul(k, 0xcc9e2d51);
    return Math.imul((k << 15) | (k >>> 17), 0x1b873593);
  };
  let state = 0, at = 0;
  for (; at + 4 <= bytes.length; at += 4) {
    state ^= mix(bytes.readInt32LE(at));
    state = (Math.imul((state << 13) | (state >>> 19), 5) + 0xe6546b64) | 0;
  }
  // A UTF-16 string leaves two bytes or none.
  if (at < bytes.length) state ^= mix(bytes.readUInt16LE(at));
  state ^= bytes.length;
  state = Math.imul(state ^ (state >>> 16), 0x85ebca6b);
  state = Math.imul(state ^ (state >>> 13), 0xc2b2ae35);
  state = (state ^ (state >>> 16)) | 0;
  return ((state % shards) + shards) % shards;
}

export function parseRoute(text) {
  const shards = [], seen = new Set();
  for (const line of text.split('\n').map(line => line.trim())) {
    if (line === '' || line.startsWith('#')) continue;
    const [word, number, ...members] = line.split(/\s+/);
    if (word === 'tls-ca') stop('this tool speaks plain HTTP and does not support a route file with tls-ca');
    // Other clusters are for searches only. They hold no shard of the index.
    if (word === 'remote') continue;
    if (word !== 'shard' || number !== String(shards.length) || members.length < 1 || members.length > 7) stop('invalid route file');
    for (const member of members) {
      const [, port] = /^127\.0\.0\.1:([1-9]\d{0,4})$/.exec(member) ?? [];
      if (!port || Number(port) > 65535 || seen.has(member)) stop('expected distinct 127.0.0.1 member addresses');
      seen.add(member);
    }
    shards.push(members);
  }
  if (shards.length < 1 || shards.length > 64) stop('a route file names 1 to 64 shards');
  return shards;
}

// Numbers keep their exact text, so 64-bit integers survive the copy.
const exact = text => JSON.parse(text, (key, value, context) =>
  typeof value === 'number' ? JSON.rawJSON(context.source) : value);
function canonical(value) {
  if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`;
  if (value === null || typeof value !== 'object' || JSON.isRawJSON(value)) return JSON.stringify(value);
  return `{${Object.keys(value).sort().map(key => `${JSON.stringify(key)}:${canonical(value[key])}`).join(',')}}`;
}
const integer = value => JSON.isRawJSON(value) && /^-?\d+$/.test(value.rawJSON) ? Number(value.rawJSON) : undefined;

export async function reshard({oldShards, newShards, port, index, field, token, salvage = false, block = false, live = false, log = () => {}}) {
  const old = new Set(oldShards.flat());
  if (newShards.flat().some(member => old.has(member))) stop('the new shards must not use members of the old ones');
  async function call(address, method, path, body, type = 'application/json') {
    const response = await fetch(`http://${address}${path}`, {method, redirect: 'error', signal: AbortSignal.timeout(60000),
      body: body === undefined || typeof body === 'string' ? body : JSON.stringify(body),
      headers: {'content-type': type, ...(token ? {authorization: `Bearer ${token}`} : {})}});
    const text = await response.text();
    return {status: response.status, body: text ? exact(text) : null};
  }
  // Reads come from a leader that applied its whole log.
  // One old shard may instead be a server without a group.
  async function leader(members, label, rest = true) {
    for (let attempt = 0; attempt < 100; attempt++) {
      for (const member of members) {
        const state = await call(member, 'GET', '/_rustsearch/replication').catch(() => null);
        if (state?.status === 401 || state?.status === 403) stop('an admin token is required');
        if (members.length === 1 && old.has(member) && state?.status === 200 && state.body.role === 'standalone') return member;
        if (state?.status === 200 && state.body.role === 'leader' && state.body.error === false
          && (!rest || canonical(state.body.applied) === canonical(state.body.last))) return member;
      }
      await new Promise(done => setTimeout(done, 100));
    }
    stop(`${label} has no leader${rest ? ' at rest' : ''}`);
  }
  // A shard whose group lost its majority for good. The member that applied
  // most is read. What it lacks is lost, also when it was acknowledged.
  const salvaged = [];
  async function survivor(members, shard) {
    let best = null;
    for (const member of members) {
      const state = await call(member, 'GET', '/_rustsearch/replication').catch(() => null);
      if (state?.status === 401 || state?.status === 403) stop('an admin token is required');
      if (members.length === 1 && state?.status === 200 && state.body.role === 'standalone') return member;
      if (state?.status !== 200 || state.body.error !== false) continue;
      if (state.body.role === 'leader') return leader(members, `old shard ${shard}`);
      const found = {member, applied: integer(state.body.applied), last: integer(state.body.last)};
      if (!best || found.applied > best.applied) best = found;
    }
    if (!best) stop(`old shard ${shard} has no member left`);
    salvaged.push({shard, applied: best.applied, logged: best.last});
    return best.member;
  }
  const leaders = (shards, label, rest) => Promise.all(shards.map((members, n) => leader(members, `${label} shard ${n}`, rest)));
  const sources = salvage ? await Promise.all(oldShards.map(survivor)) : await leaders(oldShards, 'old', !live);
  const targets = await leaders(newShards, 'new');
  const router = `127.0.0.1:${port}`;
  const identity = await call(router, 'GET', '/');
  if (identity.body?.name !== 'rustsearch-router' || identity.body.shards.length !== newShards.length) stop('the port does not serve a router for the new route file');

  const mappingOf = async address => {
    const reply = await call(address, 'GET', `/${index}/_mapping`);
    return reply.status === 200 ? reply.body[index].mappings : reply.status === 404 ? null : stop(`cannot read a mapping, status ${reply.status}`);
  };
  const mapping = await mappingOf(sources[0]);
  if (!mapping) stop('the old shards do not have this index');
  if (mapping.properties?.[field]?.type !== 'long') stop('the paging field must be mapped as long');
  for (const address of sources) {
    const other = await mappingOf(address);
    if (!other || canonical(other) !== canonical(mapping)) stop('the old shards hold different mappings');
  }
  const created = await call(router, 'PUT', `/${index}`, {mappings: mapping});
  if (created.status !== 200 && created.body?.error?.type !== 'resource_already_exists_exception') stop(`cannot create the index, status ${created.status}`);
  for (const address of targets) {
    const other = await mappingOf(address);
    if (!other || canonical(other) !== canonical(mapping)) stop('the new shards hold another mapping for this index');
  }

  // Confirmed only when no earlier write to that shard is still running.
  const freeze = async addresses => {
    for (const [shard, address] of addresses.entries()) {
      const reply = await call(address, 'PUT', `/${index}/_block/write`);
      if (reply.status !== 200) stop(`cannot block old shard ${shard}, status ${reply.status}, run the same command again`);
    }
  };
  if (block) await freeze(sources);

  const fetchAll = async (address, ids) => {
    const reply = await call(address, 'POST', `/${index}/_mget`, {ids});
    return reply.status === 200 ? reply.body.docs : null;
  };
  // Every document of every old shard, in pages that fit one response.
  async function scan(visit) {
    let count = 0;
    for (const [shard, address] of sources.entries()) {
      let after, size = 256;
      for (;;) {
        const page = await call(address, 'POST', `/${index}/_search`, {size, query: {match_all: {}}, _source: false,
          sort: [{[field]: 'asc'}, {_id: 'asc'}], ...(after ? {search_after: after} : {})});
        // Too many large documents for one response also answers 400.
        if (page.status === 400 && size > 1) {
          size = Math.ceil(size / 4);
          continue;
        }
        if (page.status !== 200) stop(`cannot read old shard ${shard}, status ${page.status}`);
        const hits = page.body.hits.hits;
        if (hits.length === 0) break;
        const docs = await fetchAll(address, hits.map(hit => hit._id));
        if (!docs) {
          if (size === 1) stop(`cannot read a document of old shard ${shard}`);
          size = Math.ceil(size / 4);
          continue;
        }
        for (const [n, doc] of docs.entries()) {
          if (doc._id !== hits[n]._id || doc.found !== true || !(integer(doc._version) >= 1)) stop('the source changed during the copy');
          if (shardOf(doc._id, oldShards.length) !== shard) stop('an old shard holds a document of another shard, check the old route file');
        }
        await visit(docs);
        count += docs.length;
        after = hits.at(-1).sort;
        size = Math.min(256, size * 2);
      }
    }
    return count;
  }

  let written = 0, present = 0;
  async function send(lines, ids) {
    const reply = await call(router, 'POST', `/${index}/_bulk`, lines.join(''), 'application/x-ndjson');
    if (reply.status !== 200 || reply.body.items.length !== ids.length) stop(`a write was refused with status ${reply.status}, run the same command again`);
    for (const [n, item] of reply.body.items.entries()) {
      const row = item.index, status = integer(row.status);
      if (row._id !== ids[n]) stop('unexpected bulk answer');
      // The same version is there from an earlier run. The check below
      // decides whether it is the same document.
      if (status === 409) present++;
      else if (status === 201 || status === 200) written++;
      else stop(`a write was refused with status ${status}, run the same command again`);
    }
  }
  const copy = async docs => {
    let lines = [], ids = [], bytes = 0;
    for (const doc of docs) {
      const line = `${JSON.stringify({index: {_id: doc._id, version: doc._version, version_type: 'external'}})}\n${JSON.stringify(doc._source)}\n`;
      if (ids.length && bytes + Buffer.byteLength(line) > 4 * 1024 * 1024) {
        await send(lines, ids);
        [lines, ids, bytes] = [[], [], 0];
      }
      lines.push(line);
      ids.push(doc._id);
      bytes += Buffer.byteLength(line);
    }
    if (ids.length) await send(lines, ids);
    log(`${written + present} documents sent`);
  };
  const refresh = async () => {
    const reply = await call(router, 'POST', `/${index}/_refresh`);
    if (reply.status !== 200) stop('cannot refresh the new shards');
  };
  // Which of these the new shards do not hold as they are here.
  async function differing(docs, addresses) {
    const groups = newShards.map(() => []), wrong = [];
    for (const doc of docs) groups[shardOf(doc._id, newShards.length)].push(doc);
    for (const [shard, group] of groups.entries()) {
      for (let at = 0; at < group.length;) {
        let take = group.length - at, found = null;
        while (!(found = await fetchAll(addresses[shard], group.slice(at, at + take).map(doc => doc._id)))) {
          if (take === 1) stop(`cannot read new shard ${shard}`);
          take = Math.ceil(take / 4);
        }
        for (const [n, doc] of found.entries()) {
          const expected = group[at + n];
          if (doc.found !== true || canonical(doc._version) !== canonical(expected._version) || canonical(doc._source) !== canonical(expected._source)) wrong.push(expected);
        }
        at += take;
      }
    }
    return wrong;
  }
  const counted = async addresses => Promise.all(addresses.map(async address => integer((await call(address, 'POST', `/${index}/_count`, {})).body?.count)));
  const sum = counts => counts.reduce((total, count) => total + count, 0);
  const differs = 'a copied document differs from its source, use new empty shards';
  if (live) return catchUp();

  const copied = await scan(copy);
  await refresh();

  // Read the source a second time and compare with the shard each document
  // belongs to. The totals then exclude anything extra.
  const settled = await leaders(newShards, 'new');
  const checked = await scan(async docs => {
    if ((await differing(docs, settled)).length) stop(differs);
  });
  const counts = await counted(settled), total = sum(counts);
  if (copied !== checked || total !== checked) stop('the totals differ, the source changed or the new shards hold other documents');
  return {index, documents: checked, written, present, shards: counts, ...(block ? {blocked: true} : {}),
    ...(salvage ? {salvaged: salvaged.sort((a, b) => a.shard - b.shard)} : {})};

  // Copy and compare while clients write, until little is left. Then block
  // and settle the rest. A sequence number is never given out twice, so a
  // document that kept its number since it was compared is still the same.
  // A version is not enough: it starts again some time after a delete.
  async function catchUp() {
    const held = new Map(), terms = [];
    let from = sources, to = targets;

    // Every ID with its number, in pages of an address.
    async function* list(address, what) {
      let after, size = 5000;
      for (;;) {
        const page = await call(address, 'POST', `/${index}/_search`, {size, query: {match_all: {}}, _source: false, seq_no_primary_term: true,
          sort: [{[field]: 'asc'}, {_id: 'asc'}], ...(after ? {search_after: after} : {})});
        if (page.status === 400 && size > 1) {
          size = Math.ceil(size / 4);
          continue;
        }
        if (page.status !== 200) stop(`cannot read ${what}, status ${page.status}`);
        const hits = page.body.hits.hits;
        if (hits.length === 0) return;
        yield hits;
        after = hits.at(-1).sort;
        size = Math.min(5000, size * 2);
      }
    }
    const number = (row, shard) => {
      const [seq, term] = [integer(row._seq_no), integer(row._primary_term)];
      if (seq === undefined || term === undefined) stop('a document has no revision, use --block');
      if ((terms[shard] ??= term) !== term) stop('the source index was replaced during the copy');
      return seq;
    };
    async function transfer(address, shard, ids, quiet) {
      for (let at = 0; at < ids.length;) {
        let take = Math.min(256, ids.length - at), rows = null;
        while (!(rows = await fetchAll(address, ids.slice(at, at + take)))) {
          if (take === 1) stop(`cannot read a document of old shard ${shard}`);
          take = Math.ceil(take / 4);
        }
        at += take;
        const docs = rows.filter(row => row.found === true);
        if (quiet && docs.length !== rows.length) stop('the source changed although it is blocked');
        await copy(docs);
        let wrong = await differing(docs, to);
        if (wrong.length) {
          // The lead may have moved to another member.
          to = await leaders(newShards, 'new');
          wrong = await differing(wrong, to);
        }
        if (wrong.length) await replace(wrong);
        for (const doc of docs) held.set(doc._id, number(doc, shard));
      }
    }
    // Deleted and created again, so its versions started over. The new shard
    // refuses a lower version until it forgets the delete, after a minute.
    async function replace(docs) {
      if (docs.some(doc => !held.has(doc._id))) stop(differs);
      await remove(docs.map(doc => doc._id));
      for (const until = Date.now() + 90000; docs.length; docs = await differing(docs, to)) {
        if (Date.now() > until) stop(differs);
        await new Promise(done => setTimeout(done, 1000));
        await copy(docs);
      }
    }
    async function remove(ids) {
      for (let at = 0; at < ids.length; at += 1000) {
        const part = ids.slice(at, at + 1000);
        const reply = await call(router, 'POST', `/${index}/_bulk`, part.map(id => `${JSON.stringify({delete: {_id: id}})}\n`).join(''), 'application/x-ndjson');
        if (reply.status !== 200 || reply.body.items.some(item => ![200, 404].includes(integer(item.delete.status)))) stop('a delete was refused, run the same command again');
      }
    }
    async function pass(quiet) {
      const seen = quiet ? new Set() : null;
      let changed = 0;
      for (const [shard, address] of from.entries()) {
        for await (const hits of list(address, `old shard ${shard}`)) {
          const ids = [];
          for (const hit of hits) {
            if (shardOf(hit._id, oldShards.length) !== shard) stop('an old shard holds a document of another shard, check the old route file');
            if (held.get(hit._id) !== number(hit, shard)) ids.push(hit._id);
            seen?.add(hit._id);
          }
          await transfer(address, shard, ids, quiet);
          changed += ids.length;
        }
      }
      return {seen, changed};
    }

    let passes = 0;
    for (let before = Infinity; passes < 10;) {
      from = await leaders(oldShards, 'old', false);
      const {changed} = await pass(false);
      if (++passes === 1) {
        // This tool removes only what it wrote itself in this run. Find
        // anything else now, not after the writers were stopped.
        await refresh();
        if (sum(await counted(to)) > held.size) for (const [shard, address] of to.entries()) {
          for await (const hits of list(address, `new shard ${shard}`)) {
            for (const id of hits.map(hit => hit._id).filter(id => !held.has(id))) {
              const row = await fetchAll(from[shardOf(id, oldShards.length)], [id]);
              if (row?.[0].found === false) stop('the new shards hold documents that the source lacks, use new empty shards');
            }
          }
        }
      }
      log(`pass ${passes} copied ${changed} documents`);
      if (changed <= Math.max(100, held.size / 1000) || changed > before / 2) break;
      before = changed;
    }

    const began = Date.now();
    from = await leaders(oldShards, 'old', false);
    await freeze(from);
    // The block is in the log behind every write, so a leader at rest holds
    // them all.
    from = await leaders(oldShards, 'old');
    for (const address of from) if ((await call(address, 'POST', `/${index}/_refresh`)).status !== 200) stop('cannot refresh the old shards');
    const {seen, changed} = await pass(true);
    const gone = [...held.keys()].filter(id => !seen.has(id));
    await remove(gone);
    await refresh();
    to = await leaders(newShards, 'new');
    const counts = await counted(to);
    if (sum(counts) !== seen.size) stop('the totals differ, the new shards hold other documents');
    return {index, documents: seen.size, written, present, shards: counts, blocked: true, passes,
      while_blocked: {written: changed, removed: gone.length, milliseconds: Date.now() - began}};
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [oldFile, newFile, port, index, field, flag, ...extra] = process.argv.slice(2);
  try {
    if (!field || extra.length || (flag !== undefined && !['--without-majority', '--block', '--live'].includes(flag)) || !/^[1-9]\d{0,4}$/.test(port) || !/^[a-z0-9][a-z0-9._-]*$/.test(index)) {
      stop('usage: node tools/reshard.mjs OLD_ROUTE_FILE NEW_ROUTE_FILE NEW_ROUTER_PORT INDEX LONG_FIELD [--block | --live | --without-majority]');
    }
    console.log(JSON.stringify(await reshard({oldShards: parseRoute(readFileSync(oldFile, 'utf8')), newShards: parseRoute(readFileSync(newFile, 'utf8')),
      port, index, field, token: process.env.RUSTSEARCH_TOKEN, salvage: flag === '--without-majority', block: flag === '--block', live: flag === '--live', log: text => console.error(text)})));
  } catch (error) {
    // Other errors can quote a document or an address.
    console.error(error instanceof Refused ? `Copy stopped: ${error.message}` : 'Copy stopped: a member or router did not answer, run the same command again');
    process.exitCode = 1;
  }
}
