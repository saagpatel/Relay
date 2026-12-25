import { parseRequirePostQuantum, REQUIRE_POST_QUANTUM_KEY } from "./require-post-quantum.mjs";

/**
 * The settings at the start. Storage can be blocked, and then already asking for it
 * throws: the app still opens, with the usual values and the stricter lock.
 * @param {() => { getItem(key: string): string | null }} storage
 */
export function loadSettings(storage) {
  const read = (key) => {
    try {
      return storage().getItem(key);
    } catch {
      return null;
    }
  };
  let requirePostQuantum = true;
  try {
    requirePostQuantum = parseRequirePostQuantum(storage().getItem(REQUIRE_POST_QUANTUM_KEY));
  } catch {
    // Not known counts as required.
  }
  return {
    signalServerUrl: read("relay:signalServerUrl") || "ws://localhost:8080",
    defaultSaveDir: read("relay:defaultSaveDir") || "",
    theme: read("relay:theme") || "system",
    requirePostQuantum,
  };
}
