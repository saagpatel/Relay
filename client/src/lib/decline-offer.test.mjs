import { test } from "node:test";
import assert from "node:assert/strict";
import { declineOffer } from "./decline-offer.mjs";

const refuse = async () => {
  throw new Error("refused");
};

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
