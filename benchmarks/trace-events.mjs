import {withReader} from './private-reader.mjs';
import assert from 'node:assert/strict';
import {traceEvents} from '../tools/trace-events.mjs';

const encode=events=>Buffer.from(JSON.stringify(events));
const a='0'.repeat(31)+'1', b='0'.repeat(31)+'2', span='0'.repeat(15)+'a';
const first={event_id:'001',kind:'span',trace_id:a,span_id:span,
  timestamp:'2024-02-29T15:00:00.001Z',message:'checkout'};
const log={...first,event_id:'002',kind:'log',message:'Café\nreceived "items"'};
const other={...first,event_id:'003',trace_id:b};
const rows=[log,other,first];
const {mapping,ndjson,lookup}=traceEvents(encode(rows));
assert.deepEqual(mapping,{mappings:{properties:{
  event_id:{type:'keyword'},kind:{type:'keyword'},trace_id:{type:'keyword'},
  span_id:{type:'keyword'},'@timestamp':{type:'date'},message:{type:'text'}
}}});
const lines=ndjson.split('\n');
assert.equal(lines.pop(),'');
assert.equal(lines.length,2*rows.length);
const sources=rows.map(({timestamp,...fields},i)=>{
  assert.deepEqual(JSON.parse(lines[2*i]),{index:{_id:fields.event_id}});
  const source=JSON.parse(lines[2*i+1]);
  assert.deepEqual(source,{...fields,'@timestamp':timestamp});
  return source;
});
for(const [id,expected] of [[a,['002','001']],[b,['003']]]){
  const {index,body}=lookup('events',id,span);
  assert.equal(index,'events');
  assert.equal(body.size,100);
  const filters=body.query.bool.filter;
  assert.deepEqual(filters,[{term:{trace_id:id}},{term:{span_id:span}}]);
  const matches=sources.filter(row=>filters.every(({term})=>
    Object.entries(term).every(([key,value])=>row[key]===value)));
  assert.deepEqual(matches.map(row=>row.event_id),expected);
}
assert.throws(()=>lookup('events',a,'bad'));
assert.throws(()=>lookup('events','0'.repeat(32),span));
const batch=Array.from({length:100},(_,i)=>({...log,event_id:String(100+i)}));
assert.equal(traceEvents(encode([first,...batch.slice(1)])).ndjson.split('\n').length,201);
const invalid=[
  [],[log,other],[first,{...log,event_id:first.event_id}],[first,{...first,event_id:'005'}],
  [first,{...log,span_id:'000000000000000b'}],[first,...batch],
  ...[{kind:'metric'},{event_id:1},{event_id:'bad id'},{message:undefined},
      {trace_id:'0'.repeat(32)},{span_id:span.toUpperCase()},{span_id:'0'.repeat(16)},
      {timestamp:'2023-02-29T15:00:00.001Z'},{timestamp:'2024-02-29T15:00:00Z'},
      {message:'x'.repeat(4097)},{message:'\ud800'},{extra:'secret'}].map(change=>[{...first,...change}])
].map(encode);
invalid.push(Buffer.from(JSON.stringify([first]).replace('"kind":','"kind":"secret","kind":')),
  Buffer.from([255]),Buffer.from('secret'),Buffer.alloc(1024*1024+1,32));
for(const bytes of invalid)assert.throws(()=>traceEvents(bytes),{message:'Invalid trace event projection'});
console.log('Trace events: 3 records, 2 scoped lookups, 100-row boundary,',invalid.length,'refusals passed');

if(process.argv[2])await withReader(process.argv[2],'events',async({admin,reader,send})=>{
  assert.equal((await send(admin,'PUT','/events',mapping)).status,200);
  const bulk=await send(admin,'POST','/events/_bulk?refresh=true',ndjson);
  assert.equal(bulk.status,200);
  assert.equal(bulk.body.errors,false);
  assert.deepEqual(bulk.body.items.map(x=>x.index._id),rows.map(x=>x.event_id));
  for(const trace of [a,b]){
    const {index,body}=lookup('events',trace,span);
    const reply=await send(reader,'POST','/'+index+'/_search',body);
    assert.equal(reply.status,200);
    const expected=sources.filter(x=>x.trace_id===trace);
    assert.equal(reply.body.hits.total.value,expected.length);
    assert.deepEqual(Object.fromEntries(reply.body.hits.hits.map(h=>[h._id,h._source])),
      Object.fromEntries(expected.map(x=>[x.event_id,x])));
    assert.equal((await send(reader,'POST','/other/_search',body)).status,403);
  }
  console.log('Private reader verified the trace pairs, source timestamps, IDs and denied index.');
});
