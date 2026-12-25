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

const NOTHING_RUNNING = ["idle", "selecting", "entering-code", "completed", "error"];

/**
 * A transfer reads the setting once, when it starts. While one runs or a code
 * waits, a change on screen would claim a rule that transfer does not follow,
 * so the checkbox is locked then, and in any phase not known to be quiet.
 * @param {string} phase
 */
export function settingLocked(phase) {
  return !NOTHING_RUNNING.includes(phase);
}
