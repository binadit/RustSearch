import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, rmSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const dir = mkdtempSync(join(tmpdir(), 'compare-exports-'));
const sha = data => createHash('sha256').update(data).digest('hex');
const row = (id, value) => {
  const src = '{"private":"café 🚲","value":'+value+'}';
  return '{"_id":"'+id+'","_source":'+src+',"sha256":"'+sha(src)+'"}\n';
};
const file = (...rows) => rows.join('') + JSON.stringify({
  format:'rustsearch-export-v1', count:rows.length, sha256:sha(rows.join(''))
})+'\n';
const a = row('secretA','9223372036854775807'), b = row('secretB','2');
const c = row('secretC','3'), d = row('secretD','4');
function run(left,right,code,expected) {
  const x = join(dir,'x'), y = join(dir,'y');
  writeFileSync(x,left);
  if (right===null) { rmSync(y,{force:true}); symlinkSync(x,y); }
  else writeFileSync(y,right);
  const p = spawnSync(process.execPath,['tools/compare-exports.mjs',x,y],{encoding:'utf8',timeout:15000});
  assert.equal(p.status,code,p.stderr);
  if (code===1) {
    assert.equal(p.stdout,'');
    assert.equal(p.stderr,'Invalid or unreadable migration export\n');
  } else {
    assert.equal(p.stderr,'');
    assert.deepEqual(JSON.parse(p.stdout),expected);
  }
}
try {
  run(file(),file(),0,{unchanged:0,changed:0,removed:0,added:0});
  run(file(a,b,c),file(row('secretA','9223372036854775806'),c,d),2,
    {unchanged:1,changed:1,removed:1,added:1});
  const large = row('private','"'+ 'x'.repeat(70000)+'"');
  run(file(large),file(large),0,{unchanged:1,changed:0,removed:0,added:0});
  for (const bad of ['',file(a).trimEnd(),file(a)+file(),file(b,a),file(a,a),file(a).replace('secretA','secretB'),
    file(a.replace('9223','9224')),file(a).replace('"count":1','"count":2'),file(row('x/y','1')),
    file(row('x','1,"value":2')),file(row('x','"'+ 'x'.repeat(1048576)+'"')),Buffer.from([255,10]),null])
    run(file(a),bad,1);
  console.log('Verified export deltas, exact integers, input limits and integrity checks');
} finally { rmSync(dir,{recursive:true,force:true}); }
