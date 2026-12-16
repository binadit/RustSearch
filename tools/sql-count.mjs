// Offline candidate only. No SQL or PPL evaluation or network requests.
import {searchTemplate} from './search-template.mjs';

const unsupported=new Error();
const ppl=process.argv[2]==='--ppl';
const identifier=/^[a-z][a-z0-9_]{0,63}$/;
function convert(input,index,allowed){
  // Parse the selected grammar and consume every byte. AND inside a string is data.
  const start=ppl
    ? /^[ \t\r\n]*source[ \t\r\n]*=[ \t\r\n]*([a-z][a-z0-9_]{0,63})[ \t\r\n]*\|[ \t\r\n]*where[ \t\r\n]+/
    : /^[ \t\r\n]*SELECT[ \t\r\n]+COUNT\(\*\)[ \t\r\n]+FROM[ \t\r\n]+([a-z][a-z0-9_]{0,63})[ \t\r\n]+WHERE[ \t\r\n]+/;
  const head=start.exec(input);
  if(!head || head[1]!==index)throw unsupported;
  const term=/([a-z][a-z0-9_]{0,63})[ \t\r\n]*=[ \t\r\n]*'([a-zA-Z0-9._ -]{1,256})'/y;
  const and=ppl ? /[ \t\r\n]+(?:and|AND)[ \t\r\n]+/y : /[ \t\r\n]+AND[ \t\r\n]+/y;
  const params=Object.create(null), fields=Object.create(null);
  term.lastIndex=head[0].length;
  for(;;){
    const part=term.exec(input);
    if(!part)throw unsupported;
    const [,field,value]=part;
    if(!allowed.has(field) || Object.hasOwn(params,field) || !value.trim())throw unsupported;
    fields[field]='keyword';
    params[field]=value;
    and.lastIndex=term.lastIndex;
    if(!and.test(input))break;
    term.lastIndex=and.lastIndex;
  }
  const end=ppl ? /^[ \t\r\n]*\|[ \t\r\n]*stats[ \t\r\n]+count\(\)[ \t\r\n]*$/ : /^[ \t\r\n]*;?[ \t\r\n]*$/;
  if(!end.test(input.slice(term.lastIndex)))throw unsupported;
  const {body}=searchTemplate({index,fields,size:1})(params);
  return {index,body:{query:body.query}};
}

try{
  const [index,...names]=process.argv.slice(ppl?3:2);
  const allowed=new Set(names);
  if(!index || index==='healthz' || !identifier.test(index) || names.length<1 || names.length>8 ||
    allowed.size!==names.length || !names.every(name=>identifier.test(name)))throw new Error();
  const chunks=[];
  let bytes=0;
  for await(const chunk of process.stdin){
    bytes+=chunk.length;
    if(bytes>4096)throw new Error();
    chunks.push(chunk);
  }
  const input=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(Buffer.concat(chunks));
  console.log(JSON.stringify(convert(input,index,allowed)));
}catch(error){
  process.exitCode=error===unsupported?2:1;
  const lang=ppl?'PPL':'SQL';
  console.error(error===unsupported?'Manual '+lang+' review required':'Invalid '+lang+' input or arguments');
}
