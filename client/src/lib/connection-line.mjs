// The one-line description of a connection, shown in the status bar.
//
// The Rust side names the key exchange that secured a direct connection
// ("post_quantum" or "classical") in the connection event. Only an explicit
// "post_quantum" on a direct connection earns the new-lock wording; anything
// else, including a missing or unknown value, reads as the older lock.

export const LINES = {
  directPostQuantum: "Direct, post-quantum lock",
  directOlder: "Direct, older lock",
  relayedOlder: "Relayed, older lock",
  connecting: "Connecting",
};

/** @param {"direct" | "relay" | "negotiating"} connectionType
 *  @param {string} lock */
export function connectionLine(connectionType, lock) {
  if (connectionType === "relay") return LINES.relayedOlder;
  if (connectionType === "direct") {
    return lock === "post_quantum" ? LINES.directPostQuantum : LINES.directOlder;
  }
  return LINES.connecting;
}

/**
 * The lock the screen stores for a connection event. Only a direct connection
 * whose event says exactly "post_quantum" is post-quantum; a relayed one, a
 * missing value or any other text is the older lock.
 * @param {string} connectionType
 * @param {string} lock
 */
export function lockForEvent(connectionType, lock) {
  return connectionType !== "relay" && lock === "post_quantum"
    ? "post_quantum"
    : "classical";
}

/** "ok" for the new lock, "notice" for the older lock, "idle" before a connection exists. */
export function connectionTone(connectionType, lock) {
  if (connectionType === "direct" && lock === "post_quantum") return "ok";
  if (connectionType === "direct" || connectionType === "relay") return "notice";
  return "idle";
}
