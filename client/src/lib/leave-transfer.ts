import { resetTransfer, setTransfer, transfer } from "../stores/transfer";
import { acceptTransfer, cancelTransfer } from "./tauri-bridge";
import { endSession } from "./end-session.mjs";
import { newSession } from "./start-session.mjs";

export const backend = { answer: acceptTransfer, cancel: cancelTransfer };

/**
 * Go home, and end the session first. While it may still be running, the screen stays,
 * and with it the button to try again.
 */
export async function leaveTransfer(how: "cancel" | "decline" = "cancel") {
  const sessionId = transfer.sessionId;
  const ended = !sessionId || (await endSession(sessionId, backend, how === "decline"));
  if (transfer.sessionId !== sessionId) return;
  if (ended) resetTransfer();
  else setTransfer("stopFailed", true);
}

/** A start that was abandoned before its answer came. If it cannot be cancelled, it is shown. */
export async function cancelAbandoned(sessionId: string) {
  if (await endSession(sessionId, backend)) return;
  if (!transfer.sessionId) setTransfer({ ...newSession(sessionId), stopFailed: true });
}

/** Whether a transfer may be running although somebody wanted to stop it. */
export function mayStillRun() {
  return transfer.stopFailed && transfer.phase !== "completed" && transfer.phase !== "error";
}
