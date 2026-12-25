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
 * A session can fail before the answer with its id is here. Its events are kept
 * while a start is on its way, and heard once the screen knows the session.
 */
export function createEarlyEvents() {
  let starts = 0;
  let kept = [];
  let listener = () => {};
  return {
    /** Who hears the kept events. */
    listen(handler) {
      listener = handler;
    },
    /** For an event of a session the screen does not know. */
    keep(event) {
      if (starts > 0) kept.push(event);
    },
    begin() {
      starts += 1;
    },
    replay(sessionId) {
      for (const event of kept.filter((e) => e.session_id === sessionId)) listener(event);
    },
    end() {
      starts -= 1;
      if (starts === 0) kept = [];
    },
  };
}

export const earlyEvents = createEarlyEvents();

/**
 * Every start of a transfer goes through here. It waits for `ready` first, and when that
 * fails, nothing is started.
 *
 * `start` gets `values`, as they are now: whatever changes on the screen during the wait
 * belongs to a later start. So it must read nothing else.
 *
 * Run `start` under `guard` and hand the new session, and the backend's whole
 * answer, to `apply`. The answer is the session id, or has it in `session_id`. If the start
 * was abandoned meanwhile, the session is cancelled instead, and a late error
 * is dropped.
 */
export async function startSession(guard, start, { values, ready, apply, cancel, fail, early = earlyEvents }) {
  const now = values.map((value) => (Array.isArray(value) ? [...value] : value));
  const token = guard.begin();
  if (token === null) return;
  early.begin();
  try {
    await ready();
    if (!guard.isCurrent(token)) return;
    const answer = await start(...now);
    const sessionId = typeof answer === "string" ? answer : answer.session_id;
    if (guard.isCurrent(token)) {
      apply(newSession(sessionId), answer);
      early.replay(sessionId);
    } else await cancel(sessionId).catch(() => undefined);
  } catch (e) {
    if (guard.isCurrent(token)) fail(e);
  } finally {
    guard.end(token);
    early.end();
  }
}
