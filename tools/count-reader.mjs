import {searchTemplate} from './search-template.mjs';

export function shape(value,...keys){
  if(!value || ![Object.prototype,null].includes(Object.getPrototypeOf(value)) ||
    Reflect.ownKeys(value).length!==keys.length ||
    !keys.every(key=>Object.hasOwn(Object.getOwnPropertyDescriptor(value,key)??{},'value'))){
    throw new TypeError('Invalid count record');
  }
}

export function measurement(reply){
  shape(reply,'status','body');
  if(reply.status!==200)return null;
  shape(reply.body,'count','_shards');
  const {count,_shards:shards}=reply.body;
  shape(shards,'total','successful','failed');
  if(shards.total!==1 || shards.successful!==1 || shards.failed!==0)return null;
  return Number.isSafeInteger(count) && count>=0 ? count : null;
}

// Capture the validated request once. The caller provides scoped transport.
export function countReader(spec,params){
  shape(spec,'index','fields');
  const {index,body:{query}}=searchTemplate({index:spec.index,fields:spec.fields,size:1})(params);
  if(index==='healthz' || Object.values(spec.fields).some(type=>type!=='keyword')){
    throw new TypeError('Expected an index and keyword fields');
  }
  return async read=>{
    const count=measurement(await read({index,body:{query:structuredClone(query)}}));
    if(count===null)throw new TypeError('Incomplete count');
    return count;
  };
}
