import { createLockRule } from "../lib/lock-rule.mjs";
import { getRequirePostQuantum, setRequirePostQuantum } from "../lib/tauri-bridge";

/** Outside the Settings screen, so a change that fails is known after it closes. */
export const lockRule = createLockRule({
  get: getRequirePostQuantum,
  set: setRequirePostQuantum,
});
