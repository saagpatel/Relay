// WCAG contrast for the theme colors in styles/app.css. Text must reach
// 4.5 to 1; the accent line (graph line, focus border) must reach 3 to 1.

/** The variables set in the Dark and Light blocks of `css`. */
export function readThemes(css) {
  const block = (selector) => {
    const match = css.match(new RegExp(`${selector}\\s*\\{([^}]*)\\}`));
    if (!match) throw new Error(`no ${selector} block in app.css`);
    return Object.fromEntries(
      [...match[1].matchAll(/--([\w-]+)\s*:\s*(#[0-9a-fA-F]{6})\s*;/g)].map((m) => [
        m[1],
        m[2].toLowerCase(),
      ])
    );
  };
  return { dark: block(":root\\.dark"), light: block(":root:not\\(\\.dark\\)") };
}

function channel(value) {
  const c = value / 255;
  return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
}

export function luminance(hex) {
  const n = parseInt(hex.slice(1), 16);
  return (
    0.2126 * channel((n >> 16) & 255) +
    0.7152 * channel((n >> 8) & 255) +
    0.0722 * channel(n & 255)
  );
}

export function contrastRatio(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

const SURFACES = ["bg-primary", "bg-secondary", "bg-tertiary", "bg-hover", "bg-bar"];

/** Pairs a theme must satisfy: [foreground, background, minimum ratio]. */
export const REQUIRED = [
  ...SURFACES.map((bg) => ["text-primary", bg, 4.5]),
  ...SURFACES.map((bg) => ["text-secondary", bg, 4.5]),
  ...["bg-primary", "bg-secondary", "bg-tertiary"].flatMap((bg) => [
    ["success", bg, 4.5],
    ["warning", bg, 4.5],
    ["error", bg, 4.5],
  ]),
  ["on-accent", "accent-solid", 4.5],
  ["on-accent", "accent-solid-hover", 4.5],
  ["accent-line", "bg-primary", 3],
  ["accent-line", "bg-secondary", 3],
];

/** Every pair in `REQUIRED` for one theme, with its ratio and whether it passes. */
export function checkTheme(theme) {
  return REQUIRED.map(([fg, bg, minimum]) => {
    if (!theme[fg] || !theme[bg]) throw new Error(`theme is missing --${theme[fg] ? bg : fg}`);
    const ratio = contrastRatio(theme[fg], theme[bg]);
    return { fg, bg, minimum, ratio, ok: ratio >= minimum };
  });
}
