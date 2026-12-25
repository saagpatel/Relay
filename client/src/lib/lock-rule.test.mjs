import { test } from "node:test";
import assert from "node:assert/strict";
import { lockRule } from "./lock-rule.mjs";

/** A saved rule, and what the box shows. */
function open() {
  const state = { saved: false, shown: undefined };
  const backend = {
    get: async () => state.saved,
    set: async (required) => void (state.saved = required),
  };
  const rule = lockRule(backend, (required) => (state.shown = required));
  return { state, backend, rule };
}

test("the box shows what is saved, also after another copy changed it", async () => {
  const { state, rule } = open();
  await rule.refresh();
  assert.equal(state.shown, false);
  assert.equal(await rule.change(true), true);
  assert.deepEqual(state, { saved: true, shown: true });
  state.saved = false;
  await rule.refresh();
  assert.equal(state.shown, false);
});

test("a change that cannot be saved is told, and the box goes back", async () => {
  const { state, backend, rule } = open();
  backend.set = async () => {
    throw new Error("the disk is full");
  };
  state.shown = true;
  assert.equal(await rule.change(true), false);
  assert.equal(state.shown, false);
});

test("what cannot be read shows as required", async () => {
  const { state, backend, rule } = open();
  backend.get = async () => {
    throw new Error("no answer");
  };
  await rule.refresh();
  assert.equal(state.shown, true);
});

test("an older answer does not replace a newer one", async () => {
  const { state, backend, rule } = open();
  const now = backend.get;
  let answer;
  backend.get = () => new Promise((resolve) => (answer = resolve));
  const old = rule.refresh();
  backend.get = now;
  await rule.change(true);
  answer(false);
  await old;
  assert.equal(state.shown, true);
});

test("two quick clicks are saved in their order, however long each takes", async () => {
  const { state, backend, rule } = open();
  backend.set = async (required) => {
    await new Promise((resolve) => setTimeout(resolve, required ? 20 : 1));
    state.saved = required;
  };
  await Promise.all([rule.change(true), rule.change(false)]);
  assert.deepEqual(state, { saved: false, shown: false });
});
