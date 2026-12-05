import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const publicTarget = ['temporary', 'public', 'storage'].join('-');

function repoFiles(...globs) {
  return execFileSync('git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', ...globs], {
    cwd: root,
    encoding: 'utf8',
  }).split('\0').filter(Boolean);
}

test('Lighthouse configs keep reports local by default', async () => {
  const configs = repoFiles(':(glob,icase)**/*lighthouserc*');
  assert.ok(configs.length, 'expected a Lighthouse config');
  for (const file of configs) {
    const path = resolve(root, file);
    const config = /\.[cm]?js$/i.test(file)
      ? (await import(pathToFileURL(path))).default
      : JSON.parse(readFileSync(path, 'utf8'));
    if (config.ci.upload !== undefined) {
      assert.equal(config.ci.upload.target, 'filesystem', file);
      assert.equal(config.ci.upload.outputDir, '.lighthouseci', file);
    }
  }
});

test('package scripts and workflows leave public upload opt-in', () => {
  for (const file of repoFiles(':(glob)**/package.json')) {
    const { scripts } = JSON.parse(readFileSync(resolve(root, file), 'utf8'));
    for (const [name, command] of Object.entries(scripts ?? {})) {
      assert.ok(!command.includes(publicTarget), `${file}: ${name}`);
    }
  }
  for (const file of repoFiles('.github/workflows/*.yml', '.github/workflows/*.yaml')) {
    const workflow = readFileSync(resolve(root, file), 'utf8');
    assert.ok(!workflow.includes(publicTarget), file);
  }
});
