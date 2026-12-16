// Fixed report on one idle index. Publish only after every row succeeds.
import {countReader} from './count-reader.mjs';

export function countReport(spec,rows){
  if(!rows || ![Object.prototype,null].includes(Object.getPrototypeOf(rows))){
    throw new TypeError('Expected named rows');
  }
  const names=Reflect.ownKeys(rows);
  if(!names.length || names.length>32 ||
    !names.every(name=>typeof name==='string' && /^[a-z][a-z0-9_]{0,63}$/.test(name))){
    throw new TypeError('Invalid count report rows');
  }
  const plan=names.sort().map(name=>{
    const field=Object.getOwnPropertyDescriptor(rows,name);
    if(!field.enumerable || !Object.hasOwn(field,'value'))throw new TypeError('Invalid row');
    return {name,measure:countReader(spec,field.value)};
  });
  const index=spec.index;
  return async read=>{
    const result=[];
    try{
      for(const {name,measure} of plan)result.push({name,count:await measure(read)});
      return {index,rows:result};
    }catch{
      throw new Error('Count report unavailable');
    }
  };
}
