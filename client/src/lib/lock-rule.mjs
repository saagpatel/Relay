import { createSignal } from "solid-js";

/** How long an old answer stands while the backend owes a new one. */
const PATIENCE_MS = 2000;

/**
 * What the window knows of the rule "Require post-quantum lock". The backend keeps the
 * rule. This only asks and repeats the answer. A change waits for the answer to the one
 * before it, because two at once can end in either order there.
 * @param {{ get: () => Promise<boolean>, set: (required: boolean) => Promise<void> }} backend
 */
export function createLockRule(backend) {
  // Told again when the answer is the same: a click has moved the box in the meantime.
  const [required, setRequired] = createSignal(undefined, { equals: false });
  const [saving, setSaving] = createSignal(0);
  const [error, setError] = createSignal(undefined);
  let last = Promise.resolve();
  /** The newest question or change, and the newest question that was answered. */
  let asked = 0;
  let answered = 0;

  /** From now on older answers do not count, and what is known does not stand for long. */
  function begin() {
    const mine = ++asked;
    setTimeout(() => {
      if (answered < mine) setRequired(undefined);
    }, PATIENCE_MS);
    return mine;
  }

  async function read() {
    // The last change asks when it is done.
    if (saving() > 0) return;
    const mine = begin();
    const answer = await backend.get().catch(() => undefined);
    if (mine !== asked) return;
    answered = mine;
    setRequired(answer);
  }

  return {
    /** What the backend said last, or undefined when it is not known. */
    required,
    /** What the backend said when the last change failed. It may have worked all the same. */
    error,
    /** A change waits for its answer. */
    saving: () => saving() > 0,
    /** A change waits for its answer, or got an error. */
    unconfirmed: () => saving() > 0 || error() !== undefined,
    refresh: read,
    change(on) {
      begin();
      setSaving((n) => n + 1);
      last = last.then(async () => {
        // Gone in between, so that the same error is announced again.
        setError(undefined);
        setError(await backend.set(on).then(() => undefined, String));
        setSaving((n) => n - 1);
      });
      return last.then(read);
    },
  };
}
