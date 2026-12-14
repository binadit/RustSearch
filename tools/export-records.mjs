// Exhaust this generator before trusting any yielded records. The trailing
// manifest and final file identity are verified only after the last yield.
import { createHash } from 'node:crypto';
import { constants, openSync, fstatSync, readSync, closeSync } from 'node:fs';

const maxLine = 1024 * 1024, maxBytes = 256 * maxLine;
function check(ok) { if (!ok) throw new Error(); }
function* lines(fd) {
  const buf = Buffer.allocUnsafe(maxLine);
  let length = 0, bytes = 0;
  const decoder = new TextDecoder('utf-8',{fatal:true,ignoreBOM:true});
  for (;;) {
    const n = readSync(fd,buf,length,buf.length-length,null);
    if (!n) { check(length===0); return; }
    bytes += n;
    check(bytes<=maxBytes);
    let start = 0;
    for (let i=length;i<length+n;i++) {
      if (buf[i]!==10) continue;
      yield decoder.decode(buf.subarray(start,i));
      start = i+1;
    }
    length += n;
    buf.copy(buf,0,start,length);
    length -= start;
    check(length<maxLine);
  }
}
export function* records(path) {
  check(constants.O_NOFOLLOW && constants.O_NONBLOCK);
  const fd = openSync(path,constants.O_RDONLY|constants.O_NOFOLLOW|constants.O_NONBLOCK);
  try {
    const before = fstatSync(fd,{bigint:true});
    check(before.isFile() && before.size<=maxBytes);
    const digest = createHash('sha256');
    let previous = '', count = 0, complete = false;
    for (const line of lines(fd)) {
      check(!complete);
      if (line.startsWith('{"format":')) {
        check(line===JSON.stringify({format:'rustsearch-export-v1',count,sha256:digest.digest('hex')}));
        complete = true;
        continue;
      }
      check(++count<=100000);
      const {_id,_source,sha256} = JSON.parse(line,(_,v,ctx) =>
        typeof v==='number' ? JSON.rawJSON(ctx.source) : v);
      check(typeof _id==='string' && /^[A-Za-z0-9][A-Za-z0-9._:-]{0,511}$/.test(_id) && previous<_id);
      check(_source && typeof _source==='object' && !Array.isArray(_source) && !JSON.isRawJSON(_source));
      check(line===JSON.stringify({_id,_source,sha256}));
      const source=JSON.stringify(_source);
      check(sha256===createHash('sha256').update(source).digest('hex'));
      digest.update(line).update('\n');
      previous = _id;
      yield {id:_id,sha256,source};
    }
    const after = fstatSync(fd,{bigint:true});
    check(complete && before.size===after.size && before.ctimeNs===after.ctimeNs);
  } finally { closeSync(fd); }
}
