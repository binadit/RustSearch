// Convert verified records locally. No destination is visible before EOF.
import { createHash, randomUUID } from 'node:crypto';
import { closeSync, fsyncSync, linkSync, lstatSync, openSync, unlinkSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { records } from './export-records.mjs';

function convert(input, output) {
  if (lstatSync(output,{throwIfNoEntry:false})) throw new Error();
  const temp=join(dirname(output),'.convert-'+randomUUID());
  let fd=openSync(temp,'wx',0o600);
  try {
    let count=0;
    const digest=createHash('sha256');
    // Each pair is shorter than its export line. Enforce the import cap
    // independently in case the export and import limits evolve apart.
    for (const {id,source} of records(input)) {
      const pair=JSON.stringify({index:{_id:id}})+'\n'+source+'\n';
      if (Buffer.byteLength(pair)>1024*1024) throw new Error();
      writeFileSync(fd,pair);
      digest.update(pair);
      count++;
    }
    // The existing importer needs a first document as its resume anchor.
    if (!count) throw new Error();
    fsyncSync(fd);
    closeSync(fd);
    fd=undefined;
    linkSync(temp,output);
    return {count,sha256:digest.digest('hex')};
  } finally {
    try { if (fd!==undefined) closeSync(fd); }
    finally { unlinkSync(temp); }
  }
}

try {
  if (process.argv.length!==4) throw new Error();
  process.stdout.write(JSON.stringify(convert(process.argv[2],process.argv[3]))+'\n');
} catch {
  process.stderr.write('Cannot convert migration export\n');
  process.exitCode=1;
}
