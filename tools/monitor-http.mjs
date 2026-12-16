import {constants,openSync,fstatSync,readSync,closeSync} from 'node:fs';
import {request} from 'node:http';

function check(ok){if(!ok)throw new Error()}

export function credential(file){
  check(constants.O_NOFOLLOW && constants.O_NONBLOCK && !process.env.NODE_DEBUG && !process.env.NODE_DEBUG_NATIVE);
  const fd=openSync(file,constants.O_RDONLY|constants.O_NOFOLLOW|constants.O_NONBLOCK);
  try{
    const before=fstatSync(fd,{bigint:true});
    check(before.isFile() && before.uid===BigInt(process.getuid()) && before.nlink===1n
      && (before.mode&0o7777n)===0o600n && [64n,65n].includes(before.size));
    const raw=Buffer.alloc(66);
    const n=readSync(fd,raw,0,raw.length,null);
    const after=fstatSync(fd,{bigint:true});
    check(BigInt(n)===before.size && after.size===before.size && after.ctimeNs===before.ctimeNs);
    const text=raw.toString('latin1',0,n);
    check(/^[0-9a-f]{64}\n?$/.test(text));
    return text.slice(0,64);
  }finally{closeSync(fd)}
}

export function readMonitor(port,token,path,validate){
  check(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  check(path==='/_rustsearch/admission' || path==='/_rustsearch/replication');
  return new Promise((resolve,reject)=>{
    const req=request({hostname:'127.0.0.1',port,agent:false,path,
      method:'GET',headers:{authorization:'Bearer '+token,accept:'application/json'},
      signal:AbortSignal.timeout(3000),maxHeaderSize:8192},res=>{
      const fail=()=>{res.destroy();reject(new Error())};
      res.on('error',reject);
      if(res.statusCode!==200 || res.headers['content-encoding']
        || res.headers['content-type']?.split(';')[0].trim().toLowerCase()!=='application/json')return fail();
      const parts=[];
      let length=0;
      res.on('data',part=>{
        length+=part.length;
        if(length>4096)return fail();
        parts.push(part);
      });
      res.on('end',()=>{
        try{check(res.complete);resolve(validate(Buffer.concat(parts)))}
        catch{reject(new Error())}
      });
    });
    req.on('error',reject).end();
  });
}
