import { test } from "node:test";
import assert from "node:assert/strict";
import { startReceive, startSend } from "./tauri-bridge.ts";

/** What reaches the backend for a call. */
async function sent(call) {
  let got;
  globalThis.window = {
    __TAURI_INTERNALS__: { invoke: async (command, args) => void (got = [command, args]) },
  };
  try {
    await call();
  } finally {
    delete globalThis.window;
  }
  return got;
}

test("both starts hand over the required lock under the name the backend knows", async () => {
  for (const requirePostQuantum of [true, false]) {
    assert.deepEqual(await sent(() => startSend(["/a"], "ws://x", requirePostQuantum)), [
      "start_send",
      { filePaths: ["/a"], signalServerUrl: "ws://x", requirePostQuantum },
    ]);
    assert.deepEqual(await sent(() => startReceive("7-a-b", "/d", undefined, requirePostQuantum)), [
      "start_receive",
      { code: "7-a-b", saveDir: "/d", signalServerUrl: undefined, requirePostQuantum },
    ]);
  }
});
