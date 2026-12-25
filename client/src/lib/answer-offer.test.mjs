import { test } from "node:test";
import assert from "node:assert/strict";
import { acceptOffer, declineOffer } from "./answer-offer.mjs";

const refuse = async () => {
  throw new Error("refused");
};

test("an offer is accepted once, and the next one again", async () => {
  const calls = [];
  const on = {
    answer: async (id, accept) => calls.push([id, accept]),
    cancel: () => assert.fail("nothing to cancel"),
  };
  await Promise.all([acceptOffer("a1", on), acceptOffer("a1", on)]);
  await acceptOffer("a1", on);
  await acceptOffer("a2", on);
  assert.deepEqual(calls, [["a1", true], ["a2", true]]);
});

test("an Accept that does not arrive ends the session before it is reported", async () => {
  const cancelled = [];
  const on = { answer: refuse, cancel: async (id) => cancelled.push(id) };
  await assert.rejects(acceptOffer("a3", on), /refused/);
  assert.deepEqual(cancelled, ["a3"]);
});

test("a decline that arrives is enough", async () => {
  const calls = [];
  await declineOffer("s1", {
    answer: async (id, accept) => calls.push([id, accept]),
    cancel: () => assert.fail("nothing to cancel"),
  });
  assert.deepEqual(calls, [["s1", false]]);
});

test("after Accept a decline cancels the transfer that is running", async () => {
  const cancelled = [];
  await declineOffer("s1", { answer: refuse, cancel: async (id) => cancelled.push(id) });
  assert.deepEqual(cancelled, ["s1"]);
});

test("a session that has ended refuses both, and that is fine", async () => {
  await declineOffer("s1", { answer: refuse, cancel: refuse });
});
