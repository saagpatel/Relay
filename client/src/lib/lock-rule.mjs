import { createSignal } from "solid-js";

/**
 * What the window knows of the rule "Require post-quantum lock". The backend keeps the
 * rule. This only asks and repeats the answer. It waits for each answer before the next
 * question or change, because two at once can end in either order there.
 * @param {{ get: () => Promise<boolean>, set: (required: boolean) => Promise<void> }} backend
 */
export function createLockRule(backend) {
  // Told again when the answer is the same: a click has moved the box in the meantime.
  const [required, setRequired] = createSignal(undefined, { equals: false });
  const [saving, setSaving] = createSignal(0);
  const [error, setError] = createSignal(undefined);
  let last = Promise.resolve();
  const next = (step) => (last = last.then(step));

  async function read() {
    setRequired(await backend.get().catch(() => undefined));
  }

  return {
    /** What the backend said last, or undefined when it is not known. */
    required,
    /** What the backend said when the last change failed. It may have worked all the same. */
    error,
    /** A change waits for its answer, or got an error. */
    unconfirmed: () => saving() > 0 || error() !== undefined,
    refresh: () => next(read),
    change(on) {
      setSaving((n) => n + 1);
      return next(async () => {
        setError(await backend.set(on).then(() => undefined, String));
        await read();
        setSaving((n) => n - 1);
      });
    },
  };
}
