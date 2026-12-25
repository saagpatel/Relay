import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { checkTheme, contrastRatio, readThemes } from "./contrast.mjs";

const css = readFileSync(fileURLToPath(new URL("../styles/app.css", import.meta.url)), "utf8");
const themes = readThemes(css);

test("contrast math matches known values", () => {
  assert.equal(contrastRatio("#000000", "#ffffff").toFixed(2), "21.00");
  // White on the old button blue, the reason buttons use #2563eb.
  assert.equal(contrastRatio("#ffffff", "#3b82f6").toFixed(2), "3.68");
  assert.equal(contrastRatio("#ffffff", "#2563eb").toFixed(2), "5.17");
});

test("both themes define the same names", () => {
  assert.deepEqual(Object.keys(themes.dark).sort(), Object.keys(themes.light).sort());
});

for (const name of ["dark", "light"]) {
  test(`${name} theme: all text reaches 4.5 to 1`, () => {
    const failures = checkTheme(themes[name])
      .filter((row) => !row.ok)
      .map((r) => `${r.fg} on ${r.bg}: ${r.ratio.toFixed(2)} (needs ${r.minimum})`);
    assert.deepEqual(failures, []);
  });
}

test("a low-contrast text color is caught", () => {
  const faint = { ...themes.dark, "text-secondary": "#555555" };
  assert.ok(checkTheme(faint).some((row) => !row.ok));
});
