import { test } from "node:test";
import assert from "node:assert/strict";
import {
  REQUIRE_POST_QUANTUM_KEY,
  parseRequirePostQuantum,
  saveRequirePostQuantum,
  settingLocked,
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

test("the setting is locked while a transfer or a code is active, and only then", () => {
  for (const phase of ["waiting", "connecting", "offer", "transferring", "something new"]) {
    assert.equal(settingLocked(phase), true, phase);
  }
  // After a refusal or a finished transfer it can be changed for the next one.
  for (const phase of ["idle", "selecting", "entering-code", "completed", "error"]) {
    assert.equal(settingLocked(phase), false, phase);
  }
});
