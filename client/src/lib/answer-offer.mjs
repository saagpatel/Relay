// Outside the screen: the offer stays there until the first file comes, also when
// Settings was opened in between.
let accepted = "";

/**
 * Accept an offer. It takes only one answer, so a second Accept does nothing. If the
 * answer does not arrive, the session is cancelled before the error is shown, so that
 * no transfer goes on behind it.
 */
export async function acceptOffer(sessionId, { answer, cancel }) {
  if (accepted === sessionId) return;
  accepted = sessionId;
  try {
    await answer(sessionId, true);
  } catch (e) {
    await cancel(sessionId).catch(() => undefined);
    throw e;
  }
}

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
