import { createComputed, createMemo, createRoot, on } from "solid-js";

/**
 * For answers that come later, like the one of a file picker. By then the person may have
 * left the screen, and may even be back on it: that is another visit.
 * @param {() => string} screen Says where the person is. Each change of it ends a visit.
 * @returns {() => () => boolean} Taken before the wait, it says after it whether the same
 * visit still goes on.
 */
export function createVisits(screen) {
  let visit = 0;
  createRoot(() => createComputed(on(createMemo(screen), () => (visit += 1))));
  return () => {
    const mine = visit;
    return () => mine === visit;
  };
}
