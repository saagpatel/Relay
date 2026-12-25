/**
 * What Escape does. It belongs to what is on top: with Settings open it closes
 * Settings, and nothing behind it changes. Otherwise it depends on the phase.
 * "cancel" and "decline" tell the backend before the screen goes home; without
 * that the session would live on there, and the sender of an offer would wait
 * for an answer. "leave" is for screens
 * with no session behind them.
 * @param {string} phase
 * @param {boolean} settingsOpen
 * @returns {"close-settings" | "cancel" | "decline" | "leave" | "none"}
 */
export function escapeAction(phase, settingsOpen) {
  if (settingsOpen) return "close-settings";
  switch (phase) {
    case "idle":
      return "none";
    case "waiting":
    case "connecting":
    case "transferring":
      return "cancel";
    case "offer":
      return "decline";
    default:
      return "leave";
  }
}
