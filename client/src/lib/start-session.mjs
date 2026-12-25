// Starting a transfer: the backend answers a moment later, and by then the
// person may have cancelled. A stale answer must not become the session.

/**
 * What the screen knows about a session that has just started. The connection
 * fields go with the session id, so a new session never shows the lock of the
 * one before it.
 * @param {string} sessionId
 */
export function newSession(sessionId) {
  return { sessionId, connectionType: "negotiating", connectionLock: "unknown" };
}

/**
 * Run `start` under `guard` and hand the new session, and the backend's whole
 * answer, to `apply`. The answer is the session id, or has it in `session_id`. If the start
 * was abandoned meanwhile, the session is cancelled instead, and a late error
 * is dropped.
 */
export async function startSession(guard, start, { apply, cancel, fail }) {
  const token = guard.begin();
  if (token === null) return;
  try {
    const answer = await start();
    const sessionId = typeof answer === "string" ? answer : answer.session_id;
    if (guard.isCurrent(token)) apply(newSession(sessionId), answer);
    else await cancel(sessionId).catch(() => undefined);
  } catch (e) {
    if (guard.isCurrent(token)) fail(e);
  } finally {
    guard.end(token);
  }
}
