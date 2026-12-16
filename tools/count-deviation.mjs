// Stateless replay of one complete service-hour against its immediate history.
import {shape} from './count-reader.mjs';
import {countReport} from './count-report.mjs';

function median(values){
  return values.sort((a,b)=>a-b)[Math.floor(values.length/2)];
}

export function countDeviation(target,settings){
  shape(target,'index','service','hour');
  shape(settings,'history','minimum','multiple');
  const {hour,index,service}=target;
  const {history,minimum,multiple}=settings;
  if(![history,minimum,multiple].every(Number.isSafeInteger) ||
    history<3 || history>31 || history%2===0 || minimum<1 || multiple<1){
    throw new TypeError('Invalid deviation settings');
  }
  if(typeof hour!=='string' || !/^20\d\d-\d\d-\d\dT\d\d:00:00Z$/.test(hour) ||
    !Number.isFinite(Date.parse(hour)) || new Date(hour).toISOString()!==hour.slice(0,-1)+'.000Z'){
    throw new TypeError('Expected a UTC hour');
  }
  const end=Date.parse(hour);
  const rows={};
  for(let i=0;i<=history;i++){
    const utc_hour=new Date(end-(history-i)*3600000).toISOString().replace('.000Z','Z');
    rows['h'+String(i).padStart(2,'0')]={service,utc_hour};
  }
  const report=countReport({index,fields:{service:'keyword',utc_hour:'keyword'}},rows);
  return async read=>{
    let result;
    try{result=await report(read)}catch{return {event:'unknown'}}
    const values=result.rows.map(row=>row.count);
    const count=values.pop();
    const center=median(values);
    const mad=median(values.map(value=>Math.abs(value-center)));
    const delta=Math.abs(count-center);
    const unusual=delta>=minimum && BigInt(delta)>=BigInt(multiple)*BigInt(mad);
    const event=unusual ? (count>center?'high':'low') : 'quiet';
    return {event,count,median:center,mad};
  };
}
