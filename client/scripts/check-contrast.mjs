// Prints the contrast of every text color against every surface it can sit on,
// in both themes, and exits 1 if any pair is below its minimum.
//   node scripts/check-contrast.mjs
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { checkTheme, readThemes } from "../src/lib/contrast.mjs";

const css = readFileSync(
  fileURLToPath(new URL("../src/styles/app.css", import.meta.url)),
  "utf8"
);
const themes = readThemes(css);
let failed = 0;
for (const [name, theme] of Object.entries(themes)) {
  console.log(`\n${name}`);
  for (const row of checkTheme(theme)) {
    if (!row.ok) failed += 1;
    console.log(
      `  ${row.ok ? "ok  " : "FAIL"} ${row.ratio.toFixed(2).padStart(5)}  (min ${row.minimum})  ${row.fg} on ${row.bg}`
    );
  }
}
console.log(failed === 0 ? "\nAll pairs pass." : `\n${failed} pair(s) below the minimum.`);
process.exit(failed === 0 ? 0 : 1);
