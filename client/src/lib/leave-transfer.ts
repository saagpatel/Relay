import { createSignal } from "solid-js";
import { resetTransfer, transfer } from "../stores/transfer";
import { acceptTransfer, cancelTransfer } from "./tauri-bridge";
import { endSession } from "./end-session.mjs";

export const backend = { answer: acceptTransfer, cancel: cancelTransfer };

/**
 * Sessions that somebody wanted to stop and that may still be running. By their own
 * ids, because another transfer may be on screen by now.
 */
const [unstopped, setUnstopped] = createSignal<string[]>([]);
export { unstopped };

export function couldNotStop(sessionId: string) {
  setUnstopped((ids) => (ids.includes(sessionId) ? ids : [...ids, sessionId]));
}

/** The backend says that a session is over, or it has been stopped after all. */
export function hasEnded(sessionId: string) {
  setUnstopped((ids) => ids.filter((id) => id !== sessionId));
}

async function stop(sessionId: string, decline = false) {
  const ended = await endSession(sessionId, backend, decline);
  if (ended) hasEnded(sessionId);
  else couldNotStop(sessionId);
  return ended;
}

/** Go home, and end the session first. The screen stays while it may still be running. */
export async function leaveTransfer(how: "cancel" | "decline" = "cancel") {
  const sessionId = transfer.sessionId;
  const ended = !sessionId || (await stop(sessionId, how === "decline"));
  if (ended && transfer.sessionId === sessionId) resetTransfer();
}

/**
 * A start that was abandoned before its answer came. Its screen has gone already,
 * because until now there was no session to end.
 */
export async function cancelAbandoned(sessionId: string) {
  for (let tries = 1; !(await stop(sessionId)) && tries < 3; tries++) {
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
}

/** Once more for each that could not be stopped. */
export async function stopAgain() {
  for (const sessionId of unstopped()) {
    const ended = await stop(sessionId);
    if (ended && transfer.sessionId === sessionId) resetTransfer();
  }
}
