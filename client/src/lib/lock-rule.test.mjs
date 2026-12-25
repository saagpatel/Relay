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
  assert.deepEqual(told, [undefined, true]);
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

test("while a change waits, the window shows what was asked for, and then what holds", async (t) => {
  const { saved, rule, hold } = open(t);
  for (const on of [true, false]) {
    const answer = hold("set");
    const change = rule.change(on);
    // As when Settings are closed and opened again, which reads this anew.
    assert.deepEqual([rule.required(), rule.saving(), saved.on], [on, true, !on]);
    // Another copy of Relay changes it back right after.
    const heard = hold("get");
    await answer();
    saved.on = !on;
    await heard();
    await change;
    assert.deepEqual([rule.required(), rule.saving()], [!on, false]);
    saved.on = on;
  }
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
  const start = assert.rejects(rule.settled(), (reason) => /still waiting to hear.*no transfer was started.*Try again/.test(reason));
  await settle();
  seconds(2.1);
  await start;
  await answer();
  await rule.settled();
});

/** A window that knew "off", in one of its states, and a backend that ends each call by hand. */
async function inState(t, state) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const open = [];
  const call = (name) => new Promise((resolve, reject) => {
    const end = (how) => async (value) => {
      open.splice(open.findIndex((c) => c.name === name && c.answer === answer), 1);
      how(value);
      await settle();
    };
    const answer = end(resolve);
    open.push({ name, answer, refuse: end(reject) });
  });
  const rule = createLockRule({ get: () => call("get"), set: (on) => call(`set ${on}`) });
  rule.refresh();
  await open[0].answer(false);
  let started = "no";
  const window = {
    rule,
    open,
    click: (on) => (rule.change(on), settle()),
    focus: () => (rule.refresh(), settle()),
    start: () => (rule.settled().then(() => (started = "yes"), () => (started = "refused")), settle()),
    ms: (n) => (t.mock.timers.tick(n), settle()),
    now: () => [rule.required(), rule.saving() ? "saving" : "", rule.error() ?? "", open.map((c) => c.name).join()],
    started: () => started,
  };
  if (state === "question" || state === "both") await window.focus();
  if (state === "change" || state === "both") await window.click(true);
  if (state === "failed") {
    await window.click(true);
    await open[0].refuse("E");
  }
  return window;
}

// Each state, what happens in it, and then: what is shown of the rule, the saving, the error, the open calls.
for (const [state, what, act, ...after] of [
  ["question", "answer", (w) => w.open[0].answer(true), true, "", "", ""],
  ["question", "error", (w) => w.open[0].refuse("x"), undefined, "", "", ""],
  ["question", "2 seconds", (w) => w.ms(2000), undefined, "", "", "get"],
  ["question", "click", (w) => w.click(true), true, "saving", "", "get,set true"],
  ["question", "focus", (w) => w.focus(), false, "", "", "get,get"],
  ["change", "answer", (w) => w.open[0].answer(), true, "saving", "", "get"],
  ["change", "error", (w) => w.open[0].refuse("E"), undefined, "saving", "E", "get"],
  ["change", "2 seconds", (w) => w.ms(2000), undefined, "saving", "", "set true"],
  ["change", "click", (w) => w.click(false), false, "saving", "", "set true"],
  ["change", "focus", (w) => w.focus(), true, "saving", "", "set true"],
  ["failed", "answer", (w) => w.open[0].answer(true), true, "", "E", ""],
  ["failed", "error", (w) => w.open[0].refuse("x"), undefined, "", "E", ""],
  ["failed", "2 seconds", (w) => w.ms(2000), undefined, "", "E", "get"],
  ["failed", "click", (w) => w.click(true), true, "saving", "", "get,set true"],
  ["failed", "focus", (w) => w.focus(), undefined, "saving", "E", "get,get"],
  // "Both" is a question from before a click. Its answer does not count.
  ["both", "answer", (w) => w.open[0].answer(false), true, "saving", "", "set true"],
  ["both", "error", (w) => w.open[0].refuse("x"), true, "saving", "", "set true"],
  ["both", "answer to the change", (w) => w.open[1].answer(), true, "saving", "", "get,get"],
  ["both", "error of the change", (w) => w.open[1].refuse("E"), undefined, "saving", "E", "get,get"],
  ["both", "2 seconds", (w) => w.ms(2000), undefined, "saving", "", "get,set true"],
  ["both", "click", (w) => w.click(false), false, "saving", "", "get,set true"],
  ["both", "focus", (w) => w.focus(), true, "saving", "", "get,set true"],
]) {
  test(`state "${state}": ${what}`, async (t) => {
    const window = await inState(t, state);
    await act(window);
    assert.deepEqual(window.now(), after);
  });
}

for (const [state, started, later] of [
  ["question", "yes"],
  ["change", "no", "refused"],
  ["failed", "yes"],
  ["both", "no", "refused"],
]) {
  test(`state "${state}": start`, async (t) => {
    const window = await inState(t, state);
    const before = window.now();
    await window.start();
    assert.equal(window.started(), started);
    assert.deepEqual(window.now(), before, "it changes nothing here");
    await window.ms(2000);
    assert.equal(window.started(), later ?? started);
  });
}

test("the limit of an older question does not reach a click whose change still waits", async (t) => {
  const window = await inState(t, "question");
  await window.ms(1990);
  await window.click(true);
  await window.ms(1999);
  assert.deepEqual(window.now(), [true, "saving", "", "get,set true"]);
  await window.ms(1);
  assert.deepEqual(window.now(), [undefined, "saving", "", "get,set true"]);
});

test("the limit of an older question does not end a newer change", async (t) => {
  const window = await inState(t, "question");
  await window.ms(1990);
  await window.click(true);
  await window.open[1].answer();
  await window.ms(10);
  assert.deepEqual(window.now(), [true, "saving", "", "get,get"]);
  await window.ms(1989);
  assert.equal(window.rule.saving(), true);
  await window.ms(1);
  assert.deepEqual(window.now(), [undefined, "", "", "get,get"]);
});

test("each change has the whole time for its answer, and so has the question after it", async (t) => {
  const window = await inState(t, "change");
  await window.click(false);
  for (const next of ["set false", "get"]) {
    await window.ms(1990);
    await window.open[0].answer();
    assert.deepEqual(window.now(), [false, "saving", "", next]);
  }
  await window.ms(1990);
  await window.open[0].answer(false);
  await window.ms(60_000);
  assert.deepEqual(window.now(), [false, "", "", ""]);
});

test("asking again and again, or clicking, does not make an old answer stand for longer", async (t) => {
  for (const [state, again] of [["question", (w) => w.focus()], ["change", (w) => w.click(true)]]) {
    const window = await inState(t, state);
    await window.ms(1500);
    await again(window);
    await window.ms(500);
    assert.equal(window.rule.required(), undefined, state);
    t.mock.timers.reset();
  }
});

test("while another change waits, one that fails says nothing about what holds", async (t) => {
  const window = await inState(t, "change");
  await window.click(true);
  await window.open[0].refuse("E");
  assert.deepEqual(window.now(), [true, "saving", "", "set true"]);
});
