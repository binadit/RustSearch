// Synthetic prediction bodies. No ML plugin or model process participates.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {predictionVector} from '../tools/prediction-vector.mjs';
import {withReader} from './private-reader.mjs';

const [root,binary]=process.argv.slice(2);
assert.ok(root && process.argv.length<=4,'Expected SPEC_ROOT [BINARY]');
for(const [file,expected] of [
  ['namespaces/ml.yaml','aacad1cd3c59352d34b06732f3a350e774be5345eaa43f09b03e19ac97ac16bb'],
  ['schemas/ml._common.yaml','ef96c8f2f153a470132168dfa11c796347d3312e15295b160211d6028d680f44']
]){
  const hash=createHash('sha256').update(readFileSync(join(root,'spec',file))).digest('hex');
  assert.equal(hash,expected,'Review the changed ML contract before running this fixture');
}

const spec={model:'manuals',revision:'1',preprocessing:'plain',dimension:2};
const output={name:'embedding',data_type:'FLOAT32',shape:[2],data:[1,0]};
const result=(...entries)=>({output:entries});
const body=(...entries)=>({inference_results:entries});
const encode=value=>Buffer.from(JSON.stringify(value));
const bytes=data=>encode(body(result({...output,data})));
const {profile,decode}=predictionVector(spec,'embedding');
const query=decode(200,bytes([1,0]));
assert.deepEqual(query,profile.embed([1,0]));
const newer=predictionVector({...spec,revision:'2'},'embedding');
assert.throws(()=>newer.profile.query(query,1));
assert.throws(()=>predictionVector(spec,''));
assert.throws(()=>predictionVector({...spec,dimension:0},'embedding'));
const wide=predictionVector({...spec,dimension:2048},'embedding');
const full=Array(2048).fill(0.25);
assert.deepEqual(wide.decode(200,encode(body(result({...output,shape:[2048],data:full})))),wide.profile.embed(full));

const invalid=[
  body(),body(result(output),result(output)),body(result()),body(result(output,output)),
  {...body(result(output)),error:'PRIVATE'},body({...result(output),status:'failed'}),
  ...[{name:'other'},{data_type:'FLOAT16'},{shape:[1,2]},{shape:[1]},{shape:undefined},
    {byte_buffer:{}},{data:undefined},{data:[0]},{data:[0,1e99]},{data:['0',1]},
    {data:[null,1]}].map(change=>body(result({...output,...change})))
].map(encode);
invalid.push(Buffer.from([255]),Buffer.from('PRIVATE'),Buffer.alloc(131073),
  Buffer.from(bytes([0,1]).toString().replace('"data":','"data":[],"data":')));
for(const input of invalid)assert.throws(()=>decode(200,input),{message:'Invalid prediction response'});
for(const status of [202,403,429,500])assert.throws(()=>decode(status,bytes([1,0])));
console.log('ML specification hashes passed, synthetic FLOAT32 vectors, revision separation and',invalid.length+4,'response refusals.');

if(binary)await withReader(binary,'manuals',async({admin,reader,send})=>{
  const mapping={mappings:{properties:profile.properties}};
  for(const name of ['manuals','other'])assert.equal((await send(admin,'PUT','/'+name,mapping)).status,200);
  for(const [id,point] of [['far',[0,1]],['near',[0.8,0.2]]]){
    assert.equal((await send(admin,'PUT','/manuals/_doc/'+id,decode(200,bytes(point)))).status,201);
  }
  const search=index=>send(reader,'POST','/'+index+'/_search',profile.query(query,2));
  const reply=await search('manuals');
  assert.equal(reply.status,200);
  assert.deepEqual(reply.body.hits.hits.map(hit=>hit._id),['near','far']);
  assert.equal((await search('other')).status,403);
  console.log('Private reader ranked both local points and was denied another index.');
});
