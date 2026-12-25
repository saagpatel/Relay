import { createSignal } from "solid-js";

/**
 * What the window knows of the rule "Require post-quantum lock". The backend keeps the
 * rule. This only asks and repeats the answer, one question or change after the other,
 * so no answer is older than the one before it.
 * @param {{ get: () => Promise<boolean>, set: (required: boolean) => Promise<void> }} backend
 */
export function createLockRule(backend) {
  // Told again when the answer is the same: a click has moved the box in the meantime.
  const [required, setRequired] = createSignal(undefined, { equals: false });
  const [saving, setSaving] = createSignal(0);
  const [failed, setFailed] = createSignal(false);
  let last = Promise.resolve();
  const next = (step) => (last = last.then(step));

  async function read() {
    setRequired(await backend.get().catch(() => undefined));
  }

  return {
    /** What the backend said last, or undefined when it is not known. */
    required,
    /** The last change was answered with an error. It may have worked all the same. */
    failed,
    /** A change waits for its answer, or got an error. */
    unconfirmed: () => saving() > 0 || failed(),
    refresh: () => next(read),
    change(on) {
      setSaving((n) => n + 1);
      return next(async () => {
        setFailed(await backend.set(on).then(() => false, () => true));
        await read();
        setSaving((n) => n - 1);
      });
    },
  };
}
