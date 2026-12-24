// Interrupt a disposable server as soon as it prints its ready line and
// require a clean exit every time. Before the handler was installed ahead
// of that line, about one start in sixteen ended abruptly. No existing server
// or data directory is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {mkdtempSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/interrupt.mjs BINARY (Unix only)');
const rounds = 300;
for (let round = 0; round < rounds; round++) {
  const root = mkdtempSync(join(tmpdir(), 'rustsearch-interrupt-'));
  try {
    const child = spawn(resolve(binary), ['--data', join(root, 'data'), '--bind', '127.0.0.1:0'],
      {stdio: ['ignore', 'pipe', 'ignore']});
    const killer = setTimeout(() => child.kill('SIGKILL'), 60000);
    let ready = '';
    child.stdout.on('data', chunk => {
      if (!ready) child.kill('SIGINT');
      ready += chunk;
    });
    const [code, signal] = await new Promise(done => child.once('exit', (...result) => done(result)));
    clearTimeout(killer);
    assert.match(ready, /^RustSearch listening on http:\/\/127\.0\.0\.1:\d+\n/);
    assert.deepEqual([code, signal], [0, null], `round ${round}`);
  } finally {
    rmSync(root, {recursive: true, force: true});
  }
}
console.log(`${rounds} interrupts right after the ready line exited cleanly`);
