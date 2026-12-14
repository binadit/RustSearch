// Optional compatibility test. Install the reference client outside the repository.
const assert = require('node:assert/strict');
const {randomUUID} = require('node:crypto');
const {Client} = require('@opensearch-project/opensearch');

async function run(port) {
  assert.match(port,/^\d+$/);
  const client = new Client({node:'http://127.0.0.1:' + port});
  const index = 'books-' + randomUUID();
  try {
    await client.indices.create({index, body:{mappings:{properties:{
      title:{type:'text'}, language:{type:'keyword'}, year:{type:'long'}
    }}}});
    try {
      assert.equal((await client.indices.exists({index})).body,true);
      const body = {title:'Introduction to astronomy',language:'en',year:1995};
      await client.index({index,id:'a',refresh:true,body});
      assert.deepEqual((await client.get({index,id:'a'})).body._source,body);
      const bulk = await client.bulk({index,refresh:true,body:[
        {index:{_id:'b'}},{title:'Sterrenkunde',language:'nl',year:2020},
        {index:{_id:'c'}},{title:'Astronomy',language:'en',year:2026}
      ]});
      assert.equal(bulk.body.errors,false);
      const result = await client.search({index,body:{
        query:{bool:{must:{match:{title:'astronomy'}},filter:{terms:{language:['en','de']}}}},
        sort:[{year:'desc'}]
      }});
      assert.deepEqual(result.body.hits.hits.map(doc => doc._id),['c','a']);
      await client.update({index,id:'a',refresh:true,body:{doc:{year:2001}}});
      assert.equal((await client.get({index,id:'a'})).body._source.year,2001);
      await client.delete({index,id:'a',refresh:true});
      assert.equal((await client.count({index})).body.count,2);
      console.log(port, 'JavaScript client passed');
    } finally {
      await client.indices.delete({index});
    }
  } finally {
    await client.close();
  }
}
(async () => {
  const ports = process.argv.slice(2);
  assert.ok(ports.length);
  for (const port of ports) await run(port);
})().catch(error => {
  console.error(error.message, error.meta?.statusCode);
  process.exitCode = 1;
});
