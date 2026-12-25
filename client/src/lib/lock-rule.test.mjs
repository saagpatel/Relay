import { test } from "node:test";
import assert from "node:assert/strict";
import { createEffect, createRoot } from "solid-js";
import { createLockRule } from "./lock-rule.mjs";

const refuse = async () => {
  // As Tauri does: the text itself, not an Error.
  throw "the-file: no answer";
};

/** A backend with its rule, the calls it got, and what the window knows. */
function open() {
  const saved = { on: false };
  const calls = [];
  const backend = {
    get: async () => (calls.push("get"), saved.on),
    set: async (on) => (calls.push(`set ${on}`), void (saved.on = on)),
  };
  // The commands are looked up at each call, so a test can replace them.
  const rule = createLockRule({ get: () => backend.get(), set: (on) => backend.set(on) });
  return { saved, calls, backend, rule };
}

test("it knows nothing before the first answer, and then what the backend says", async () => {
  const { saved, rule } = open();
  assert.equal(rule.required(), undefined);
  await rule.refresh();
  assert.equal(rule.required(), false);
  await rule.change(true);
  assert.deepEqual([saved.on, rule.required(), rule.unconfirmed()], [true, true, false]);
  saved.on = false; // another copy of Relay
  await rule.refresh();
  assert.equal(rule.required(), false);
});

test("without an answer the rule is unknown, until one comes", async () => {
  const { saved, backend, rule } = open();
  const { get } = backend;
  saved.on = true;
  await rule.refresh();
  backend.get = refuse;
  await rule.refresh();
  assert.equal(rule.required(), undefined);
  backend.get = get;
  await rule.refresh();
  assert.equal(rule.required(), true);
});

test("reads and changes go one after the other", async () => {
  const { saved, calls, backend, rule } = open();
  const { set } = backend;
  let finish;
  backend.set = async (on) => {
    calls.push("set begins");
    await new Promise((resolve) => (finish = resolve));
    await set(on);
  };
  const slow = rule.change(true);
  const focus = rule.refresh();
  await new Promise((resolve) => setTimeout(resolve));
  backend.set = set;
  const second = rule.change(false);
  assert.deepEqual(calls, ["set begins"]);
  assert.equal(rule.unconfirmed(), true);
  finish();
  await slow;
  assert.equal(rule.unconfirmed(), true, "the second change still waits");
  await Promise.all([focus, second]);
  assert.deepEqual(calls, ["set begins", "set true", "get", "get", "set false", "get"]);
  assert.deepEqual([saved.on, rule.required(), rule.unconfirmed()], [false, false, false]);
});

test("an error is remembered until a change succeeds, and what holds is asked", async () => {
  const { saved, backend, rule } = open();
  const { set } = backend;
  for (const worked of [false, true]) {
    backend.set = async (on) => {
      if (worked) saved.on = on;
      await refuse();
    };
    await rule.change(true);
    assert.deepEqual([rule.required(), rule.error()], [worked, "the-file: no answer"]);
  }
  await rule.refresh();
  assert.deepEqual([rule.error(), rule.unconfirmed()], ["the-file: no answer", true], "a read confirms no change");
  backend.set = set;
  await rule.change(true);
  assert.deepEqual([rule.error(), rule.unconfirmed()], [undefined, false]);
});

test("an answer that is the same is told again, because a click has moved the box", async () => {
  const { backend, rule } = open();
  await rule.refresh();
  const told = [];
  const dispose = createRoot((end) => (createEffect(() => told.push(rule.required())), end));
  backend.set = refuse;
  await rule.change(true);
  dispose();
  assert.deepEqual(told, [false, false]);
});
