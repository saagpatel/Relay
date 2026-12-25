// The rules behind the transfer code fields: what the number field keeps, which
// words are suggested, and which suggestion the arrow keys choose.

/**
 * The number as the field keeps it: digits only, no leading zero, at most five.
 * @param {string} typed
 */
export function cleanNumber(typed) {
  return typed.replace(/\D/g, "").replace(/^0+/, "").slice(0, 5);
}

/**
 * Up to five words that start with what was typed; none for an empty field.
 * @param {readonly string[]} words
 * @param {string} typed
 */
export function suggest(words, typed) {
  if (typed === "") return [];
  const start = typed.toLowerCase();
  return words.filter((word) => word.startsWith(start)).slice(0, 5);
}

/**
 * The suggestion chosen after an arrow key, going round at both ends. -1 means
 * none is chosen yet; other keys change nothing.
 * @param {string} key
 * @param {number} chosen
 * @param {number} count
 */
export function moveChoice(key, chosen, count) {
  if (count === 0) return -1;
  if (key === "ArrowDown") return (chosen + 1) % count;
  if (key === "ArrowUp") return chosen <= 0 ? count - 1 : chosen - 1;
  return chosen;
}

/**
 * Whether a key belongs to an input method that puts a word together. WebKit reports
 * the key that ends it afterwards, and only the old key code 229 tells.
 * @param {KeyboardEvent} e
 */
export function composing(e) {
  return e.isComposing || e.keyCode === 229;
}
