import { test } from "node:test";
import assert from "node:assert/strict";
import { connectionForEvent, connectionLine, connectionTone, LINES } from "./connection-line.mjs";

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
  const stored = (type, lock) => Object.values(connectionForEvent(type, lock));
  assert.deepEqual(stored("direct", "post_quantum"), ["direct", "post_quantum"]);
  assert.deepEqual(stored("direct", "classical"), ["direct", "classical"]);
  assert.deepEqual(stored("relay", "post_quantum"), ["relay", "classical"]);
  for (const lock of [undefined, null, "", "POST_QUANTUM", "post-quantum", "pq"]) {
    assert.deepEqual(stored("direct", lock), ["direct", "classical"], String(lock));
  }
});

test("an unknown connection type is neither direct nor post-quantum", () => {
  for (const type of ["relayed", "turn", "DIRECT", "negotiating", "", undefined, null]) {
    const { connectionType, connectionLock } = connectionForEvent(type, "post_quantum");
    assert.equal(connectionType, "other", String(type));
    assert.equal(connectionLock, "classical", String(type));
    assert.equal(connectionLine(connectionType, connectionLock), "Connected, older lock");
  }
  // The same when the raw values reach the line without being stored first.
  for (const type of ["relayed", "turn", "", undefined, null]) {
    assert.equal(connectionLine(type, "post_quantum"), LINES.unnamedOlder, String(type));
    assert.equal(connectionTone(type, "post_quantum"), "notice", String(type));
  }
});
