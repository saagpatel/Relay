import { test } from "node:test";
import assert from "node:assert/strict";

const refuse = () => {
  throw new Error("storage is blocked");
};
let copies = 0;

/** The settings of a Relay that starts now, with this storage, on a computer set to light. */
async function start(localStorage) {
  const screen = { dark: undefined };
  const define = (name, more) => Object.defineProperty(globalThis, name, { configurable: true, ...more });
  define("localStorage", localStorage === refuse ? { get: refuse } : { value: localStorage });
  define("window", { value: { matchMedia: () => ({ matches: false }) } });
  const classList = { toggle: (_, dark) => (screen.dark = dark) };
  define("document", { value: { documentElement: { classList } } });
  // Another address is another copy of the module.
  const { settings, updateSetting } = await import(`../stores/settings.ts?${copies++}`);
  return { screen, settings, updateSetting };
}

/** A storage that works. */
function storage(saved = {}) {
  return { saved, getItem: (key) => saved[key] ?? null, setItem: (key, value) => void (saved[key] = value) };
}

const defaults = { signalServerUrl: "ws://localhost:8080", defaultSaveDir: "", theme: "system", notSaved: false };

test("what is saved is there at the next start", async () => {
  const works = storage();
  const first = await start(works);
  assert.deepEqual({ ...first.settings }, defaults);
  first.updateSetting("theme", "dark");
  first.updateSetting("defaultSaveDir", "/pretend");
  first.updateSetting("signalServerUrl", "ws://pretend");
  const { screen, settings } = await start(storage(works.saved));
  const changed = { signalServerUrl: "ws://pretend", defaultSaveDir: "/pretend", theme: "dark" };
  assert.deepEqual({ ...settings }, { ...defaults, ...changed });
  assert.equal(screen.dark, true);
});

for (const [name, blocked] of [
  ["the storage itself", refuse],
  ["each call", { getItem: refuse, setItem: refuse }],
]) {
  test(`Relay starts with the defaults and takes changes when ${name} is refused`, async () => {
    const { screen, settings, updateSetting } = await start(blocked);
    assert.deepEqual({ ...settings }, defaults);
    updateSetting("theme", "dark");
    assert.equal(screen.dark, true);
    assert.deepEqual({ ...settings }, { ...defaults, theme: "dark", notSaved: true });
  });
}

test("a change that is not saved is told until one is saved", async () => {
  const full = { ...storage(), setItem: refuse };
  const { settings, updateSetting } = await start(full);
  updateSetting("defaultSaveDir", "/pretend");
  assert.equal(settings.notSaved, true);
  full.setItem = () => {};
  updateSetting("defaultSaveDir", "/pretend/again");
  assert.equal(settings.notSaved, false);
});
