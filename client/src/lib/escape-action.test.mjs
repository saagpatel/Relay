import { test } from "node:test";
import assert from "node:assert/strict";
import { escapeAction } from "./escape-action.mjs";

test("Escape on an offer declines it", () => {
  assert.equal(escapeAction("offer", false), "decline");
});

test("Escape cancels whatever has a session running", () => {
  for (const phase of ["waiting", "connecting", "transferring"]) {
    assert.equal(escapeAction(phase, false), "cancel", phase);
  }
});

test("Escape only leaves a screen with no session, and does nothing at home", () => {
  for (const phase of ["selecting", "entering-code", "completed", "error"]) {
    assert.equal(escapeAction(phase, false), "leave", phase);
  }
  assert.equal(escapeAction("idle", false), "none");
});

test("with Settings open Escape closes Settings, whatever is behind it", () => {
  for (const phase of ["idle", "offer", "waiting", "transferring", "error"]) {
    assert.equal(escapeAction(phase, true), "close-settings", phase);
  }
});
