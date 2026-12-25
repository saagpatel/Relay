import { test } from "node:test";
import assert from "node:assert/strict";
import {
  REQUIRE_POST_QUANTUM_KEY,
  parseRequirePostQuantum,
  readRequirePostQuantum,
  saveRequirePostQuantum,
} from "./require-post-quantum.mjs";

test("only a missing value or the text false is off", () => {
  assert.equal(parseRequirePostQuantum(null), false);
  assert.equal(parseRequirePostQuantum(undefined), false);
  assert.equal(parseRequirePostQuantum("false"), false);
  assert.equal(parseRequirePostQuantum("true"), true);
});

test("a damaged stored value means required, not off", () => {
  for (const raw of ["", "0", "no", "False", "FALSE", "null", "undefined", "{}", " false"]) {
    assert.equal(parseRequirePostQuantum(raw), true, JSON.stringify(raw));
  }
});

test("saving writes the text the parser reads back", () => {
  const written = {};
  const storage = { setItem: (k, v) => (written[k] = v) };
  for (const value of [true, false]) {
    assert.equal(saveRequirePostQuantum(() => storage, value), true);
    assert.equal(parseRequirePostQuantum(written[REQUIRE_POST_QUANTUM_KEY]), value);
  }
});

test("a refused save says so and writes nothing", () => {
  const storage = {
    setItem() {
      throw new Error("QuotaExceededError");
    },
  };
  assert.equal(saveRequirePostQuantum(() => storage, true), false);
  const blocked = () => {
    throw new Error("SecurityError");
  };
  assert.equal(saveRequirePostQuantum(blocked, true), false);
});

test("a second copy of Relay sees the change of the first at its next start", () => {
  const shared = {};
  const storage = () => ({
    getItem: (key) => shared[key] ?? null,
    setItem: (key, value) => void (shared[key] = value),
  });
  const secondCopy = () => readRequirePostQuantum(storage);
  assert.equal(secondCopy(), false);
  saveRequirePostQuantum(storage, true);
  assert.equal(secondCopy(), true);
  saveRequirePostQuantum(storage, false);
  assert.equal(secondCopy(), false);
});

test("a setting that cannot be read means required", () => {
  const refuse = () => {
    throw new Error("SecurityError");
  };
  assert.equal(readRequirePostQuantum(refuse), true);
  assert.equal(readRequirePostQuantum(() => ({ getItem: refuse })), true);
});
