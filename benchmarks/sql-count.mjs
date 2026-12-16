// Offline comparison. Only fixed synthetic queries below reach SQLite.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {DatabaseSync} from 'node:sqlite';

const cases=[];
const args=['tickets','state','region','code'];
function run(input,status=2,argv=args){
  const child=spawnSync(process.execPath,['tools/sql-count.mjs',...argv],{
    input,encoding:'utf8',timeout:5000
  });
  assert.equal(child.status,status);
  if(status){
    assert.equal(child.stdout,'');
    const lang=argv[0]==='--ppl'?'PPL':'SQL';
    assert.equal(child.stderr,status===1?'Invalid '+lang+' input or arguments\n':'Manual '+lang+' review required\n');
  }else{
    assert.equal(child.stderr,'');
    return JSON.parse(child.stdout);
  }
}
const prefix='SELECT COUNT(*) FROM tickets WHERE ';
const ppl=where=>'source=tickets | where '+where+' | stats count()\n';
const pplArgs=['--ppl',...args];
const rows=[
  {state:'open',region:'north',code:'001'},
  {state:'open',region:'south',code:'1'},
  {state:'Open',region:'north',code:'001'},
  {state:'closed',region:'north',code:'x AND y'},
  {state:'open',region:null},
  {state:'open'}
];
const database=new DatabaseSync(':memory:');
try{
  database.exec('CREATE TABLE tickets (state TEXT, region TEXT, code TEXT)');
  const insert=database.prepare('INSERT INTO tickets VALUES (?,?,?)');
  for(const row of rows)insert.run(row.state,row.region??null,row.code??null);
  for(const [where,expected] of [
    ["state='open'",4],
    ["region = 'north' AND state = 'open'",1],
    ["state = 'open' AND region = 'north'",1],
    ["code='001'",2],
    ["code='1'",1],
    ["code='x AND y'",1],
    ["state='open' AND region='north' AND code='1'",0],
    ["state='open' AND region='south' AND code='1'",1]
  ]){
    const sql=prefix+where+';\n';
    assert.equal(Object.values(database.prepare(sql).get())[0],expected);
    const candidate=run(sql,0);
    const {filter}=candidate.body.query.bool;
    assert.deepEqual(candidate,{index:'tickets',body:{query:{bool:{filter}}}});
    const count=rows.filter(row=>filter.every(({term})=>{
      const [[field,value]]=Object.entries(term);
      return row[field]===value;
    })).length;
    assert.equal(count,expected);
    const pipeline=run(ppl(where),0,pplArgs);
    assert.deepEqual(pipeline,candidate);
    cases.push({candidate,expected},{candidate:pipeline,expected});
  }
}finally{database.close()}
assert.deepEqual(run(prefix+"state='open'",0),
  {index:'tickets',body:{query:{bool:{filter:[{term:{state:'open'}}]}}}});
const fields=Array.from({length:9},(_,i)=>'f'+i);
const eightWhere=fields.slice(0,8).map(f=>f+"='ok'").join(' AND ');
const eight=prefix+eightWhere;
assert.equal(run(eight,0,['tickets',...fields.slice(0,8)]).body.query.bool.filter.length,8);
run(eight+" AND f8='ok'",2,['tickets',...fields.slice(0,8)]);
const eightArgs=['--ppl','tickets',...fields.slice(0,8)];
assert.equal(run(ppl(eightWhere),0,eightArgs).body.query.bool.filter.length,8);
run(ppl(eightWhere+" AND f8='ok'"),2,eightArgs);
for(const where of ["state = NULL","region IS NULL","state=''","state=' '","state=1","state='open' OR region='south'",
  "state='open' AND state='closed'","state='open'; SELECT 1","state='open' -- ignored","state='open' GROUP BY state",
  "state='open' LIMIT 1","state!='open'","state='o''pen'","state='a\\b'","state='open' AND secret='PRIVATE'",
  "state='open' AND","state='open'\0","state='"+"z".repeat(257)+"'"]){
  run(prefix+where);
  run(ppl(where),2,pplArgs);
}
const pipeline=ppl("state='open' and region='north'");
assert.deepEqual(run(pipeline,0,pplArgs),run(prefix+"state='open' AND region='north'",0));
run(pipeline);
run(prefix+"state='open'",2,pplArgs);
for(const text of [pipeline.replace('tickets','private'),pipeline.replace('tickets','tickets*'),
  pipeline.replace('where','filter'), pipeline.replace('count()','count(code)'),
  pipeline.replace('count()','count(*)'),pipeline+' | head 1',pipeline+' by state',pipeline+';',
  "source=tickets | stats count()",ppl("state='open' | fields state")])run(text,2,pplArgs);
run('PRIVATE'.repeat(650),1,pplArgs);
run(Buffer.from([0xff]),1,pplArgs);
run(pipeline,1,['--ppl','tickets']);
for(const sql of ["SELECT COUNT(*) FROM tickets",prefix.replace('tickets','other')+"state='open'",
  prefix.replace('*','region')+"state='open'",prefix.replace('tickets','tickets JOIN users')+"state='open'"])run(sql);
run('PRIVATE'.repeat(650),1);
run(Buffer.from([0xff]),1);
for(const argv of [[],['tickets'],['*','state'],['tickets','state','state'],['tickets',...fields]])run(prefix+"state='PRIVATE'",1,argv);
console.log('SQL and PPL count candidates matched 8 SQLite counts each. Scope, syntax and input checks passed.');

if(process.argv[2]){
  const {spawn}=await import('node:child_process');
  const {randomBytes}=await import('node:crypto');
  const {once}=await import('node:events');
  const {mkdtempSync,rmSync,writeFileSync}=await import('node:fs');
  const {tmpdir}=await import('node:os');
  const {join}=await import('node:path');
  const {createInterface}=await import('node:readline');
  const dir=mkdtempSync(join(tmpdir(),'sql-count-'));
  const admin=randomBytes(32).toString('hex'), reader=randomBytes(32).toString('hex');
  try{
    const grants=join(dir,'grants');
    writeFileSync(grants,admin+' admin\n'+reader+' read:tickets\n',{mode:0o600});
    const cli=spawn(process.argv[2],['--data',join(dir,'data'),'--auth-file',grants,'--bind','127.0.0.1:0'],
      {stdio:['ignore','pipe','ignore'],timeout:60000});
    const closed=once(cli,'close');
    try{
      const lines=createInterface({input:cli.stdout});
      const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
      lines.close();
      const base=/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/.exec(line)?.[1];
      assert.ok(base);
      async function send(key,method,path,body,status=200){
        const res=await fetch(base+path,{method,body:JSON.stringify(body),redirect:'error',
          signal:AbortSignal.timeout(5000),headers:{authorization:'Bearer '+key,'content-type':'application/json'}});
        assert.equal(res.status,status,path);
        return res.ok ? res.json() : res.text();
      }
      const properties=Object.fromEntries(args.slice(1).map(name=>[name,{type:'keyword'}]));
      await send(admin,'PUT','/tickets',{mappings:{properties}});
      for(const [i,row] of rows.entries()){
        await send(admin,'PUT','/tickets/_doc/'+i+'?refresh=true',row,201);
      }
      for(const {candidate,expected} of cases){
        const result=await send(reader,'POST','/'+candidate.index+'/_count',candidate.body);
        assert.equal(result.count,expected);
      }
      await send(reader,'POST','/other/_count',cases[0].candidate.body,403);
      console.log('Private RustSearch reader matched 8 SQL and 8 PPL counts and refused another index.');
    }finally{cli.kill();await closed}
  }finally{rmSync(dir,{recursive:true,force:true})}
}
