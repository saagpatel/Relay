import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

test('G3 runs cargo audit with only the recorded quick-xml and curve25519-dalek exceptions', () => {
  const contract = readFileSync(new URL('../../.codex/verify.commands', import.meta.url), 'utf8');
  const g3 = contract.split('# G3:')[1].split('# G4:')[0];
  const commands = g3.split('\n').filter(line => !line.startsWith('#') && /\bcargo audit\b/.test(line));

  // cargo audit reports warnings by default. A vulnerability sets a failing exit status
  // for both vulnerability-only and mixed reports. --deny warnings also fails warning-only reports.
  assert.deepEqual(commands, [
    '(cd client/src-tauri && cargo audit --ignore RUSTSEC-2026-0194 --ignore RUSTSEC-2026-0195 --ignore RUSTSEC-2026-0620)',
  ]);
});
