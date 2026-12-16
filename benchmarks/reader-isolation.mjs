// One disposable CLI. Two indexes share document IDs and the same query bodies.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';

assert.equal(process.argv.length,3,'Usage: node benchmarks/reader-isolation.mjs BINARY');
assert.ok(!process.env.NODE_DEBUG && !process.env.NODE_DEBUG_NATIVE,'Disable Node debug output');
const key=()=>randomBytes(32).toString('hex');
const admin=key();
const indexes=[
  {name:'north',token:key(),label:'coffee',count:2},
  {name:'south',token:key(),label:'coffer',count:1}
];
const tokens=[admin,...indexes.map(x=>x.token)];
const root=mkdtempSync(join(tmpdir(),'reader-isolation-'));
const grants=join(root,'grants');
let checks=0;

async function verify(base){
  async function send(token,method,path,status,body){
    const res=await fetch(base+path,{
      method,redirect:'error',signal:AbortSignal.timeout(5000),body:JSON.stringify(body),
      headers:{'content-type':'application/json',...(token && {authorization:'Bearer '+token})}
    });
    const text=await res.text();
    assert.equal(res.status,status,method+' '+path+' expected '+status+' got '+res.status);
    assert.ok(!tokens.some(t=>text.includes(t) || [...res.headers.values()].some(v=>v.includes(t))),
      'credential in response');
    checks++;
    if(status===401 || status===403){
      assert.ok(text==='', 'expected empty refusal');
      assert.equal(res.headers.get('cache-control'),'no-store');
      if(status===401)assert.equal(res.headers.get('www-authenticate'),'Bearer');
      return;
    }
    assert.equal(res.headers.get('cache-control'),'no-store');
    return JSON.parse(text);
  }
  async function add(index,n){
    await send(admin,'PUT','/'+index.name+'/_doc/'+n,201,{label:index.label,kind:'active'});
  }
  for(const index of indexes){
    await send(admin,'PUT','/'+index.name,200,{mappings:{properties:{
      label:{type:'text'},kind:{type:'keyword'}
    }}});
    for(let n=1;n<=index.count;n++)await add(index,n);
  }
  const exact={query:{term:{kind:'active'}}};
  const suggest={size:0,suggest:{typo:{text:'cofee',term:{field:'label'}}}};
  async function compare(index,other){
    const {name,token,label,count}=index;
    for(const [method,suffix,body] of [
      ['POST','/_count',exact],['POST','/_search',exact],['POST','/_search',suggest],
      ['GET','/_doc/1'],['GET','/_doc/missing']
    ]){
      const path='/'+name+suffix;
      const reply=await send(token,method,path,suffix.endsWith('/missing')?404:200,body);
      if(body===suggest){
        assert.equal(reply.suggest.typo.length,1);
        assert.deepEqual(reply.suggest.typo[0].options.map(x=>[x.text,x.freq]),[[label,count]]);
        assert.deepEqual(reply.hits.hits,[]);
      }else if(suffix==='/_count'){
        assert.equal(reply.count,count);
      }else if(suffix==='/_search'){
        assert.equal(reply.hits.total.value,count);
        const hits=reply.hits.hits;
        assert.deepEqual(hits.map(h=>h._id).sort(),Array.from({length:count},(_,i)=>String(i+1)));
        for(const hit of hits){
          assert.equal(hit._index,name);
          assert.deepEqual(hit._source,{label,kind:'active'});
        }
      }else if(suffix==='/_doc/1'){
        assert.equal(reply._index,name);
        assert.equal(reply._source.label,label);
      }else{
        assert.ok(!JSON.stringify(reply).includes(other.label),'unexpected label in missing response');
      }
      await send(other.token,method,path,403,body);
      await send(null,method,path,401,body);
    }
  }
  const [north,south]=indexes;
  await Promise.all([compare(north,south),compare(south,north)]);
  // Vary one dictionary's frequency only and replay the identical requests.
  await add(south,++south.count);
  await Promise.all([compare(south,north),compare(north,south)]);
}

try{
  writeFileSync(grants,admin+' admin\n'+indexes.map(i=>i.token+' read:'+i.name+'\n').join(''),{mode:0o600});
  const child=spawn(resolve(process.argv[2]),['--bind','127.0.0.1:0','--auth-file',grants,'--data',join(root,'data')],
    {stdio:['ignore','pipe','ignore'],timeout:30000,killSignal:'SIGKILL'});
  const stopped=once(child,'close');
  try{
    const lines=createInterface({input:child.stdout});
    const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
    lines.close();
    const base=/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/.exec(line)?.[1];
    assert.ok(base,'missing loopback address');
    await verify(base);
    console.log(checks,'reader isolation requests passed for hits, counts, suggestions, cache headers and errors.');
  }finally{child.kill('SIGTERM');await stopped}
}finally{rmSync(root,{recursive:true,force:true})}
