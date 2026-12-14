// Run from the checkout root, including in exported source trees without Git.
import {readFileSync, readdirSync} from 'node:fs';
import {join} from 'node:path';

function* guides(dir) {
  for (const entry of readdirSync(dir, {withFileTypes:true})) {
    const path=join(dir,entry.name);
    if (entry.isDirectory()) yield* guides(path);
    else if (entry.name.endsWith('.md')) yield path;
  }
}
function check(path,text) {
  if (!/\balternative\s+to\s+OpenSearch\b/i.test(text)) {
    throw new Error(path+' must describe RustSearch as an alternative to OpenSearch');
  }
}
const paths=['README.md','AGENTS.md','SECURITY.md',...guides('docs')];
for (const path of paths) check(path,readFileSync(path,'utf8'));
const api=JSON.parse(readFileSync('docs/openapi.json','utf8'));
check('OpenAPI info.description',api.info.description);
console.log('OpenSearch positioning verified in '+paths.length+' Markdown files and OpenAPI');
