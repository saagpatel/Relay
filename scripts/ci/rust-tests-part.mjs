// Runs one of three parts of the Rust tests, so that GitHub can run the parts on three machines.
// Together the parts are `cargo test` for the client. Within a part the tests still run one at a
// time, because many of them measure real waiting.
//
//   node scripts/ci/rust-tests-part.mjs 1|2|3 [--list]
//
// Part 3 takes everything that parts 1 and 2 do not name, so a new test file always runs.
import { spawnSync } from 'node:child_process';
import { pathToFileURL } from 'node:url';

const MANIFEST = 'client/src-tauri/Cargo.toml';

// One test is a quarter of the whole time. If it is renamed, part 1 runs it.
export const LONGEST = 'run::tests::twenty_five_seeded_nights_have_no_red_one';

// Target -> the part that runs it. The storm example is shared by parts 1 and 2.
const NAMED = {
  'test:clean_close': 1,
  'test:slow_accept': 1,
  'test:window': 2,
};
const STORM = 'example:storm';

function selector(target) {
  const kind = ['bin', 'test', 'example', 'bench'].find((name) => target.kind.includes(name));
  return kind ? { id: `${kind}:${target.name}`, args: [`--${kind}`, target.name] } : { id: 'lib', args: ['--lib'] };
}

// The `cargo test` calls of a part, each as [arguments for cargo, arguments for the tests].
export function commandsFor(part, targets) {
  const selected = targets.filter((target) => target.test).map(selector);
  const known = new Set(selected.map(({ id }) => id));
  for (const id of [STORM, ...Object.keys(NAMED)]) {
    if (!known.has(id)) throw new Error(`No test target ${id}. Update scripts/ci/rust-tests-part.mjs.`);
  }
  const mine = selected.filter(({ id }) => id !== STORM && (NAMED[id] ?? 3) === part);
  const commands = [[mine.flatMap(({ args }) => args), []]];
  if (part === 1) commands.push([['--example', 'storm'], ['--exact', '--skip', LONGEST]]);
  if (part === 2) commands.push([['--example', 'storm'], ['--exact', LONGEST]]);
  if (part === 3) commands.push([['--doc'], []]);
  return commands;
}

function run(command, args, options = {}) {
  const result = spawnSync(command, args, { encoding: 'utf8', maxBuffer: 1 << 28, ...options });
  if (result.error) throw result.error;
  return result;
}

function main([partText, flag]) {
  const part = Number(partText);
  if (![1, 2, 3].includes(part)) {
    console.error('Usage: node scripts/ci/rust-tests-part.mjs 1|2|3 [--list]');
    return 2;
  }
  const metadata = run('cargo', ['metadata', '--no-deps', '--locked', '--format-version', '1', '--manifest-path', MANIFEST], {
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  if (metadata.status !== 0) return metadata.status ?? 1;
  const targets = JSON.parse(metadata.stdout).packages.flatMap((entry) => entry.targets);
  for (const [cargoArgs, testArgs] of commandsFor(part, targets)) {
    const args = ['test', '--manifest-path', MANIFEST, '--locked', ...cargoArgs, '--', '--test-threads=1', ...testArgs];
    console.log(`cargo ${args.join(' ')}`);
    if (flag === '--list') continue;
    const { status } = run('cargo', args, { stdio: 'inherit' });
    if (status !== 0) return status ?? 1;
  }
  return 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = main(process.argv.slice(2));
}
