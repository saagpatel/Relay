/**
 * End a session, by declining its offer or by cancelling it. An offer takes only one
 * answer, so after Accept a decline is refused, and files may be on their way: then
 * the session is cancelled. Cancelling one that has ended already succeeds.
 * Returns whether the session has ended. If not, it may still be running.
 */
export async function endSession(sessionId, { answer, cancel }, decline = false) {
  if (decline) {
    try {
      await answer(sessionId, false);
      return true;
    } catch {
      // Cancel it instead.
    }
  }
  try {
    await cancel(sessionId);
    return true;
  } catch {
    return false;
  }
}

// Outside the screen: the offer stays there until the first file comes, also when
// Settings was opened in between.
let accepted = "";

/**
 * Accept an offer. It takes only one answer, so a second Accept does nothing. If the
 * answer does not arrive, the session is ended. Returns null, or the error and whether
 * that worked.
 */
export async function acceptOffer(sessionId, backend) {
  if (accepted === sessionId) return null;
  accepted = sessionId;
  try {
    await backend.answer(sessionId, true);
    return null;
  } catch (error) {
    const ended = await endSession(sessionId, backend);
    // It is still on screen, and Accept with it. By now it may be the turn of another.
    if (!ended && accepted === sessionId) accepted = "";
    return { error, ended };
  }
}
