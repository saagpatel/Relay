import { test } from "node:test";
import assert from "node:assert/strict";
import { refuseFiles, resetTransfer, setShowSettings, setTransfer, thisVisit } from "../stores/transfer.ts";

const home = resetTransfer;
const send = () => setTransfer({ phase: "selecting", role: "sender" });
const settings = () => (setShowSettings(true), setShowSettings(false));

for (const [name, screen, trip] of [
  ["Settings from the first screen", home, settings],
  ["Settings from the send screen", send, settings],
  ["Send and Back", home, () => (send(), home())],
  ["Back and Send", send, () => (home(), send())],
  ["a start that ended", send, () => (setTransfer("starting", "waiting"), setTransfer("starting", false))],
  ["another session", send, () => (setTransfer("sessionId", "s1"), setTransfer("sessionId", ""))],
  ["a code that waited", send, () => (setTransfer("phase", "waiting"), send())],
  ["another role", send, () => (setTransfer("role", "receiver"), send())],
]) {
  test(`back on the very same screen is another visit: ${name}`, () => {
    home();
    screen();
    const here = thisVisit();
    assert.equal(here(), true);
    trip();
    assert.equal(here(), false);
    assert.equal(thisVisit()(), true);
  });
}

test("a visit goes on while the person stays", () => {
  home();
  send();
  const before = thisVisit();
  setTransfer("starting", "waiting");
  assert.equal(before(), false, "a start fixes the files");
  const here = thisVisit();
  // Files are refused, and something else about the screen changes.
  assert.equal(refuseFiles(), true);
  setTransfer({ selectedFiles: ["one"], error: "x", connectionType: "direct" });
  send();
  assert.equal(here(), true);
});
