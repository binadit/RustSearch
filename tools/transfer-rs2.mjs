// One complete binary rs2 stream. SSH and trust in the manifest are external.
import {spawnSync} from 'node:child_process';
import {createReadStream,createWriteStream,lstatSync,mkdirSync,mkdtempSync,rmSync} from 'node:fs';
import {dirname,join,resolve} from 'node:path';
import {pipeline} from 'node:stream/promises';
import {fileURLToPath} from 'node:url';

const backup=fileURLToPath(new URL('./backup-rs2.mjs',import.meta.url));
let uncertain=false;
function check(ok) { if (!ok) throw new Error(); }
function invoke(args,publishing=false) {
  if (publishing) uncertain=true;
  const r=spawnSync(process.execPath,[backup,...args],{stdio:['ignore','pipe','pipe'],
    encoding:'utf8',timeout:300000,maxBuffer:16384});
  if (publishing && r.status===1 && r.stderr==='Invalid or unavailable rs2 backup\n') uncertain=false;
  check(!r.error && r.status===0 && !r.stderr);
  return JSON.parse(r.stdout);
}

async function* bounded(input) {
  let total=0;
  for await (const chunk of input) {
    total+=chunk.length;
    check(total<=256*1024*1024);
    yield chunk;
  }
  check(total>0);
}

async function run([mode,path,id]) {
  check(process.argv.length===5 && ['send','receive'].includes(mode) && /^[a-f0-9]{64}$/.test(id));
  check(mode==='send'?!process.stdout.isTTY:!process.stdin.isTTY);
  const root=resolve(path);
  let ancestor='/';
  for (const part of root.split('/').filter(Boolean)) {
    ancestor=join(ancestor,part);
    check(lstatSync(ancestor).isDirectory());
  }
  const stat=lstatSync(root);
  check(root!=='/' && stat.uid===process.getuid() && (stat.mode&0o777)===0o700);
  const stage=mkdtempSync(join(dirname(root),'.rs2-transfer-'));
  try {
    const file=join(stage,'snapshot');
    if (mode==='send') {
      invoke(['restore',root,id,file]);
      await pipeline(createReadStream(file),process.stdout);
      return;
    }
    await pipeline(process.stdin,bounded,createWriteStream(file,{flags:'wx',mode:0o600}));
    // Verify the canonical chunk manifest before touching any destination object.
    const scratch=join(stage,'validate');
    mkdirSync(scratch,{mode:0o700});
    check(invoke(['save',file,scratch]).manifest===id);
    const result=invoke(['save',file,root],true);
    check(result.manifest===id);
    return result;
  } finally {
    rmSync(stage,{recursive:true});
  }
}

try {
  process.umask(0o077);
  const result=await run(process.argv.slice(2));
  if (result) await pipeline([JSON.stringify(result)+'\n'],process.stdout);
} catch {
  process.stderr.write(uncertain?'Transfer publication uncertain, inspect destination\n':'Transfer rejected or incomplete\n');
  process.exitCode=uncertain?2:1;
}
