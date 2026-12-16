// Local state only. The caller supplies one authorized, bounded _count reader.
import {searchTemplate} from './search-template.mjs';

function shape(value,...keys){
  if(!value || ![Object.prototype,null].includes(Object.getPrototypeOf(value)) ||
    Reflect.ownKeys(value).length!==keys.length ||
    !keys.every(key=>Object.hasOwn(Object.getOwnPropertyDescriptor(value,key)??{},'value'))){
    throw new TypeError('Invalid count alert record');
  }
}

function measurement(reply){
  shape(reply,'status','body');
  if(reply.status!==200)return null;
  shape(reply.body,'count','_shards');
  const {count,_shards:shards}=reply.body;
  shape(shards,'total','successful','failed');
  if(shards.total!==1 || shards.successful!==1 || shards.failed!==0)return null;
  return Number.isSafeInteger(count) && count>=0 ? count : null;
}

export function countAlert(spec,params,settings){
  shape(settings,'threshold','recoverAt');
  const {threshold,recoverAt}=settings;
  if(!Number.isSafeInteger(threshold) || !Number.isSafeInteger(recoverAt) ||
    recoverAt<0 || recoverAt>=threshold)throw new TypeError('Invalid count alert thresholds');
  shape(spec,'index','fields');
  const {index,body:{query}}=searchTemplate({index:spec.index,fields:spec.fields,size:1})(params);
  if(index==='healthz' || Object.values(spec.fields).some(type=>type!=='keyword')){
    throw new TypeError('Expected an index and keyword fields');
  }
  let active=false, busy=false;
  return async read=>{
    if(busy)return {event:'unknown',active};
    busy=true;
    try{
      const count=measurement(await read({index,body:{query:structuredClone(query)}}));
      if(count===null)return {event:'unknown',active};
      const next=active ? count>recoverAt : count>=threshold;
      const event=active ? (next?'suppressed':'recovered') : (next?'trigger':'quiet');
      active=next;
      return {event,active};
    }catch{
      return {event:'unknown',active};
    }finally{
      busy=false;
    }
  };
}
