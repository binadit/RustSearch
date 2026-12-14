// Merge two ordered exports without retaining the document set.
import { records } from './export-records.mjs';

function compare(left,right) {
  const result = {unchanged:0,changed:0,removed:0,added:0};
  try {
    let a = left.next().value, b = right.next().value;
    while (a || b) {
      if (!b || (a && a.id<b.id)) {
        result.removed++;
        a = left.next().value;
      } else if (!a || b.id<a.id) {
        result.added++;
        b = right.next().value;
      } else {
        result[a.sha256===b.sha256?'unchanged':'changed']++;
        a = left.next().value;
        b = right.next().value;
      }
    }
    return result;
  } finally { left.return(); right.return(); }
}
try {
  if (process.argv.length!==4) throw new Error();
  const result = compare(records(process.argv[2]),records(process.argv[3]));
  process.stdout.write(JSON.stringify(result)+'\n');
  if (result.changed || result.removed || result.added) process.exitCode = 2;
} catch {
  process.stderr.write('Invalid or unreadable migration export\n');
  process.exitCode = 1;
}
