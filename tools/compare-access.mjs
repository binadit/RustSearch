// Explicit effective decisions for physical indexes. No role expansion,
// credential handling, server calls or operator-supplied output labels.
import {constants,openSync,fstatSync,lstatSync,readSync,closeSync} from 'node:fs';
import {parseResponse} from './export-json.mjs';

function check(value) { if (!value) throw new Error(); }
function inventory(path) {
  check(constants.O_NOFOLLOW && constants.O_NONBLOCK);
  const original=lstatSync(path,{bigint:true});
  check(original.isFile() && original.size>0n && original.size<=1048576n);
  const fd=openSync(path,constants.O_RDONLY|constants.O_NOFOLLOW|constants.O_NONBLOCK);
  try {
    const file=fstatSync(fd,{bigint:true});
    check(file.isFile() && file.dev===original.dev && file.ino===original.ino && file.size===original.size);
    const bytes=Buffer.alloc(Number(file.size)+1);
    let at=0;
    while (at<bytes.length) {
      const n=readSync(fd,bytes,at,bytes.length-at);
      if (!n) break;
      at+=n;
    }
    const after=fstatSync(fd,{bigint:true});
    check(at===bytes.length-1 && after.size===file.size && after.ctimeNs===file.ctimeNs && after.mtimeNs===file.mtimeNs);
    return parseResponse(bytes.subarray(0,at),3,196608);
  } finally { closeSync(fd); }
}

function exactKeys(value,keys) {
  check(value && typeof value==='object' && !Array.isArray(value) &&
    Object.keys(value).length===keys.length && keys.every(k=>Object.hasOwn(value,k)));
}
function axis(names,pattern) {
  check(Array.isArray(names) && names.length>0 && names.length<=256);
  const positions=new Map();
  for (const name of names) {
    check(typeof name==='string' && pattern.test(name) && !positions.has(name));
    positions.set(name,positions.size);
  }
  return positions;
}
function compare(data) {
  exactKeys(data,['format','identities','indices','source','target']);
  check(data.format==='rustsearch-access-v1');
  const users=axis(data.identities,/^[A-Za-z0-9][A-Za-z0-9_.-]{0,62}$/);
  const indexes=axis(data.indices,/^[a-z0-9][a-z0-9_.-]{0,127}$/);
  const pairs=users.size*indexes.size;
  check(!indexes.has('healthz') && pairs<=4096);
  function matrix(rows) {
    // Every in-scope pair must occur exactly once, including explicit denials.
    check(Array.isArray(rows) && rows.length===pairs);
    const cells=new Array(pairs);
    for (const row of rows) {
      exactKeys(row,['identity','index','read','write']);
      check(users.has(row.identity) && indexes.has(row.index));
      const position=users.get(row.identity)*indexes.size+indexes.get(row.index);
      check(!cells[position] && typeof row.read==='boolean' && typeof row.write==='boolean');
      cells[position]=row;
    }
    return cells;
  }
  const source=matrix(data.source),target=matrix(data.target);
  const result={identities:users.size,indices:indexes.size,pairs,
    read:{gained:0,lost:0},write:{gained:0,lost:0}};
  for (let i=0;i<pairs;i++) {
    for (const action of ['read','write']) {
      if (source[i][action]!==target[i][action]) result[action][target[i][action]?'gained':'lost']++;
    }
  }
  return result;
}

try {
  check(process.argv.length===3);
  const result=compare(inventory(process.argv[2]));
  process.stdout.write(JSON.stringify(result)+'\n');
  if (result.read.gained || result.read.lost || result.write.gained || result.write.lost) process.exitCode=2;
} catch {
  process.stderr.write('Access comparison incomplete\n');
  process.exitCode=1;
}
