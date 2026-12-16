// Fixed virtual shards and highest-random-weight placement. No network or election.
import {createHash} from 'node:crypto';
import {measurement} from './count-reader.mjs';
import {isDeepStrictEqual} from 'node:util';
import {parseResponse} from './export-json.mjs';

const plans=new WeakMap();
const hash=text=>createHash('sha256').update(text).digest();
function requireValid(value){
  if(!value)throw new TypeError('Invalid shard layout or document ID');
}

export function shardPlan(names,shards,copies){
  requireValid(Array.isArray(names) && names.length>=1 && names.length<=32);
  requireValid(Number.isInteger(shards) && shards>=1 && shards<=4096 && (shards&(shards-1))===0);
  requireValid(Number.isInteger(copies) && copies>=1 && copies<=names.length);
  const nodes=Array.from(names);
  requireValid(new Set(nodes).size===nodes.length &&
    nodes.every(x=>typeof x==='string' && /^[a-z][a-z0-9-]{0,31}$/.test(x)));
  const placements=Array.from({length:shards},(_,shard)=>{
    const scores=nodes.map(node=>({node,weight:hash('place-v1:'+shard+':'+node)}));
    scores.sort((a,b)=>Buffer.compare(b.weight,a.weight) || (a.node<b.node?-1:a.node>b.node?1:0));
    return Object.freeze(scores.slice(0,copies).map(x=>x.node));
  });
  const result=Object.freeze({
    route(id){
      requireValid(typeof id==='string' && id.length>0 && id.length<=512 &&
        id.isWellFormed() && Buffer.byteLength(id)<=512);
      const shard=hash('route-v1:'+id).readUInt32BE()&(shards-1);
      return {shard,nodes:placements[shard]};
    },
    changes(next){
      const target=plans.get(next);
      requireValid(target?.length===shards);
      const changes=[];
      for(const [shard,before] of placements.entries()){
        const after=target[shard];
        if(before.length!==after.length || before.some((n,i)=>n!==after[i])){
          changes.push({shard,before,after});
        }
      }
      return changes;
    }
  });
  plans.set(result,placements);
  return result;
}

function safeNumber(key,value,context){
  if(typeof value==='number')requireValid(Number.isSafeInteger(value) && context.source===String(value));
  return value;
}

// All assigned copies must agree. Only the caller knows the authorized transports.
export async function readCopies(plan,index,ids,read){
  try{
    requireValid(plans.has(plan) && typeof index==='string' && /^[a-z][a-z0-9_-]{0,63}$/.test(index) && index!=='healthz');
    requireValid(Array.isArray(ids) && ids.length>=1 && ids.length<=256);
    const order=Array.from(ids);
    requireValid(new Set(order).size===order.length);
    const batches=new Map(), sources=new Map();
    for(const id of order){
      for(const node of plan.route(id).nodes){
        if(!batches.has(node))batches.set(node,[]);
        batches.get(node).push(id);
      }
    }
    let remaining=16*1024*1024;
    for(const [node,batch] of batches){
      const {status,body}=await read(node,index,{ids:[...batch]});
      requireValid(status===200 && body instanceof Uint8Array && body.byteLength<=4*1024*1024);
      remaining-=body.byteLength;
      requireValid(remaining>=0);
      const response=parseResponse(body,32,200000,safeNumber);
      requireValid(Object.keys(response).length===1 && Array.isArray(response.docs) && response.docs.length===batch.length);
      for(const [i,row] of response.docs.entries()){
        const id=batch[i], source=row._source;
        requireValid(row.found===true && row._index===index && row._id===id && !Object.hasOwn(row,'error'));
        requireValid(source && typeof source==='object' && !Array.isArray(source));
        if(sources.has(id))requireValid(isDeepStrictEqual(source,sources.get(id)));
        else sources.set(id,source);
      }
    }
    return order.map(id=>sources.get(id));
  }catch{
    throw new Error('Shard read incomplete');
  }
}

// A frozen, single-valued numeric shard field is required on every document.
export async function countCopies(plan,index,read){
  try{
    const assignments=plans.get(plan);
    requireValid(assignments && assignments.length*assignments[0].length<=256);
    requireValid(typeof index==='string' && /^[a-z][a-z0-9_-]{0,63}$/.test(index) && index!=='healthz');
    let total=0;
    for(const [shard,nodes] of assignments.entries()){
      let expected;
      for(const node of nodes){
        const body={query:{range:{shard:{gte:shard,lte:shard}}}};
        const n=measurement(await read(node,index,body));
        requireValid(n!==null && (expected===undefined || n===expected));
        expected=n;
      }
      total+=expected;
      requireValid(Number.isSafeInteger(total));
    }
    return total;
  }catch{
    throw new Error('Shard count incomplete');
  }
}
