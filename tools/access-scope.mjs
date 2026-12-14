// Common bounded JSON inventory reader and binary access comparisons.
import {constants,openSync,fstatSync,lstatSync,readSync,closeSync} from 'node:fs';
import {parseResponse} from './export-json.mjs';

function check(value) { if (!value) throw new Error(); }
export function inventory(path,privateFile=false) {
  check(constants.O_NOFOLLOW && constants.O_NONBLOCK);
  const original=lstatSync(path,{bigint:true});
  check(original.isFile() && original.size>0n && original.size<=1048576n);
  const fd=openSync(path,constants.O_RDONLY|constants.O_NOFOLLOW|constants.O_NONBLOCK);
  try {
    const file=fstatSync(fd,{bigint:true});
    check(file.isFile() && file.dev===original.dev && file.ino===original.ino && file.size===original.size);
    if (privateFile) check(file.uid===BigInt(process.getuid()) && (file.mode&0o7777n)===0o600n);
    const bytes=Buffer.alloc(Number(file.size)+1);
    let at=0;
    while (at<bytes.length) {
      const n=readSync(fd,bytes,at,bytes.length-at);
      if (!n) break;
      at+=n;
    }
    const after=fstatSync(fd,{bigint:true});
    check(at===bytes.length-1 && after.size===file.size && after.ctimeNs===file.ctimeNs && after.mtimeNs===file.mtimeNs);
    return parseResponse(bytes.subarray(0,at),3,196608);
  } finally { closeSync(fd); }
}

export function exactKeys(value,keys) {
  check(value && typeof value==='object' && !Array.isArray(value) &&
    Object.keys(value).length===keys.length && keys.every(k=>Object.hasOwn(value,k)));
}

export function compareDecision(counts,source,target) {
  check(typeof source==='boolean' && typeof target==='boolean');
  if (source!==target) counts[target?'gained':'lost']++;
}
