import { createLockRule } from "../lib/lock-rule.mjs";
import { getConnectHomes, setConnectHomes } from "../lib/tauri-bridge";
import { lockRule } from "./lock-rule";

/** "Try direct connections between homes": kept, asked and changed as the lock rule is. */
export const connectHomes = createLockRule({
  get: getConnectHomes,
  set: setConnectHomes,
});

/** For the start of a transfer: neither setting has a change that waits for its answer. */
export async function settingsSettled() {
  await lockRule.settled();
  await connectHomes.settled();
}
