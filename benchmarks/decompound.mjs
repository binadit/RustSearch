// Fixed common cases only. The standard tokenizer differs on punctuation.
import assert from 'node:assert/strict';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/decompound.mjs PORT [SECOND_PORT]');
const cases = [
  ['Rechtbank rechtbank bank', ['recht','bank','bank'], false,
    [['Rechtbank','bank'],['rechtbank','recht','bank'],['bank']]],
  ['WATERFLES koffiehuis', ['water','fles','koffie','huis','WATER'], true,
    [['waterfles','water','fles'],['koffiehuis','koffie','huis']]],
  ['Snowball snowball', ['snow','ball','snowball'], false,
    [['Snowball','ball'],['snowball','snow','snowball','ball']]],
  ['Bookbook', ['book','BOOK','book','bookbook','boo','ok'], true,
    [['bookbook','boo','book','bookbook','ok','boo','book','ok']]],
  ['𐐀café caféhuis', ['𐐀','café','huis'], false,
    [['𐐀café','𐐀','café'],['caféhuis','café','huis']]],
  ['abcd abcde abcdefghijklmnop', ['ab','abc','abcdefghijklmno'], false,
    [['abcd'],['abcde','ab','abc'],['abcdefghijklmnop','ab','abc','abcdefghijklmno']]],
];
for (const port of ports) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  for (const [text,word_list,lower,rows] of cases) {
    const filter=[{type:'dictionary_decompounder',word_list}];
    if(lower)filter.unshift('lowercase');
    const res=await fetch('http://127.0.0.1:'+port+'/_analyze',{
      method:'POST',headers:{'content-type':'application/json'},
      body:JSON.stringify({text,tokenizer:'standard',filter}),
      redirect:'error',signal:AbortSignal.timeout(15000)
    });
    assert.equal(res.status,200);
    let offset=0;
    const tokens=rows.flatMap((terms,position)=>{
      const start_offset=offset;
      const end_offset=offset+text.split(' ')[position].length;
      offset=end_offset+1;
      return terms.map(token=>({token,start_offset,end_offset,position,type:'<ALPHANUM>'}));
    });
    assert.deepEqual(await res.json(),{tokens});
  }
  console.log(port, cases.length,'dictionary_decompounder fixtures passed');
}
