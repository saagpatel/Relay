/**
 * What to do with an event: "apply" it, "keep" it for a session that is not known
 * yet, or "drop" it. Errors overtake other events on their way here, so once a
 * session has ended, nothing older may bring it back.
 */
export function eventFate(phase, sessionId, event) {
  if (!sessionId || event.session_id !== sessionId) return "keep";
  return phase === "completed" || phase === "error" ? "drop" : "apply";
}

export function phaseForState(current, role, state) {
  if (state === "connecting") return role === "receiver" ? "connecting" : current;
  if (state === "waiting") return role === "sender" ? "waiting" : current;
  if (state === "transferring") return "transferring";
  return current;
}
