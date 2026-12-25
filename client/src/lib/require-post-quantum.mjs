// The "Require post-quantum lock" setting is a safety rule, so reading and
// saving it fail toward "required", never toward "not required".

export const REQUIRE_POST_QUANTUM_KEY = "relay:requirePostQuantum";

/**
 * Only a missing value or the exact text "false" means off. Anything else in
 * storage, including a damaged or hand-edited value, means required.
 * @param {string | null | undefined} raw
 */
export function parseRequirePostQuantum(raw) {
  return !(raw === null || raw === undefined || raw === "false");
}

/**
 * What is stored now. Another open copy of Relay may have changed it. If it cannot be
 * read, the lock is required.
 * @param {() => { getItem(key: string): string | null }} storage asked for only here,
 *   because a browser that blocks storage refuses that already
 */
export function readRequirePostQuantum(storage) {
  try {
    return parseRequirePostQuantum(storage().getItem(REQUIRE_POST_QUANTUM_KEY));
  } catch {
    return true;
  }
}

/**
 * Calls `refresh` when another open copy of Relay may have changed the setting: when the
 * browser says so, and when this window comes to the front, because two copies need not
 * hear of each other. Returns what ends it.
 * @param {EventTarget} target the window
 * @param {() => void} refresh
 */
export function watchRequirePostQuantum(target, refresh) {
  const events = ["storage", "focus"];
  for (const event of events) target.addEventListener(event, refresh);
  return () => {
    for (const event of events) target.removeEventListener(event, refresh);
  };
}

/**
 * Save before the setting changes on screen. Returns false when the browser
 * refused to store it (full, blocked), so the caller can leave the setting as
 * it was and say so, instead of showing a rule that will not survive a restart.
 * @param {() => { setItem(key: string, value: string): void }} storage asked for
 *   only here, because a browser that blocks storage refuses that already
 * @param {boolean} value
 */
export function saveRequirePostQuantum(storage, value) {
  try {
    storage().setItem(REQUIRE_POST_QUANTUM_KEY, String(value));
    return true;
  } catch {
    return false;
  }
}
