import { createStore } from "solid-js/store";
import {
  parseRequirePostQuantum,
  saveRequirePostQuantum,
  REQUIRE_POST_QUANTUM_KEY,
} from "../lib/require-post-quantum.mjs";

export interface SettingsStore {
  signalServerUrl: string;
  defaultSaveDir: string;
  theme: "dark" | "light" | "system";
  /** Connect only with the post-quantum lock; never fall back or use the relay. */
  requirePostQuantum: boolean;
}

const stored = {
  signalServerUrl:
    localStorage.getItem("relay:signalServerUrl") || "ws://localhost:8080",
  defaultSaveDir: localStorage.getItem("relay:defaultSaveDir") || "",
  theme: (localStorage.getItem("relay:theme") as "dark" | "light" | "system") || "system",
  requirePostQuantum: parseRequirePostQuantum(
    localStorage.getItem(REQUIRE_POST_QUANTUM_KEY)
  ),
};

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

// "requirePostQuantum" has its own setter (it saves before it changes).
export function updateSetting<K extends Exclude<keyof SettingsStore, "requirePostQuantum">>(
  key: K,
  value: SettingsStore[K]
) {
  setSettings(key, value);
  localStorage.setItem(`relay:${key}`, String(value));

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
