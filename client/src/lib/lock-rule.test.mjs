import { test } from "node:test";
import assert from "node:assert/strict";
import { createEffect, createRoot } from "solid-js";
import { createLockRule } from "./lock-rule.mjs";

const refuse = async () => {
  // As Tauri does: the text itself, not an Error.
  throw "the-file: no answer";
};

/** Lets everything run that waits for no answer. */
const settle = () => new Promise((resolve) => setImmediate(resolve));

/** A backend with its rule, the calls it got, and what the window knows. */
function open(t) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const saved = { on: false };
  const calls = [];
  const backend = {
    get: async () => (calls.push("get"), saved.on),
    set: async (on) => (calls.push(`set ${on}`), void (saved.on = on)),
  };
  // The commands are looked up at each call, so a test can replace them.
  const rule = createLockRule({ get: () => backend.get(), set: (on) => backend.set(on) });
  /** From now on this command ends only when the returned function is called. */
  const usual = { ...backend };
  const hold = (command) => {
    let end;
    const held = new Promise((resolve) => (end = resolve));
    backend[command] = async (...args) => {
      calls.push(`${command} begins`);
      await held;
      return usual[command](...args);
    };
    return async () => {
      end();
      await settle();
    };
  };
  const seconds = (n) => t.mock.timers.tick(n * 1000);
  return { saved, calls, backend, rule, hold, seconds };
}

test("it knows nothing before the first answer, and then what the backend says", async (t) => {
  const { saved, rule, seconds } = open(t);
  assert.equal(rule.required(), undefined);
  await rule.refresh();
  assert.equal(rule.required(), false);
  await rule.change(true);
  assert.deepEqual([saved.on, rule.required(), rule.unconfirmed()], [true, true, false]);
  saved.on = false; // another copy of Relay
  await rule.refresh();
  assert.equal(rule.required(), false);
  seconds(60);
  assert.equal(rule.required(), false, "an answer stands until the next question");
});

test("after an error instead of an answer the rule is unknown, until one comes", async (t) => {
  const { saved, backend, rule } = open(t);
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

test("a question that never ends makes the rule unknown and holds up no other", async (t) => {
  const { saved, rule, hold, seconds } = open(t);
  await rule.refresh();
  const answerOld = hold("get");
  rule.refresh();
  seconds(1.9);
  assert.equal(rule.required(), false);
  seconds(0.2);
  assert.equal(rule.required(), undefined);
  // The window comes to the front, and this time there is an answer.
  const answerNew = hold("get");
  rule.refresh();
  saved.on = true;
  await answerNew();
  assert.equal(rule.required(), true);
  // The first one ends after all.
  saved.on = false;
  await answerOld();
  assert.equal(rule.required(), true, "an old answer does not replace a newer one");
});

test("an answer that comes late counts", async (t) => {
  const { saved, rule, hold, seconds } = open(t);
  const answer = hold("get");
  rule.refresh();
  seconds(3);
  saved.on = true;
  await answer();
  assert.equal(rule.required(), true);
});

test("a change that never ends makes the rule unknown, and nothing is asked until it does", async (t) => {
  const { calls, rule, hold, seconds } = open(t);
  await rule.refresh();
  const answer = hold("set");
  rule.change(true);
  await settle();
  seconds(2.1);
  await rule.refresh();
  assert.deepEqual([rule.required(), rule.saving()], [undefined, true]);
  assert.deepEqual(calls, ["get", "set begins"]);
  await answer();
  assert.deepEqual([rule.required(), rule.saving()], [true, false]);
});

test("changes go one after the other, and then the window asks what holds", async (t) => {
  const { saved, calls, rule, hold } = open(t);
  const answer = hold("set");
  rule.change(true);
  await settle();
  const second = rule.change(false);
  await settle();
  assert.deepEqual(calls, ["set begins"]);
  const answerSecond = hold("set");
  await answer();
  assert.deepEqual(calls, ["set begins", "set true", "set begins"]);
  assert.equal(rule.unconfirmed(), true, "the second change still waits");
  await answerSecond();
  await second;
  assert.deepEqual(calls.slice(3), ["set false", "get"]);
  assert.deepEqual([saved.on, rule.required(), rule.unconfirmed()], [false, false, false]);
});

test("an answer from before a click does not move the box back", async (t) => {
  const { saved, rule, hold } = open(t);
  const told = [];
  const dispose = createRoot((end) => (createEffect(() => told.push(rule.required())), end));
  // The window was behind and asks. The person clicks before the answer is here.
  const answer = hold("get");
  rule.refresh();
  const answerChange = hold("set");
  const change = rule.change(true);
  await answer();
  assert.deepEqual(told, [undefined]);
  await answerChange();
  await change;
  dispose();
  assert.deepEqual([saved.on, told], [true, [undefined, true]]);
});

test("an error is remembered until a change succeeds, and what holds is asked", async (t) => {
  const { saved, backend, rule } = open(t);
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

test("the same error is told again, because it is gone while the next change waits", async (t) => {
  const { backend, rule } = open(t);
  const told = [];
  const dispose = createRoot((end) => (createEffect(() => told.push(rule.error())), end));
  backend.set = refuse;
  await rule.change(true);
  await rule.change(true);
  dispose();
  assert.deepEqual(told, [undefined, "the-file: no answer", undefined, "the-file: no answer"]);
});

test("an answer that is the same is told again, because a click has moved the box", async (t) => {
  const { backend, rule } = open(t);
  await rule.refresh();
  const told = [];
  const dispose = createRoot((end) => (createEffect(() => told.push(rule.required())), end));
  backend.set = refuse;
  await rule.change(true);
  dispose();
  assert.deepEqual(told, [false, false]);
});

test("a change is being saved until the window has heard what holds, or for 2 seconds", async (t) => {
  const { rule, hold, seconds } = open(t);
  const answer = hold("get");
  const change = rule.change(true);
  await settle();
  assert.deepEqual([rule.error(), rule.saving()], [undefined, true]);
  await answer();
  await change;
  assert.deepEqual([rule.required(), rule.saving()], [true, false]);
  hold("get");
  rule.change(false);
  await settle();
  seconds(2.1);
  assert.deepEqual([rule.required(), rule.saving()], [undefined, false]);
});

test("a start waits for the changes on their way, also when one fails", async (t) => {
  const { calls, rule, backend, hold } = open(t);
  await rule.settled();
  const answer = hold("set");
  rule.change(true);
  const start = rule.settled().then(() => calls.push("start"));
  await settle();
  // Another change follows while the start waits.
  const answerSecond = hold("set");
  rule.change(false);
  await answer();
  assert.deepEqual(calls, ["set begins", "set true", "set begins"]);
  await answerSecond();
  await start;
  assert.ok(calls.indexOf("start") > calls.indexOf("set false"));
  backend.set = refuse;
  rule.change(true);
  await rule.settled();
  assert.equal(rule.error(), "the-file: no answer");
});

test("a start does not wait for ever, and says what to do", async (t) => {
  const { rule, hold, seconds } = open(t);
  const answer = hold("set");
  rule.change(true);
  const start = assert.rejects(rule.settled(), (reason) => /not saved yet.*Try again/.test(reason));
  await settle();
  seconds(2.1);
  await start;
  await answer();
  await rule.settled();
});
