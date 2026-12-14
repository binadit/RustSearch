'use strict';

const $ = id => document.getElementById(id);
const nav = document.querySelector('nav');
const main = document.querySelector('main');
const defaultQuery = JSON.stringify({query: {match_all: {}}, size: 10}, null, 2);
let token = '';
let index = '';
let raw = '';
let generation = 0;
let searchId = 0;

$('host').textContent = location.host;
$('query').value = defaultQuery;
$('example').textContent = 'curl -X PUT ' + location.origin + '/tickets/_doc/1' +
  ' -H "Content-Type: application/json" -d \'{"subject":"Printer offline"}\'';

function status(text, ready = false) {
  $('status').textContent = text;
  $('status').classList.toggle('ready', ready);
}

function showError(message) {
  $('notice').textContent = message;
  $('notice').hidden = !message;
}

function result(summary, body = '', error = false) {
  $('summary').textContent = summary;
  $('summary').classList.toggle('error', error);
  $('response').textContent = body;
  $('response').scrollTop = 0;
  $('copy').disabled = !raw;
  $('copy').textContent = 'Copy JSON';
}

function lock(message = '') {
  generation++;
  searchId++;
  token = index = raw = '';
  $('query').value = defaultQuery;
  $('key').value = '';
  $('lock').hidden = main.hidden = true;
  $('access').hidden = false;
  nav.replaceChildren();
  for (const id of ['path','fields','total','count','version']) $(id).textContent = '';
  result('');
  status('Locked');
  showError(message);
  $('key').focus();
}

async function request(path, body) {
  const instance = generation;
  const headers = {};
  if (token) headers.Authorization = 'Bearer ' + token;
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  const response = await fetch(path, {
    method: body === undefined ? 'GET' : 'POST',
    body, headers, mode:'same-origin', credentials:'omit', cache:'no-store',
    redirect:'error', signal: AbortSignal.timeout(15000)
  });
  if (response.status === 401 || response.status === 403) {
    if (instance === generation) lock(token ? 'Access denied. Check the admin token.' : '');
    throw new Error('Access denied');
  }
  const text = await response.text();
  if (!response.ok) {
    let reason;
    try { reason = JSON.parse(text).error?.reason; } catch { /* Non-JSON HTTP error. */ }
    throw new Error('HTTP ' + response.status + ' · ' + (reason || response.statusText));
  }
  return text;
}

// Keep long integers intact. Formatting JSON.parse output would silently round IDs.
function preview(text) {
  let depth = 0;
  let output = '';
  for (const [part] of text.matchAll(/"(?:[^"\\]|\\.)*"|[^\s"{}\[\],:]+|[{}\[\],:]/g)) {
    if (part === '}' || part === ']') output += '\n' + '  '.repeat(--depth);
    output += part;
    if (part === ':') output += ' ';
    if (part === '{' || part === '[') depth++;
    if (part === ',' || part === '{' || part === '[') output += '\n' + '  '.repeat(depth);
    if (output.length > 100000) return output.slice(0,100000) + '\n… Preview limited. Copy JSON for the full response.';
  }
  return output;
}

async function search() {
  if (!index || $('run').disabled) return;
  const id = ++searchId;
  raw = '';
  $('run').disabled = true;
  result('Searching…');
  try {
    const body = $('query').value;
    JSON.parse(body);
    const text = await request('/' + index + '/_search',body);
    if (id !== searchId) return;
    const {hits,took} = JSON.parse(text);
    raw = text;
    result(hits.hits.length + ' shown · ' + hits.total.value.toLocaleString() +
      (hits.total.value === 1 ? ' match · ' : ' matches · ') + took + ' ms', preview(text));
  } catch (error) {
    if (id === searchId) result('Search failed', error.message, true);
  } finally {
    if (id === searchId) $('run').disabled = false;
  }
}

function fieldList(fields, prefix = '') {
  for (const [name, field] of Object.entries(fields)) {
    const path = prefix + name;
    if (field.type) {
      const row = document.createElement('div');
      const code = document.createElement('code');
      code.textContent = path;
      row.append(code,field.type);
      $('fields').append(row);
    }
    fieldList(field.properties || field.fields || {}, path + '.');
  }
}

async function selectIndex(name) {
  const instance = generation;
  searchId++;
  raw = '';
  index = encodeURIComponent(name);
  $('path').textContent = '/' + index + '/_search';
  $('fields').replaceChildren();
  $('run').disabled = false;
  result('Ready to search');
  for (const button of nav.children) {
    if (button.value === name) button.setAttribute('aria-current','true');
    else button.removeAttribute('aria-current');
  }
  try {
    const info = JSON.parse(await request('/' + index + '/_mapping'));
    if (instance === generation && index === name) {
      $('fields').replaceChildren();
      fieldList(info[name].mappings.properties);
    }
  } catch (error) {
    if (instance === generation && index === name) $('fields').textContent = error.message;
  }
}

async function refresh() {
  const instance = ++generation;
  searchId++;
  main.hidden = true;
  showError('');
  status('Connecting…');
  try {
    const health = JSON.parse(await request('/_cluster/health'));
    if (instance !== generation) return;
    const [nodes,rows] = await Promise.all(['/_nodes/_local','/_cat/indices?format=json'].map(
      async path => JSON.parse(await request(path))));
    if (instance !== generation) return;
    $('access').hidden = true;
    $('lock').hidden = !token;
    $('version').textContent = 'v' + nodes.nodes.local.version;
    $('total').textContent = rows.reduce((sum,row) => sum + Number(row['docs.count']),0).toLocaleString();
    $('count').textContent = rows.length;
    nav.replaceChildren();
    for (const row of rows) {
      const button = document.createElement('button');
      button.value = row.index;
      const count = document.createElement('span');
      count.textContent = Number(row['docs.count']).toLocaleString();
      button.append(row.index,count);
      button.onclick = () => selectIndex(row.index);
      nav.append(button);
    }
    $('empty').hidden = !!rows.length;
    $('console').hidden = !rows.length;
    document.querySelector('details').hidden = !rows.length;
    main.hidden = false;
    status('Local readers · ' + health.status,health.status === 'green');
    if (rows.length) selectIndex(rows.find(row => row.index === index)?.index ?? rows[0].index);
  } catch (error) {
    if (instance === generation) {
      status('Unavailable');
      showError(error.message + '. Refresh to retry.');
    }
  }
}

$('connect').onclick = () => {
  const key = $('key').value.trim();
  if (!/^[a-f0-9]{64}$/.test(key)) return showError('Expected a 64-character lowercase hex token.');
  token = key;
  $('key').value = '';
  refresh();
};
$('key').onkeydown = event => { if (event.key === 'Enter') $('connect').click(); };
$('lock').onclick = () => lock();
$('run').onclick = search;
$('refresh').onclick = refresh;
$('query').onkeydown = event => {
  if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') {
    event.preventDefault();
    search();
  }
};
$('reset').onclick = () => {
  $('query').value = defaultQuery;
  $('query').focus();
};
$('copy').onclick = async () => {
  try {
    await navigator.clipboard.writeText(raw);
    $('copy').textContent = 'Copied';
  } catch {
    $('copy').textContent = 'Clipboard unavailable';
  }
};
window.addEventListener('pagehide', () => { if (token) lock(); });
refresh();
