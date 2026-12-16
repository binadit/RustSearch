import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

// Keep a scoped read. Analysis results stay inside the client.
const rules=['pc => computer','notebook => laptop'];
for(const [position,port] of process.argv.slice(2).entries()){
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && +port<=65535 && position<=1);
  const native=position===1;
  const url='http://127.0.0.1:'+port+'/syn-'+randomUUID();
  async function call(method,path,body,status=200){
    const res=await fetch(url+path,{method,headers:{'content-type':'application/json'},
      body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(15000)});
    assert.equal(res.status,status,method+' '+path+' got '+res.status);
    return res.json();
  }
  const synonyms={type:'synonym',synonyms:rules};
  const mapping={mappings:{properties:{title:{type:'text'},active:{type:'boolean'},sku:{type:'keyword'}}}};
  if(native)mapping.settings={analysis:{filter:{aliases:synonyms},analyzer:{
    expanded:{type:'custom',tokenizer:'standard',filter:['lowercase','aliases']}
  }}};
  await call('PUT','',mapping);
  try{
    const rows=[['black computer',true],['black laptop',true],['blue computer',true],['black computer',false],['pc cable',true]];
    for(const [id,[title,active]] of rows.entries()){
      await call('PUT','/_create/'+id+'?refresh=true',{title,active,sku:id===0?'PC':'other'},201);
    }
    const ids=async query=>{
      const {hits}=await call('POST','/_search',{query:{bool:{must:query,filter:{term:{active:true}}}}});
      return hits.hits.map(hit=>hit._id).sort();
    };
    for(const [text,expected] of [['black PC',['0']],['PC',['0','2']],['black Notebook',['1']],['blue notebook',[]]]){
      const {tokens}=await call('POST','/_analyze',{tokenizer:'standard',filter:['lowercase',synonyms],text});
      const canonical=tokens.map(t=>t.token).join(' ');
      assert.deepEqual(await ids({match:{title:{query:canonical,operator:'and'}}}),expected);
      if(native)assert.deepEqual(await ids({match:{title:{query:text,operator:'and',analyzer:'expanded'}}}),expected);
    }
    assert.deepEqual(await ids({match:{title:'PC'}}),['4']);
    assert.deepEqual(await ids({term:{sku:'PC'}}),['0']);
    console.log(port,'4 scoped synonym searches plus unchanged plain match and exact SKU passed',native?'and 4 native analyzer references':'');
  }finally{await call('DELETE','')}
}
