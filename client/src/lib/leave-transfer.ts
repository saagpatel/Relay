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

/**
 * A start that was abandoned before its answer came: the screen has gone already, because
 * until now there was no session to end. If it cannot be ended after a few tries, it comes
 * back on screen with the warning.
 */
export async function cancelAbandoned(sessionId: string, role: "sender" | "receiver") {
  for (let tries = 0; tries < 3; tries++) {
    if (tries > 0) await new Promise((resolve) => setTimeout(resolve, 300));
    if (await endSession(sessionId, backend)) return;
  }
  // Another transfer that has begun meanwhile keeps the screen.
  if (transfer.sessionId) return console.error("Could not cancel", sessionId);
  const phase = role === "sender" ? "waiting" : "connecting";
  setTransfer({ ...newSession(sessionId), role, phase, stopFailed: true });
}

/** Whether a transfer may be running although somebody wanted to stop it. */
export function mayStillRun() {
  return transfer.stopFailed && transfer.phase !== "completed" && transfer.phase !== "error";
}
