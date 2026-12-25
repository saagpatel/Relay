import { test } from "node:test";
import assert from "node:assert/strict";
import { createStartGuard } from "./start-guard.mjs";
import { createEarlyEvents, startSession } from "./start-session.mjs";

/** A screen whose last session used the new lock, and the calls it received. */
function screen() {
  const state = { sessionId: "old", connectionType: "direct", connectionLock: "post_quantum" };
  const cancelled = [];
  const errors = [];
  return {
    state,
    cancelled,
    errors,
    on: {
      apply: (session) => Object.assign(state, session),
      cancel: async (id) => cancelled.push(id),
      fail: (e) => errors.push(e),
    },
  };
}

test("a new session does not keep the lock of the one before it", async () => {
  const { state, on } = screen();
  await startSession(createStartGuard(), async () => "new", on);
  assert.deepEqual(state, {
    sessionId: "new",
    connectionType: "negotiating",
    connectionLock: "unknown",
  });
});

test("the sender's answer carries the session id and more", async () => {
  const { state, on } = screen();
  let answer;
  const apply = (session, a) => (on.apply(session), (answer = a));
  await startSession(createStartGuard(), async () => ({ session_id: "s2", code: "7-a-b" }), { ...on, apply });
  assert.equal(state.sessionId, "s2");
  assert.equal(state.connectionLock, "unknown");
  assert.equal(answer.code, "7-a-b");
});

test("a start cancelled before its answer is cancelled, not applied", async () => {
  const guard = createStartGuard();
  const { state, cancelled, on } = screen();
  let answer;
  const first = startSession(guard, () => new Promise((resolve) => (answer = resolve)), on);
  guard.invalidate();
  await startSession(guard, async () => "second", on);
  answer("first");
  await first;
  assert.equal(state.sessionId, "second");
  assert.deepEqual(cancelled, ["first"]);
});

test("only the current start reports its error", async () => {
  const guard = createStartGuard();
  const { errors, on } = screen();
  let refuse;
  const stale = startSession(guard, () => new Promise((_, reject) => (refuse = reject)), on);
  guard.invalidate();
  refuse(new Error("late"));
  await stale;
  assert.deepEqual(errors, []);
  await startSession(guard, () => Promise.reject(new Error("now")), on);
  assert.equal(errors.length, 1);
});

test("an error that comes before the answer is heard once the session is known", async () => {
  const early = createEarlyEvents();
  const { state, on } = screen();
  early.listen((event) => {
    assert.equal(event.session_id, state.sessionId);
    state.phase = event.type;
  });
  early.keep({ type: "nothing was starting", session_id: "s3" });
  const start = async () => {
    early.keep({ type: "another session", session_id: "s2" });
    early.keep({ type: "error", session_id: "s3" });
    return "s3";
  };
  await startSession(createStartGuard(), start, { ...on, early });
  assert.equal(state.phase, "error");
  // Nothing is kept for later.
  state.phase = "connecting";
  await startSession(createStartGuard(), async () => "s3", { ...on, early });
  assert.equal(state.phase, "connecting");
});

test("the events of an abandoned start are not heard", async () => {
  const early = createEarlyEvents();
  const guard = createStartGuard();
  const { cancelled, on } = screen();
  early.listen(() => assert.fail("nobody waits for this session"));
  const start = async () => {
    early.keep({ type: "error", session_id: "gone" });
    guard.invalidate();
    return "gone";
  };
  await startSession(guard, start, { ...on, early });
  assert.deepEqual(cancelled, ["gone"]);
});
