// Offline conversion of a small, operator-projected batch. No partial output.
import {parseResponse} from './export-json.mjs';
import {searchTemplate} from './search-template.mjs';

function check(value){
  if(!value)throw new TypeError('Invalid trace event projection');
}

function pair(trace,span){
  check(typeof trace==='string' && /^[a-f0-9]{32}$/.test(trace) && !/^0+$/.test(trace));
  check(typeof span==='string' && /^[a-f0-9]{16}$/.test(span) && !/^0+$/.test(span));
  return trace+':'+span;
}

function lookup(index,trace_id,span_id){
  pair(trace_id,span_id);
  check(index!=='healthz');
  const fields={trace_id:'keyword',span_id:'keyword'};
  return searchTemplate({index,fields,size:100})({trace_id,span_id});
}

export function traceEvents(bytes){
  check(bytes instanceof Uint8Array && bytes.byteLength<=1024*1024);
  let rows;
  try{rows=parseResponse(bytes,2,3000)}catch{check(false)}
  check(Array.isArray(rows) && rows.length>=1 && rows.length<=100);
  const properties={
    event_id:{type:'keyword'},kind:{type:'keyword'},trace_id:{type:'keyword'},
    span_id:{type:'keyword'},'@timestamp':{type:'date'},message:{type:'text'}
  };
  const ids=new Set(), spans=new Set(), links=new Set();
  const lines=[];
  for(const row of rows){
    check(row && typeof row==='object' && !Array.isArray(row) && Object.keys(row).length===6);
    const {event_id,kind,trace_id,span_id,timestamp,message}=row;
    check(typeof event_id==='string' && /^[a-zA-Z0-9][a-zA-Z0-9._:-]{0,63}$/.test(event_id));
    check(!ids.has(event_id));
    ids.add(event_id);
    check(typeof timestamp==='string' && /^20\d\d-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(timestamp) &&
      Number.isFinite(Date.parse(timestamp)) && new Date(timestamp).toISOString()===timestamp);
    check(typeof message==='string' && message.isWellFormed() && message.trim() && Buffer.byteLength(message)<=4096);
    check(kind==='log' || kind==='span');
    const key=pair(trace_id,span_id);
    if(kind==='span'){
      check(!spans.has(key));
      spans.add(key);
    }else links.add(key);
    lines.push(JSON.stringify({index:{_id:event_id}}),
      JSON.stringify({event_id,kind,trace_id,span_id,'@timestamp':timestamp,message}));
  }
  for(const key of links)check(spans.has(key));
  return {mapping:{mappings:{properties}},ndjson:lines.join('\n')+'\n',lookup};
}
