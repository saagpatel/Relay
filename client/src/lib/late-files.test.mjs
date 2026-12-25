import { test } from "node:test";
import assert from "node:assert/strict";
import { addFiles, resetTransfer, setTransfer, transfer } from "../stores/transfer.ts";

test("files are taken on the send screen only, and never by a start on its way", () => {
  setTransfer({ phase: "selecting", selectedFiles: ["one"] });
  addFiles(["two"]);
  assert.deepEqual([...transfer.selectedFiles], ["one", "two"]);
  assert.equal(transfer.starting, false);
  setTransfer("starting", "waiting");
  addFiles(["late"]);
  assert.equal(transfer.starting, "refused");
  // The code waits now, and the first picker is still open.
  setTransfer({ starting: false, phase: "waiting" });
  addFiles(["later"]);
  assert.deepEqual([...transfer.selectedFiles], ["one", "two"]);
  resetTransfer();
  assert.deepEqual([transfer.starting, transfer.selectedFiles.length], [false, 0]);
});
