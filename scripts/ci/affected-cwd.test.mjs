import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));

test('an exported CDPATH cannot select tests from another checkout', (t) => {
  const other = mkdtempSync(join(tmpdir(), 'other-checkout-'));
  t.after(() => rmSync(other, { recursive: true, force: true }));
  mkdirSync(join(other, 'scripts'));
  mkdirSync(join(other, 'server'));
  writeFileSync(join(other, 'server/handler.go'), '');

  // Record both Go invocations, without compiling either tree.
  writeFileSync(join(other, 'go'), `#!/bin/sh
pwd -P >> "$TRACE"
case "$1" in
  list) echo handler.go ;;
  test) echo '--- PASS: TestExample (0.00s)' ;;
  *) exit 2 ;;
esac
`, { mode: 0o700 });

  const server = realpathSync(join(root, 'server'));
  // Absolute invocation also isolates the inner cd to the server directory.
  for (const command of ['scripts/test-affected', join(root, 'scripts/test-affected')]) {
    const trace = join(other, 'trace');
    writeFileSync(trace, '');
    const result = spawnSync(command, ['server/handler.go'], {
      cwd: root,
      env: { ...process.env, CDPATH: other, TRACE: trace, PATH: other + ':' + process.env.PATH },
      encoding: 'utf8',
    });
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(readFileSync(trace, 'utf8').trimEnd().split('\n'), [server, server]);
  }
});
