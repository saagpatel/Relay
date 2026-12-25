import { test } from "node:test";
import assert from "node:assert/strict";
import { connectionLine, connectionTone, lockForEvent, LINES } from "./connection-line.mjs";

test("the three lock lines", () => {
  assert.equal(connectionLine("direct", "post_quantum"), "Direct, post-quantum lock");
  assert.equal(connectionLine("direct", "classical"), "Direct, older lock");
  assert.equal(connectionLine("relay", "classical"), "Relayed, older lock");
});

test("the new lock is never claimed without an explicit post_quantum", () => {
  for (const lock of ["classical", "unknown", "", undefined, null, "POST_QUANTUM", "post-quantum"]) {
    assert.equal(connectionLine("direct", lock), LINES.directOlder, String(lock));
    assert.notEqual(connectionTone("direct", lock), "ok", String(lock));
  }
});

test("a relayed transfer is never described as the new lock", () => {
  assert.equal(connectionLine("relay", "post_quantum"), LINES.relayedOlder);
  assert.equal(connectionTone("relay", "post_quantum"), "notice");
});

test("before a connection exists the line says so", () => {
  assert.equal(connectionLine("negotiating", "unknown"), "Connecting");
  assert.equal(connectionTone("negotiating", "unknown"), "idle");
});

test("the stored lock is post_quantum only for a direct connection that says so", () => {
  assert.equal(lockForEvent("direct", "post_quantum"), "post_quantum");
  assert.equal(lockForEvent("direct", "classical"), "classical");
  assert.equal(lockForEvent("relay", "post_quantum"), "classical");
  for (const lock of [undefined, null, "", "POST_QUANTUM", "post-quantum", "pq"]) {
    assert.equal(lockForEvent("direct", lock), "classical", String(lock));
  }
});
