import {constants,openSync,fstatSync,readSync,closeSync} from 'node:fs';
import {request} from 'node:https';
import {X509Certificate} from 'node:crypto';
import {parseResponse} from './export-json.mjs';

function check(value) { if (!value) throw new Error(); }

// Resolve authority once. Never route credentials through an environment proxy
// or a redirect. The caller supplies only the port and fixed API paths.
export function authenticatedSource(path) {
  check(constants.O_NOFOLLOW && constants.O_NONBLOCK && !process.env.NODE_DEBUG);
  const fd=openSync(path,constants.O_RDONLY|constants.O_NOFOLLOW|constants.O_NONBLOCK);
  let credentials;
  try {
    const file=fstatSync(fd,{bigint:true});
    check(file.isFile() && file.uid===BigInt(process.getuid()) && (file.mode&0o777n)===0o600n);
    check(file.size>0n && file.size<=65536n);
    const bytes=Buffer.alloc(Number(file.size)+1);
    let at=0;
    while (at<bytes.length) {
      const n=readSync(fd,bytes,at,bytes.length-at);
      if (!n) break;
      at+=n;
    }
    const after=fstatSync(fd,{bigint:true});
    check(at===bytes.length-1 && after.size===file.size && after.ctimeNs===file.ctimeNs);
    credentials=parseResponse(bytes.subarray(0,at),1,16);
  } finally { closeSync(fd); }
  check(Object.keys(credentials).sort().join(',')==='ca,password,username');
  const {username,password,ca}=credentials;
  check(typeof username==='string' && /^[A-Za-z0-9._-]{1,128}$/.test(username));
  check(typeof password==='string' && password.length>0 && password.length<=1024 && !/[\x00-\x1f\x7f]/.test(password));
  check(typeof ca==='string' && /^-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\r\n]+-----END CERTIFICATE-----\s*$/.test(ca));
  const trust=new X509Certificate(ca).toString();
  const authorization='Basic '+Buffer.from(username+':'+password).toString('base64');
  return (options,callback)=>request({...options,hostname:'127.0.0.1',agent:false,
    ca:trust,minVersion:'TLSv1.2',rejectUnauthorized:true,
    headers:{...options.headers,authorization}},callback);
}
