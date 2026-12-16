// Offline restore only into private disposable destinations.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {copyFileSync,existsSync,mkdirSync,mkdtempSync,realpathSync,readdirSync,readFileSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

assert.equal(process.argv.length,3,'Usage: node benchmarks/identified-restore.mjs BINARY');
const binary=resolve(process.argv[2]);
const root=mkdtempSync(join(realpathSync(tmpdir()),'identified-restore-'));
const feed=join(root,'feed'),legacy=join(root,'legacy'),file=join(root,'backup.rsnap');
async function server(name,options,run){
  const child=spawn(binary,['--data',join(root,name),'--bind','127.0.0.1:0',...options],
    {stdio:['ignore','pipe','ignore'],timeout:30000,killSignal:'SIGKILL'});
  const stopped=once(child,'close');
  try{
    const lines=createInterface({input:child.stdout});
    const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
    lines.close();
    const base=/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/.exec(line)?.[1];
    assert.ok(base);
    await run(async(method,key,version,body,status=200)=>{
      const suffix=version?'?version_type=external&version='+version:'';
      const res=await fetch(base+'/books/_doc/'+key+suffix,{method,body:JSON.stringify(body),
        headers:{'content-type':'application/json'},redirect:'error',signal:AbortSignal.timeout(5000)});
      assert.equal(res.status,status,method+' '+key);
      return res.json();
    });
  }finally{
    child.kill('SIGINT');
    assert.equal((await stopped)[0],0);
  }
}
function restore(name,snapshot,options,expected=1){
  const dest=join(root,name),existed=existsSync(dest);
  const result=spawnSync(binary,['--data',dest,'--restore',snapshot,...options],
    {timeout:15000,killSignal:'SIGKILL',stdio:'ignore'});
  assert.equal(result.status,expected,'restore into '+name);
  assert.equal(existsSync(dest),existed || expected===0);
}

try{
  await server('primary',['--publish-identified',feed],async call=>{
    await call('PUT','b',7,{stock:7},201);
    assert.equal((await call('DELETE','b',16)).result,'deleted');
    await call('PUT','a',17,{stock:9},201);
    for(let i=0;i<150;i++){
      copyFileSync(join(feed,'current.rsnap'),file);
      if(readFileSync(file,'utf8').includes('"stock":9}'))return;
      await delay(50);
    }
    assert.fail('final snapshot was not published');
  });
  const id=readFileSync(join(feed,'.publisher-id'),'utf8');
  assert.match(id,/^[a-f0-9]{32}$/);
  const expected=['--expect-publisher',id];
  const store=join(root,'store');
  mkdirSync(store,{mode:0o700});
  const save=snapshot=>spawnSync(process.execPath,['tools/backup-rs2.mjs','save',snapshot,store],
    {encoding:'utf8',timeout:15000});
  const refused=save(file);
  assert.equal(refused.status,1);
  assert.equal(refused.stdout,'');
  assert.deepEqual(readdirSync(store),[]);
  restore('unconfirmed',file,[]);
  restore('mismatch',file,['--expect-publisher',(id[0]==='0'?'1':'0')+id.slice(1)]);
  await server('old',['--publish',legacy],async()=>{});
  restore('wrong-format',join(legacy,'current.rsnap'),expected);
  assert.equal(save(join(legacy,'current.rsnap')).status,0);
  mkdirSync(join(root,'existing'));
  const keep=join(root,'existing','keep');
  writeFileSync(keep,'untouched');
  restore('existing',file,expected);
  assert.equal(readFileSync(keep,'utf8'),'untouched');
  await server('reader',['--follow',feed,...expected],async call=>{
    assert.equal((await call('GET','a'))._version,17);
  });
  const marker=join(root,'reader','.follower.json'),before=readFileSync(marker);
  restore('reader',file,expected);
  assert.deepEqual(readFileSync(marker),before);

  restore('recovered',file,expected,0);
  await server('recovered',[],async call=>{
    const a=await call('GET','a');
    assert.equal(a._version,17);
    assert.deepEqual(a._source,{stock:9});
    await call('GET','b',null,undefined,404);
    await call('PUT','a',17,{stock:0},409);
    await call('PUT','b',16,{stock:0},409);
    assert.equal((await call('PUT','b',18,{stock:1},201))._version,18);
  });
  console.log('Identified restore passed: five refusals, version 17, delete 16 and recreation 18.');
}finally{rmSync(root,{recursive:true,force:true})}
