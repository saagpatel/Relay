import assert from 'node:assert/strict';
import test from 'node:test';

import { LONGEST, commandsFor } from './rust-tests-part.mjs';

const target = (kind, name, tested = true) => ({ kind: [kind].flat(), name, test: tested });
const TARGETS = [
  target(['staticlib', 'cdylib', 'rlib'], 'relay_lib'),
  target('bin', 'relay'),
  target('example', 'storm'),
  target('test', 'clean_close'),
  target('test', 'slow_accept'),
  target('test', 'window'),
  target('test', 'lock_flow'),
  target('custom-build', 'build-script-build', false),
];

const all = (targets) => [1, 2, 3].flatMap((part) => commandsFor(part, targets));
const chosen = (targets) =>
  all(targets)
    .map(([cargoArgs]) => cargoArgs.join(' '))
    .join(' ');
const count = (text, part) => text.split(part).length - 1;

test('every test target runs in exactly one part, and doc tests run once', () => {
  const text = `${chosen(TARGETS)} `;
  for (const part of ['--lib ', '--bin relay ', '--test clean_close ', '--test slow_accept ', '--test window ', '--test lock_flow ', '--doc ']) {
    assert.equal(count(text, part), 1, part);
  }
  assert.equal(count(text, 'build-script-build'), 0);
});

test('a new test file runs without a change to the script', () => {
  const text = chosen([...TARGETS, target('test', 'brand_new'), target('example', 'other')]);
  assert.equal(count(text, '--test brand_new'), 1);
  assert.equal(count(text, '--example other'), 1);
});

test('the two storm calls share the tests: one runs the longest, the other all the rest', () => {
  const storm = all(TARGETS).filter(([cargoArgs]) => cargoArgs.includes('storm'));
  assert.deepEqual(storm, [
    [['--example', 'storm'], ['--exact', '--skip', LONGEST]],
    [['--example', 'storm'], ['--exact', LONGEST]],
  ]);
});

test('a named target that is gone stops the run', () => {
  const without = TARGETS.filter(({ name }) => name !== 'window');
  assert.throws(() => commandsFor(3, without), /No test target test:window/);
});
