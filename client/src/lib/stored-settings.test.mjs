import { test } from "node:test";
import assert from "node:assert/strict";
import { loadSettings } from "./stored-settings.mjs";

const usual = {
  signalServerUrl: "ws://localhost:8080",
  defaultSaveDir: "",
  theme: "system",
  requirePostQuantum: false,
};

test("an empty storage gives the usual values, with the lock not required", () => {
  assert.deepEqual(loadSettings(() => ({ getItem: () => null })), usual);
});

test("stored values are used", () => {
  const stored = {
    "relay:signalServerUrl": "wss://relay.example",
    "relay:defaultSaveDir": "/tmp/x",
    "relay:theme": "dark",
    "relay:requirePostQuantum": "true",
  };
  assert.deepEqual(loadSettings(() => ({ getItem: (key) => stored[key] })), {
    signalServerUrl: "wss://relay.example",
    defaultSaveDir: "/tmp/x",
    theme: "dark",
    requirePostQuantum: true,
  });
});

test("blocked storage does not keep the app from opening, and requires the lock", () => {
  const refuse = () => {
    throw new Error("SecurityError");
  };
  for (const storage of [refuse, () => ({ getItem: refuse })]) {
    assert.deepEqual(loadSettings(storage), { ...usual, requirePostQuantum: true });
  }
});
