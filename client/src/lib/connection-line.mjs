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
  unnamedOlder: "Connected, older lock",
  connecting: "Connecting",
};

/**
 * What the screen stores for a connection event. A connection type this copy
 * does not know becomes "other", never "direct"; and only a direct connection
 * whose event says exactly "post_quantum" is stored as post-quantum.
 * @param {unknown} type
 * @param {unknown} lock
 */
export function connectionForEvent(type, lock) {
  const connectionType = type === "direct" || type === "relay" ? type : "other";
  return {
    connectionType,
    connectionLock:
      connectionType === "direct" && lock === "post_quantum" ? "post_quantum" : "classical",
  };
}

/** @param {string} connectionType
 *  @param {string} lock */
export function connectionLine(connectionType, lock) {
  if (connectionType === "negotiating") return LINES.connecting;
  if (connectionType === "relay") return LINES.relayedOlder;
  if (connectionType !== "direct") return LINES.unnamedOlder;
  return lock === "post_quantum" ? LINES.directPostQuantum : LINES.directOlder;
}

/** "ok" for the new lock, "notice" for the older lock, "idle" before a connection exists. */
export function connectionTone(connectionType, lock) {
  if (connectionType === "negotiating") return "idle";
  return connectionType === "direct" && lock === "post_quantum" ? "ok" : "notice";
}
