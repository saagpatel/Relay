import { readRequirePostQuantum } from "./require-post-quantum.mjs";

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
  return {
    signalServerUrl: read("relay:signalServerUrl") || "ws://localhost:8080",
    defaultSaveDir: read("relay:defaultSaveDir") || "",
    theme: read("relay:theme") || "system",
    requirePostQuantum: readRequirePostQuantum(storage),
  };
}
