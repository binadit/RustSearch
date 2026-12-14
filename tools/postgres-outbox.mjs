// One dedicated local destination and one PostgreSQL session per dispatcher.
// Input SQL is fixed. psql quotes all supplied values as SQL string literals.
import {spawn} from 'node:child_process';
import {request} from 'node:http';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

class DeliveryError extends Error {}
function check(condition,message) {
  if (!condition) throw new DeliveryError(message);
}
function connect(socket,pgport,database,port,index,abort) {
  const env={PATH:process.env.PATH,PGCLIENTENCODING:'UTF8',LC_ALL:'C'};
  for (const key of ['PGUSER','PGPASSFILE']) if (process.env[key]) env[key]=process.env[key];
  // Never inherit connection redirects, psql startup scripts or the HTTP token.
  const pg=spawn('psql',['-X','-w','-qAt','-v','ON_ERROR_STOP=1','-h',socket,
    '-p',pgport,'-d',database,'-v','port='+port,'-v','target='+index],
    {env,stdio:['pipe','pipe','ignore']});
  pg.on('error',()=>abort.abort());
  pg.on('exit',()=>abort.abort());
  pg.stdin.on('error',()=>abort.abort());
  const lines=createInterface({input:pg.stdout,crlfDelay:Infinity})[Symbol.asyncIterator]();
  async function sql(statement) {
    check(!abort.signal.aborted,'PostgreSQL session lost');
    pg.stdin.write(statement+'\n\\echo END\n');
    const rows=[];
    for (;;) {
      const row=await lines.next();
      check(!row.done,'PostgreSQL session ended unexpectedly');
      if (row.value==='END') return rows;
      check(rows.length<32,'Unexpected PostgreSQL output');
      rows.push(row.value);
    }
  }
  return {sql,close:()=>pg.stdin.end()};
}

async function main(args) {
  const [socket,pgport,database,port,index,flag]=args;
  const validPort=v=>/^[1-9]\d{0,4}$/.test(v) && Number(v)<=65535;
  check((args.length===5 || (args.length===6 && flag==='--follow')) &&
    /^\/[^,\r\n]+$/.test(socket) && validPort(pgport) && validPort(port) &&
    /^[A-Za-z_][A-Za-z0-9_]{0,62}$/.test(database) &&
    /^[a-z0-9][a-z0-9_.-]{0,127}$/.test(index) && index!=='healthz',
    'Usage: node tools/postgres-outbox.mjs SOCKET_DIR PG_PORT DATABASE RUST_PORT INDEX [--follow]');
  const token=process.env.RUSTSEARCH_TOKEN;
  check(token===undefined || /^[0-9a-f]{64}$/.test(token),'Invalid token');
  const abort=new AbortController();
  const {sql,close}=connect(socket,pgport,database,port,index,abort);
  function http(method,path,body,marker) {
    return new Promise((resolve,reject)=>{
      const req=request({
        host:'127.0.0.1',port:Number(port),method,path:'/'+index+path,agent:false,
        signal:AbortSignal.any([abort.signal,AbortSignal.timeout(15000)]),
        headers:{
          ...(token?{authorization:'Bearer '+token}:{}),
          ...(marker?{'x-rustsearch-import-id':marker}:{}),
          'content-length':body ? Buffer.byteLength(body) : 0,
          'content-type':marker?'application/x-ndjson':'application/json'
        }
      },async response=>{
        try {
          let text='';
          response.setEncoding('utf8');
          for await(const part of response) {
            text+=part;
            check(text.length<=1024*1024,'Oversized target response');
          }
          const result=JSON.parse(text,(key,value,ctx)=>key==='_version' ? ctx.source : value);
          resolve({status:response.statusCode,result});
        } catch(error) {reject(error);}
      });
      req.on('error',reject);
      req.end(body);
    });
  }
  try {
    const [locked]=await sql(`SET search_path=pg_catalog;
      SET statement_timeout='15s';
      SET synchronous_commit=on;
      SELECT pg_try_advisory_lock(825371,17);`);
    check(locked==='t','Another dispatcher holds this feed');
    const [binding]=await sql(`INSERT INTO rs_feed.destination(port,target)
      VALUES (:'port',:'target') ON CONFLICT DO NOTHING;
      SELECT json_build_object('marker',marker,'ready',ready)
      FROM rs_feed.destination WHERE port=:'port' AND target=:'target';`);
    check(binding,'Feed already bound to another destination');
    const {marker,ready}=JSON.parse(binding);
    check(/^[0-9a-f]{64}$/.test(marker),'Invalid destination marker');
    let mapping=await http('GET','/_mapping');
    if (!ready && mapping.status===404) {
      const created=await http('PUT','',JSON.stringify({mappings:{
        _meta:{rustsearch_import_id:marker},
        properties:{sku:{type:'keyword'},label:{type:'text'},amount:{type:'long'},available:{type:'boolean'}}
      }}));
      check(created.status===200 && created.result.acknowledged,'Could not create fresh target');
      mapping=await http('GET','/_mapping');
    }
    check(mapping.status===200 && mapping.result[index]?.mappings?._meta?.rustsearch_import_id===marker,
      'Destination missing or replaced');
    if (!ready) await sql('UPDATE rs_feed.destination SET ready=true;');

    await sql('CREATE TEMP TABLE pending (pos integer,sku text,version bigint,payload jsonb);');
    let delivered=0;
    for (;;) {
      // Tickets provide scheduling order only. A transaction with a lower ticket
      // can commit after this snapshot and is still eligible on the next pass.
      const rows=await sql(`TRUNCATE pg_temp.pending;
        INSERT INTO pg_temp.pending
          SELECT row_number() OVER (ORDER BY ticket),e.sku,e.version,e.payload
          FROM rs_feed.clock c JOIN rs_feed.events e
            ON c.sku=e.sku AND e.version=CASE WHEN c.acknowledged<c.issued THEN c.acknowledged+1 END
          WHERE c.acknowledged<c.issued ORDER BY ticket LIMIT 32;
        SELECT json_build_array(sku,version::text,payload::text) FROM pg_temp.pending ORDER BY pos;`);
      if (!rows.length) {
        if (!flag) break;
        await delay(500,undefined,{signal:abort.signal});
        continue;
      }
      const events=rows.map(row=>{
        const [id,version,source]=JSON.parse(row);
        const op=source===null?'delete':'index';
        const meta={_id:id,version:JSON.rawJSON(version),version_type:'external_gte'};
        const pair=JSON.stringify({[op]:meta})+'\n'+(source===null?'':source+'\n');
        return {id,version,op,pair};
      });
      const {status,result}=await http('POST','/_bulk',events.map(e=>e.pair).join(''),marker);
      check(status===200 && result.items?.length===events.length,'Bulk request failed or ambiguous');
      const mask=events.map(({id,version,op},i)=>{
        const item=result.items[i]?.[op];
        if (!item || item.error || item._index!==index || item._id!==id || item._version!==version) return '0';
        const ok=op==='index'
          ? (item.status===201 && item.result==='created') || (item.status===200 && item.result==='updated')
          : (item.status===200 && item.result==='deleted') || (item.status===404 && item.result==='not_found');
        return ok?'1':'0';
      }).join('');
      // Only a locally generated bit string crosses stdin. Neither SQL nor
      // shell commands are assembled from IDs, documents or server messages.
      const [count]=await sql(`\\set mask ${mask}
        WITH accepted AS (
          UPDATE rs_feed.clock c SET acknowledged=p.version FROM pg_temp.pending p
          WHERE c.sku=p.sku AND c.acknowledged=p.version-1 AND substr(:'mask',p.pos,1)='1'
          RETURNING 1
        ) SELECT count(*) FROM accepted;`);
      check(Number(count)===mask.split('1').length-1,'Checkpoint update mismatch');
      delivered+=Number(count);
      check(!mask.includes('0') && result.errors===false,'Some events were not confirmed; inspect the target before retrying');
    }
    console.log('Outbox confirmed events='+delivered);
  } finally {close();}
}
try {await main(process.argv.slice(2));}
catch(error) {
  console.error(error instanceof DeliveryError ? error.message :
    'Dispatch stopped: check the PostgreSQL session and target availability');
  process.exitCode=1;
}
