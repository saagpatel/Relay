/**
 * Decline an offer. An offer takes only one answer, so after Accept a decline is
 * refused, and files may be on their way: then the session is cancelled. If that
 * is refused too, the session has ended.
 */
export async function declineOffer(sessionId, { answer, cancel }) {
  try {
    await answer(sessionId, false);
  } catch {
    await cancel(sessionId).catch(() => undefined);
  }
}
