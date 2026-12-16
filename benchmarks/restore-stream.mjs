// One synthetic snapshot per direction, on a private trusted byte stream.
// The digest checks transfer integrity. Authentication belongs to the transport.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {mkdirSync} from 'node:fs';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';

const limit=1<<20;
function tool(name,args,input){
  const script=fileURLToPath(new URL('../tools/'+name+'-rs2.mjs',import.meta.url));
  const result=spawnSync(process.execPath,[script,...args],{input,timeout:20000,maxBuffer:limit});
  assert.equal(result.status,0,name+' '+args[0]+' failed');
  return args[0]==='send'?result.stdout:JSON.parse(result.stdout);
}

export function pack(work,file){
  const store=join(work,'outgoing');
  mkdirSync(store);
  const {manifest}=tool('backup',['save',file,store]);
  const data=tool('transfer',['send',store,manifest]).toString('base64');
  return {manifest,data};
}

export function unpack(work,file,{manifest,data}){
  assert.match(manifest,/^[a-f0-9]{64}$/);
  const store=join(work,'incoming');
  mkdirSync(store);
  const bytes=Buffer.from(data,'base64');
  assert.ok(bytes.toString('base64')===data);
  const receipt=tool('transfer',['receive',store,manifest],bytes);
  assert.equal(receipt.manifest,manifest);
  const result=tool('backup',['restore',store,manifest,file]);
  assert.equal(result.bytes,bytes.length);
  return result.sha256;
}

export function send(stream,value){
  const line=JSON.stringify(value)+'\n';
  assert.ok(Buffer.byteLength(line)<=limit);
  return new Promise((ok,fail)=>stream.write(line,err=>err?fail(err):ok()));
}

// Each side waits for its peer before sending the next frame.
export async function receive(stream){
  const chunks=[];
  let size=0;
  const deadline=setTimeout(()=>stream.destroy(new Error('peer deadline')),90000);
  try{
    for await(const chunk of stream.iterator({destroyOnReturn:false})){
      size+=chunk.length;
      assert.ok(size<=limit,'oversized peer frame');
      chunks.push(chunk);
      if(chunk.includes(10)){
        assert.equal(chunk.indexOf(10),chunk.length-1);
        return JSON.parse(Buffer.concat(chunks).toString('utf8'));
      }
    }
    throw new Error('incomplete peer frame');
  }finally{clearTimeout(deadline)}
}
