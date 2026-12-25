import { createSignal } from "solid-js";

/** How long an old answer stands while the backend owes a new one. */
const PATIENCE_MS = 2000;

const NOT_STARTED =
  "Relay is still waiting to hear whether the change of the lock setting was saved, " +
  "so no transfer was started. Try again in a moment, or restart Relay.";

/**
 * What the window knows of the rule "Require post-quantum lock". The backend keeps the
 * rule. This only asks and repeats the answer. A change waits for the answer to the one
 * before it, because two at once can end in either order there.
 * @param {{ get: () => Promise<boolean>, set: (required: boolean) => Promise<void> }} backend
 */
export function createLockRule(backend) {
  const [required, setRequired] = createSignal(undefined);
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal(undefined);
  /** The changes without an answer, and the end of the last one. */
  let waiting = 0;
  let last = Promise.resolve();
  /** The newest question. A change makes the questions before it old, too. */
  let asked = 0;

  /** Runs while the backend owes an answer. A new change, and each step of it, starts it anew. */
  let limit;
  function owed() {
    clearTimeout(limit);
    limit = setTimeout(() => {
      limit = undefined;
      setRequired(undefined);
      if (waiting === 0) setSaving(false);
    }, PATIENCE_MS);
  }

  async function read() {
    // The last change asks when it is done.
    if (waiting > 0) return;
    const mine = ++asked;
    // Not anew: asking often must not make an old answer stand for longer.
    if (limit === undefined) owed();
    const answer = await backend.get().catch(() => undefined);
    if (mine !== asked) return;
    clearTimeout(limit);
    limit = undefined;
    setRequired(answer);
    setSaving(false);
  }

  return {
    /**
     * What the window shows: what the backend said last, or what was asked of it since.
     * Undefined when nobody knows: after an error, or when an answer takes too long.
     */
    required,
    /** What the backend said when the last change failed. It may have worked all the same. */
    error,
    /** A change waits for its answer, or the window has not heard yet what holds since. */
    saving,
    /** The same, or the last change got an error. */
    unconfirmed: () => saving() || error() !== undefined,
    refresh: read,
    change(on) {
      asked += 1;
      if (waiting === 0) owed();
      waiting += 1;
      setSaving(true);
      setRequired(on);
      last = last.then(async () => {
        // Gone in between, so that the same error is announced again.
        setError(undefined);
        const reason = await backend.set(on).then(() => undefined, String);
        waiting -= 1;
        owed();
        setError(reason);
        // It may have worked all the same.
        if (reason !== undefined && waiting === 0) setRequired(undefined);
      });
      return last.then(read);
    },
    /**
     * For the start of a transfer: ends when no change waits for its answer, so that the
     * start finds the rule that holds. Fails when that takes too long.
     */
    async settled() {
      let timer;
      const late = new Promise((_, reject) => {
        timer = setTimeout(() => reject(NOT_STARTED), PATIENCE_MS);
      });
      try {
        while (waiting > 0) await Promise.race([last, late]);
      } finally {
        clearTimeout(timer);
      }
    },
  };
}
