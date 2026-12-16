import {randomUUID} from 'node:crypto';
import assert from 'node:assert/strict';

for(const [position,port] of process.argv.slice(2).entries()){
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && +port<=65535 && position<=1);
  const native=position===1;
  const url='http://127.0.0.1:'+port+'/family-'+randomUUID();
  async function call(method,path,body,status=200){
    const res=await fetch(url+path,{method,headers:{'content-type':'application/json'},
      body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(15000)});
    assert.equal(res.status,status,method+' '+path+' got '+res.status);
    return res.json();
  }
  const properties={state:{type:'keyword'},relation:{type:'keyword'},parent_id:{type:'keyword'}};
  if(native)properties.link={type:'join',relations:{parent:'child'}};
  await call('PUT','',{mappings:{properties}});
  try{
    async function add(id,state,parent){
      const relation=parent?'child':'parent';
      const row={relation,state,parent_id:parent};
      if(native)row.link=parent?{name:'child',parent}:relation;
      await call('PUT','/_create/'+id+'?refresh=true'+(native?'&routing='+(parent??id):''),row,201);
    }
    await add('p','live'); await add('q','past');
    await add('a','new','p'); await add('b','old','p'); await add('c','new','q');
    await add('d','new','p'); await add('e','new','missing');
    const child=state=>({has_child:{type:'child',query:{term:{state}}}});
    const parent=state=>({has_parent:{parent_type:'parent',query:{term:{state}}}});
    let count=0;
    async function check(query,ids){
      const {hits}=await call('POST','/_search',{query});
      assert.equal(hits.total.value,ids.length);
      assert.deepEqual(hits.hits.map(h=>h._id).sort(),ids);
      count++;
    }
    await check(child('new'),['p','q']);
    await check(child('old'),['p']);
    await check(parent('live'),['a','b','d']);
    await check(parent('past'),['c']);
    await check(parent('new'),[]);
    await check({bool:{filter:[parent('live'),{term:{state:'new'}}]}},['a','d']);
    await call('DELETE','/_doc/p?refresh=true'+(native?'&routing=p':''));
    await check(parent('live'),[]);
    await check(child('new'),['q']);
    console.log(port,count,'relationship queries passed');
  }finally{await call('DELETE','')}
}
