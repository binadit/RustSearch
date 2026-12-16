// Offline only. Compare the rendered tap and installer against trusted templates
// and actual archive bytes, without running any code from those files.
import { createHash } from 'node:crypto';
import { createReadStream, readFileSync } from 'node:fs';
import { basename, join, resolve } from 'node:path';

function requireMatch(ok, label) {
  if (!ok) throw new Error('Release pin mismatch: ' + label);
}
const read = path => readFileSync(path, 'utf8');
const digest = data => createHash('sha256').update(data).digest('hex');
async function hashFile(path) {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return hash.digest('hex');
}

if (process.argv.length !== 3) throw new Error('Usage: node benchmarks/release-pins.mjs target/dist/VERSION');
const dir = resolve(process.argv[2]);
const version = basename(dir);
requireMatch(/^\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?$/.test(version), 'version directory');
const legacy = version === '0.2.0-beta.1';
const mac = 'rustsearch-' + version + '-macos-aarch64-notarized.tar.gz';
const sums = read(join(dir, 'SHA256SUMS')).trimEnd().split('\n');
if (legacy) sums.push(read(join(dir, mac + '.sha256')).trimEnd());
function checkManifest(name, hash) {
  const lines = sums.filter(s => s.endsWith('  ' + name) || s.endsWith('  ./' + name));
  requireMatch(lines.length === 1 && (lines[0] === hash + '  ' + name || lines[0] === hash + '  ./' + name), name);
}

const pins = { VERSION: version };
for (const [key, file] of Object.entries({
  MAC_ARM: mac,
  LINUX_ARM: 'rustsearch-' + version + '-linux-aarch64.tar.gz',
  LINUX_X86: 'rustsearch-' + version + '-linux-x86_64.tar.gz',
})) {
  pins[key] = await hashFile(join(dir, file));
  checkManifest(file, pins[key]);
}
for (const [source, rendered] of [
  ['formula.rb', 'Formula/rustsearch.rb'],
  ['cask.rb', 'Casks/rustsearch-cli.rb'],
  ['install.sh', 'install.sh'],
]) {
  const expected = read('packaging/' + source + '.in').replace(/@([A-Z0-9_]+)@/g, (_, key) => {
    requireMatch(Object.hasOwn(pins, key), key);
    return pins[key];
  });
  requireMatch(read(rendered) === expected, rendered);
}
const staged = readFileSync(join(dir, 'install.sh'));
checkManifest('install.sh', digest(staged));
// The beta installer predates main's expanded tool preflight. Compare its
// exact tagged bytes as well as both architecture pins.
if (legacy) {
  requireMatch(digest(staged) === 'c2af023bda953afc297d75e6d63e48c60bb4d942b8e8a1d3c202552ecb966a6e',
    'v0.2.0-beta.1 installer');
  for (const key of ['LINUX_ARM', 'LINUX_X86']) requireMatch(staged.includes(pins[key]), key);
} else {
  requireMatch(staged.equals(readFileSync('install.sh')), 'staged installer');
}
console.log('Verified cask, formula and Linux installer against three local archives for ' + version);
