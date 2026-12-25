import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { findFixedColors } from "./fixed-colors.mjs";

const srcDir = join(fileURLToPath(new URL(".", import.meta.url)), "..");

function tsxFiles(dir) {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return tsxFiles(path);
    return path.endsWith(".tsx") ? [path] : [];
  });
}

test("every screen file and the speed graph use theme names, not fixed colors", () => {
  const files = tsxFiles(srcDir);
  // App.tsx, the nine components and the speed graph: a file that moves out
  // of this folder must not slip past the check.
  assert.ok(files.length >= 11, `expected at least 11 .tsx files, found ${files.length}`);
  assert.ok(files.some((f) => f.endsWith("SpeedGraph.tsx")));

  const problems = files.flatMap((file) =>
    findFixedColors(readFileSync(file, "utf8")).map(
      (hit) => `${relative(srcDir, file)}:${hit.line} ${hit.rule} ${hit.text}`
    )
  );
  assert.deepEqual(problems, [], `fixed colors found:\n${problems.join("\n")}`);
});

test("the detector catches each way a fixed color can be written", () => {
  const bad = [
    'class="text-[#a0a0a0]"',
    'class="bg-[#3b82f6] hover:bg-[#2563eb]"',
    'class="text-white"',
    'class="bg-red-500/20"',
    'class="hover:text-gray-400"',
    'ctx.fillStyle = "#ffffff";',
    'ctx.strokeStyle = "red";',
    'ctx.fillStyle = "rgba(59, 130, 246, 0.2)";',
    'style={{ color: "#fff" }}',
    'style={{ "background-color": "black" }}',
  ];
  for (const line of bad) {
    assert.ok(findFixedColors(line).length > 0, `not caught: ${line}`);
  }
});

test("the detector leaves theme names and variables alone", () => {
  const fine = [
    'class="text-muted bg-surface border-line hover:text-fg"',
    'class="bg-ok/20 text-bad hover:border-bad/50 text-on-accent"',
    'ctx.fillStyle = palette.text;',
    'style={{ width: `${percent}%`, color: "var(--text-primary)" }}',
    'class="border-focus focus:border-focus"',
  ];
  for (const line of fine) {
    assert.deepEqual(findFixedColors(line), [], `wrongly flagged: ${line}`);
  }
});
