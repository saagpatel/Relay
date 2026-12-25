/**
 * Keeps the box of "Require post-quantum lock" at what is saved. Another open copy of Relay
 * may change it at any time, so it is read again after each change and whenever asked.
 * @param {{ get: () => Promise<boolean>, set: (required: boolean) => Promise<void> }} saved
 * @param {(required: boolean) => void} show
 */
export function lockRule(saved, show) {
  let latest = 0;
  /** The save before this one. They go one after the other, so the last click wins. */
  let before = Promise.resolve(true);

  /** An answer that something newer has overtaken is not shown. */
  async function refresh() {
    const mine = ++latest;
    // What cannot be read counts as required, as it does at the start of a transfer.
    const required = await saved.get().catch(() => true);
    if (mine === latest) show(required);
  }

  /** Returns false when the change could not be saved. */
  async function change(required) {
    const mine = ++latest;
    before = before.then(() =>
      saved.set(required).then(
        () => true,
        () => false
      )
    );
    const done = await before;
    if (mine === latest) await refresh();
    return done;
  }

  return { refresh, change };
}
