import { test } from "node:test";
import assert from "node:assert/strict";
import { escapeAction } from "./escape-action.mjs";

test("Escape on an offer declines it", () => {
  assert.equal(escapeAction("offer"), "decline");
});

test("Escape cancels whatever has a session running", () => {
  for (const phase of ["waiting", "connecting", "transferring"]) {
    assert.equal(escapeAction(phase), "cancel", phase);
  }
});

test("Escape only leaves a screen with no session, and does nothing at home", () => {
  for (const phase of ["selecting", "entering-code", "completed", "error"]) {
    assert.equal(escapeAction(phase), "leave", phase);
  }
  assert.equal(escapeAction("idle"), "none");
});
