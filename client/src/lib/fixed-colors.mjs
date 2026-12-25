// Finds fixed colors in screen code. Screens use the theme names from
// styles/app.css (bg-surface, text-muted, border-line, ...) so that Light,
// Dark and System change every screen. A hex value, an rgb() call or a
// Tailwind palette color in a .tsx file would stay the same in both themes.

const PALETTE =
  "white|black|slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose";
const USES =
  "text|bg|border|ring|fill|stroke|from|to|via|divide|outline|decoration|accent|caret|shadow|placeholder";

const RULES = [
  { name: "hex color", pattern: /#[0-9a-fA-F]{3,8}\b/g },
  { name: "color function", pattern: /\b(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\(/g },
  {
    name: "Tailwind palette color",
    pattern: new RegExp(`\\b(?:${USES})-(?:${PALETTE})(?:-\\d{2,3})?(?![\\w-])`, "g"),
  },
  {
    name: "canvas color literal",
    pattern: /\b(?:fillStyle|strokeStyle|shadowColor)\s*=\s*["'`]/g,
  },
  {
    name: "style color literal",
    pattern:
      /["']?(?:color|background|background-color|border-color|fill|stroke)["']?\s*:\s*["'`](?!var\()/g,
  },
];

/** Every fixed color in `source`, as { rule, text, line }. */
export function findFixedColors(source) {
  const found = [];
  const lines = source.split("\n");
  lines.forEach((text, index) => {
    for (const rule of RULES) {
      for (const match of text.matchAll(rule.pattern)) {
        found.push({ rule: rule.name, text: match[0], line: index + 1 });
      }
    }
  });
  return found;
}
