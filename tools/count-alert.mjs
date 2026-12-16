// Local state only. The caller supplies one authorized, bounded _count reader.
import {countReader,shape} from './count-reader.mjs';

export function countAlert(spec,params,settings){
  shape(settings,'threshold','recoverAt');
  const {threshold,recoverAt}=settings;
  if(!Number.isSafeInteger(threshold) || !Number.isSafeInteger(recoverAt) ||
    recoverAt<0 || recoverAt>=threshold)throw new TypeError('Invalid count alert thresholds');
  const measure=countReader(spec,params);
  let active=false, busy=false;
  return async read=>{
    if(busy)return {event:'unknown',active};
    busy=true;
    try{
      const count=await measure(read);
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
