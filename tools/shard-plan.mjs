// Fixed virtual shards and highest-random-weight placement. No network or election.
import {createHash} from 'node:crypto';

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
