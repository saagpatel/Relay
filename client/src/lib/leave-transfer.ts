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
/** What came of "Try again". */
const [retry, setRetry] = createSignal<"" | "trying" | "failed">("");
export { unstopped, retry };

/** Over for certain. The end can be reported before a cancel fails. */
const over = new Set<string>();

export function couldNotStop(sessionId: string) {
  if (over.has(sessionId)) return;
  setUnstopped((ids) => (ids.includes(sessionId) ? ids : [...ids, sessionId]));
}

/** The backend says that a session is over, or it has been stopped after all. */
export function hasEnded(sessionId: string) {
  over.add(sessionId);
  setUnstopped((ids) => ids.filter((id) => id !== sessionId));
  if (unstopped().length === 0) setRetry("");
}

async function stop(sessionId: string, decline = false) {
  const ended = await endSession(sessionId, backend, decline);
  if (ended) hasEnded(sessionId);
  else couldNotStop(sessionId);
  return ended;
}

/** Unless another transfer is on screen by now, or this one was done before it could be stopped. */
function goHome(sessionId: string) {
  if (transfer.sessionId === sessionId && transfer.phase !== "completed") resetTransfer();
}

/** Go home, and end the session first. The screen stays while it may still be running. */
export async function leaveTransfer(how: "cancel" | "decline" = "cancel") {
  const sessionId = transfer.sessionId;
  const ended = !sessionId || (await stop(sessionId, how === "decline"));
  if (ended) goHome(sessionId);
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
  if (retry() === "trying") return;
  setRetry("trying");
  for (const sessionId of unstopped()) {
    if (await stop(sessionId)) goHome(sessionId);
  }
  setRetry(unstopped().length > 0 ? "failed" : "");
}
