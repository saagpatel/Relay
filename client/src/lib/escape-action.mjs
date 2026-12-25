/**
 * What Escape does in each phase. "cancel" and "decline" tell the backend
 * before the screen goes home; without that the session would live on there,
 * and the sender of an offer would wait for an answer. "leave" is for screens
 * with no session behind them.
 * @param {string} phase
 * @returns {"cancel" | "decline" | "leave" | "none"}
 */
export function escapeAction(phase) {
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
