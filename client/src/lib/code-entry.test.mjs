import { test } from "node:test";
import assert from "node:assert/strict";
import { cleanNumber, moveChoice, suggest } from "./code-entry.mjs";

test("the number field keeps digits only", () => {
  assert.equal(cleanNumber("7-"), "7");
  assert.equal(cleanNumber("-"), "");
  assert.equal(cleanNumber("a1b2"), "12");
  assert.equal(cleanNumber("007"), "7");
  assert.equal(cleanNumber("1234567"), "12345");
});

test("suggestions start with what was typed, in any case, at most five", () => {
  const words = ["cabin", "cable", "cactus", "camel", "canoe", "canyon", "delta"];
  assert.deepEqual(suggest(words, "CAB"), ["cabin", "cable"]);
  assert.equal(suggest(words, "ca").length, 5);
  assert.deepEqual(suggest(words, ""), []);
  assert.deepEqual(suggest(words, "x"), []);
});

test("arrow keys go through the suggestions and round both ends", () => {
  assert.equal(moveChoice("ArrowDown", -1, 3), 0);
  assert.equal(moveChoice("ArrowDown", 0, 3), 1);
  assert.equal(moveChoice("ArrowDown", 2, 3), 0);
  assert.equal(moveChoice("ArrowUp", -1, 3), 2);
  assert.equal(moveChoice("ArrowUp", 0, 3), 2);
  assert.equal(moveChoice("ArrowUp", 2, 3), 1);
});

test("without suggestions nothing is chosen, and other keys change nothing", () => {
  assert.equal(moveChoice("ArrowDown", 0, 0), -1);
  assert.equal(moveChoice("a", 1, 3), 1);
});

import plantedAssert from "node:assert/strict";
import { test as plantedTest } from "node:test";
plantedTest("planted", () => plantedAssert.equal(1, 2));
