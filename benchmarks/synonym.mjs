// Fixed plain-word examples for two private, disposable servers.
import assert from 'node:assert/strict';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/synonym.mjs PORT [SECOND_PORT]');
const cases = [
  ['PC pc computer', ['pc => computer', 'computer=>device'], false, [null,'computer','device']],
  ['PC pc computer', ['pc => computer', 'computer=>device'], true, ['computer','computer','device']],
  ['red blue', ['red=>red','blue=>red'], false, ['red','red']],
  ['car cars auto', ['car=>auto', 'auto=>car'], false, ['auto',null,'car']],
  ['f1 42 100', ['f1=>race','42=>answer'], false, ['race','answer',null]],
  ['𐐀café pc', ['pc => computer'], false, [null,'computer']],
  ['Van VAN', ['van=>bus'], true, ['bus','bus']],
  ['', ['car=>auto'], false, []],
];
for (const port of ports) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  for (const [text,synonyms,lower,terms] of cases) {
    const filter=[{type:'synonym',synonyms}];
    if(lower)filter.unshift('lowercase');
    const res=await fetch('http://127.0.0.1:'+port+'/_analyze',{
      method:'POST',headers:{'content-type':'application/json'},
      body:JSON.stringify({text,tokenizer:'standard',filter}),
      redirect:'error',signal:AbortSignal.timeout(15000)
    });
    assert.equal(res.status,200);
    let offset=0;
    const tokens=terms.map((replacement,position)=>{
      const source=text.split(' ')[position];
      const start_offset=offset;
      const end_offset=offset+source.length;
      offset=end_offset+1;
      const type=replacement ? 'SYNONYM' : /^\d+$/.test(source) ? '<NUM>' : '<ALPHANUM>';
      return {token:replacement ?? (lower?source.toLowerCase():source),start_offset,end_offset,position,type};
    });
    assert.deepEqual(await res.json(),{tokens});
  }
  console.log(port, cases.length,'explicit inline synonym fixtures passed');
}
