// Explicit effective decisions for physical indexes. No role expansion,
// credential handling, server calls or operator-supplied output labels.
import {inventory,exactKeys,compareDecision} from './access-scope.mjs';

function check(value) { if (!value) throw new Error(); }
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
      compareDecision(result[action],source[i][action],target[i][action]);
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
