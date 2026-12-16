// Test adapter for trusted local processes, with no configurable host or URL.
import {createServer} from 'node:https';
import {request} from 'node:http';
import {once} from 'node:events';
import {pipeline} from 'node:stream';

const host='127.0.0.1';
export async function listen({key,cert,port,index='tickets'}){
  if(!Number.isInteger(port)||port<1||port>65535||typeof index!=='string'||
    !/^[a-z][a-z0-9_-]{0,62}$/.test(index)||index==='healthz'||process.env.NODE_DEBUG||process.env.NODE_DEBUG_NATIVE){
    throw new Error('Invalid loopback configuration');
  }
  const paths=new Set(['/'+index+'/_count','/'+index+'/_search']);
  const server=createServer({key,cert,minVersion:'TLSv1.3',maxHeaderSize:8192,handshakeTimeout:5000},
    (req,res)=>{
      res.setHeader('cache-control','no-store');
      res.setHeader('connection','close');
      function fail(status){
        if(!res.headersSent)res.writeHead(status).end();
        else res.destroy();
      }
      const health=req.method==='GET' && req.url==='/healthz';
      if(req.headers.origin!==undefined || req.headers.host!==host+':'+server.address()?.port ||
        (!health && !(req.method==='POST' && paths.has(req.url))))return fail(403);
      const auth=req.headersDistinct.authorization??[];
      if(auth.length>1)return fail(400);
      if(req.headers['transfer-encoding'] || req.headers['content-encoding'])return fail(415);
      const length=Number(req.headers['content-length']??0);
      if(!Number.isSafeInteger(length)||length<0||length>65536||(health && length))return fail(400);
      if(!health && req.headers['content-type']!=='application/json')return fail(415);
      const headers={'content-length':length,'content-type':'application/json'};
      if(auth.length)headers.authorization=auth[0];
      const outgoing=request({host,port,method:req.method,path:req.url,headers,agent:false,
        signal:AbortSignal.timeout(5000)},reply=>{
        if(reply.statusCode>=300 && reply.statusCode<400){
          reply.destroy();
          return fail(502);
        }
        res.writeHead(reply.statusCode,{'content-type':'application/json'});
        pipeline(reply,res,()=>{});
      });
      outgoing.on('error',()=>fail(502));
      req.on('error',()=>outgoing.destroy());
      res.on('close',()=>outgoing.destroy());
      req.pipe(outgoing);
    });
  server.maxConnections=16;
  server.setTimeout(5000);
  server.listen(0,host);
  await once(server,'listening');
  return server;
}
