import { test } from "node:test";
import assert from "node:assert/strict";
import { acceptOffer, endSession } from "./end-session.mjs";

/** A backend that notes what it is asked, and refuses what is named. */
function backend(...refused) {
  const calls = [];
  const take = (name) => async (...args) => {
    calls.push([name, ...args]);
    if (refused.includes(name)) throw new Error(`${name} refused`);
  };
  return { calls, answer: take("answer"), cancel: take("cancel") };
}

test("a decline that arrives is enough", async () => {
  const on = backend();
  assert.equal(await endSession("s1", on, true), true);
  assert.deepEqual(on.calls, [["answer", "s1", false]]);
});

test("after Accept a decline cancels the transfer that is running", async () => {
  const on = backend("answer");
  assert.equal(await endSession("s1", on, true), true);
  assert.deepEqual(on.calls, [["answer", "s1", false], ["cancel", "s1"]]);
});

test("a session that cannot be cancelled has not ended, and can be tried again", async () => {
  assert.equal(await endSession("s1", backend("answer", "cancel"), true), false);
  assert.equal(await endSession("s1", backend("cancel")), false);
  assert.equal(await endSession("s1", backend()), true);
});

test("an offer is accepted once, and the next one again", async () => {
  const on = backend();
  await Promise.all([acceptOffer("a1", on), acceptOffer("a1", on)]);
  assert.equal(await acceptOffer("a1", on), null);
  assert.equal(await acceptOffer("a2", on), null);
  assert.deepEqual(on.calls, [["answer", "a1", true], ["answer", "a2", true]]);
});

test("an Accept that does not arrive ends the session, or says that it did not", async () => {
  const ended = await acceptOffer("a3", backend("answer"));
  assert.match(String(ended.error), /answer refused/);
  assert.equal(ended.ended, true);
  assert.equal((await acceptOffer("a4", backend("answer", "cancel"))).ended, false);
  const again = backend();
  assert.equal(await acceptOffer("a4", again), null);
  assert.deepEqual(again.calls, [["answer", "a4", true]]);
});

test("a late failure of one offer does not open the next one again", async () => {
  let refuse;
  const slow = {
    answer: () => Promise.reject(new Error("lost")),
    cancel: () => new Promise((_, reject) => (refuse = reject)),
  };
  const first = acceptOffer("a5", slow);
  await new Promise((resolve) => setTimeout(resolve));
  const on = backend();
  await acceptOffer("a6", on);
  refuse(new Error("lost"));
  assert.equal((await first).ended, false);
  await acceptOffer("a6", on);
  assert.deepEqual(on.calls, [["answer", "a6", true]]);
});
