// Fixed local search plans. Parameters fill typed scalar values only.
function check(ok){
  if(!ok) throw new TypeError('Invalid search template or parameters');
}

function record(value,limit){
  check(value && typeof value==='object' &&
    [Object.prototype,null].includes(Object.getPrototypeOf(value)));
  const names=Reflect.ownKeys(value);
  check(names.length>0 && names.length<=limit);
  const fields=new Map();
  for(const name of names){
    const descriptor=Object.getOwnPropertyDescriptor(value,name);
    check(typeof name==='string' && /^[A-Za-z][A-Za-z0-9_]{0,63}$/.test(name) &&
      descriptor?.enumerable && Object.hasOwn(descriptor,'value'));
    fields.set(name,descriptor.value);
  }
  return fields;
}

export function searchTemplate(spec){
  const plan=record(spec,3);
  const index=plan.get('index'), size=plan.get('size');
  check(typeof index==='string' && /^[a-z][a-z0-9_-]{0,63}$/.test(index));
  check(Number.isInteger(size) && size>=1 && size<=100);
  const fields=record(plan.get('fields'),8);
  for(const type of fields.values())check(['match','keyword','boolean','lte'].includes(type));

  return params=>{
    const values=record(params,fields.size);
    check(values.size===fields.size);
    const must=[],filter=[];
    for(const [name,type] of fields){
      const value=values.get(name);
      if(type==='lte')check(Number.isSafeInteger(value));
      else if(type==='boolean')check(typeof value==='boolean');
      else check(typeof value==='string' && value.length<=256 && value.isWellFormed() &&
          value.trim().length>0 && Buffer.byteLength(value)<=256);
      if(type==='match')must.push({match:{[name]:{query:value,operator:'and'}}});
      else if(type==='lte')filter.push({range:{[name]:{lte:value}}});
      else filter.push({term:{[name]:value}});
    }
    const bool={};
    if(must.length)bool.must=must;
    if(filter.length)bool.filter=filter;
    return {index,body:{size,query:{bool}}};
  };
}
