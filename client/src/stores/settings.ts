import { createStore } from "solid-js/store";
import { readRequirePostQuantum, saveRequirePostQuantum } from "../lib/require-post-quantum.mjs";
import { loadSettings } from "../lib/stored-settings.mjs";

export interface SettingsStore {
  signalServerUrl: string;
  defaultSaveDir: string;
  theme: "dark" | "light" | "system";
  /** Connect only with the post-quantum lock; never fall back or use the relay. */
  requirePostQuantum: boolean;
}

const stored = loadSettings(() => localStorage);

export const [settings, setSettings] = createStore<SettingsStore>(stored);

/**
 * Change "Require post-quantum lock". Saves first and only then changes the
 * setting; returns false (and changes nothing) if saving failed.
 */
export function setRequirePostQuantum(value: boolean): boolean {
  if (!saveRequirePostQuantum(() => localStorage, value)) return false;
  setSettings("requirePostQuantum", value);
  return true;
}

/**
 * The rule for a transfer that starts now. Read again each time, because another open
 * copy of Relay may have changed it since this one started.
 */
export function requirePostQuantumNow(): boolean {
  setSettings("requirePostQuantum", readRequirePostQuantum(() => localStorage));
  return settings.requirePostQuantum;
}

// "requirePostQuantum" has its own setter (it saves before it changes).
export function updateSetting<K extends Exclude<keyof SettingsStore, "requirePostQuantum">>(
  key: K,
  value: SettingsStore[K]
) {
  setSettings(key, value);
  try {
    localStorage.setItem(`relay:${key}`, String(value));
  } catch (err) {
    console.warn("This setting holds until the app closes:", err);
  }

  // Apply theme when it changes
  if (key === "theme") {
    applyTheme(value as "dark" | "light" | "system");
  }
}

export function applyTheme(theme: "dark" | "light" | "system") {
  const isDark = theme === "dark" ||
    (theme === "system" && window.matchMedia("(prefers-color-scheme: dark)").matches);

  document.documentElement.classList.toggle("dark", isDark);
}

// Initialize theme on module load
applyTheme(stored.theme);
