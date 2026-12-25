import test from "node:test";
import assert from "node:assert/strict";
import { eventFate, phaseForState } from "./phase-transition.mjs";

test("sender remains waiting when connecting arrives before or after waiting", () => {
  const first = phaseForState("waiting", "sender", "connecting");
  assert.equal(phaseForState(first, "sender", "waiting"), "waiting");
  const second = phaseForState("selecting", "sender", "waiting");
  assert.equal(phaseForState(second, "sender", "connecting"), "waiting");
});

test("receiver applies its connecting state", () => {
  assert.equal(phaseForState("entering-code", "receiver", "connecting"), "connecting");
});

test("an ended session stays ended when an older event arrives late", () => {
  const late = { type: "stateChanged", session_id: "s1", state: "connecting" };
  assert.equal(eventFate("connecting", "s1", late), "apply");
  assert.equal(eventFate("error", "s1", late), "drop");
  assert.equal(eventFate("completed", "s1", late), "drop");
});

test("an event of a session that is not known is kept", () => {
  assert.equal(eventFate("connecting", "", { session_id: "s1" }), "keep");
  assert.equal(eventFate("error", "s1", { session_id: "s2" }), "keep");
});
