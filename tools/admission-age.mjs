// Inspect one complete local adapter output. Never read credentials or make requests.
const states=['fresh','invalid','stale','missing'];
function check(ok){if(!ok)throw new Error()}
async function inspect(){
  const [seconds,...extra]=process.argv.slice(2);
  check(!extra.length && /^[1-9]\d{0,8}$/.test(seconds));
  const chunks=[];
  let size=0;
  for await(const chunk of process.stdin){
    size+=chunk.length;
    check(size<=4096);
    chunks.push(chunk);
  }
  const text=new TextDecoder('utf-8',{fatal:true}).decode(Buffer.concat(chunks));
  const key='rustsearch_admission_observed_seconds';
  if(!text.includes(key))return 3;
  const lines=text.split('\n');
  check(lines.pop()==='');
  const stamp=lines.pop();
  check(lines.pop()==='# TYPE '+key+' gauge' && lines.every(line=>!line.includes(key)));
  check(stamp.startsWith(key+' '));
  const value=stamp.slice(key.length+1);
  check(/^[1-9]\d{0,11}$/.test(value));
  const age=Math.floor(Date.now()/1000)-Number(value);
  check(age>=0);
  return age>Number(seconds)?2:0;
}
const timeout=setTimeout(()=>process.stdin.destroy(new Error()),3000);
try{
  process.exitCode=await inspect();
}catch{
  process.exitCode=1;
}finally{
  clearTimeout(timeout);
  process.stdout.write(states[process.exitCode]+'\n');
}
