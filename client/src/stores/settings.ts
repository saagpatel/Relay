import { createStore } from "solid-js/store";

export interface SettingsStore {
  signalServerUrl: string;
  defaultSaveDir: string;
  theme: "dark" | "light" | "system";
}

/** The web view may refuse its storage: `localStorage` itself can throw, and so can each call. */
function read(key: keyof SettingsStore): string {
  try {
    return localStorage.getItem(`relay:${key}`) || "";
  } catch {
    return "";
  }
}

const stored = {
  signalServerUrl: read("signalServerUrl") || "ws://localhost:8080",
  defaultSaveDir: read("defaultSaveDir"),
  theme: (read("theme") as "dark" | "light" | "system") || "system",
};

export const [settings, setSettings] = createStore<
  SettingsStore & { /** The last change could not be saved. */ notSaved: boolean }
>({ ...stored, notSaved: false });

export function updateSetting<K extends keyof SettingsStore>(
  key: K,
  value: SettingsStore[K]
) {
  setSettings({ [key]: value });

  // Apply theme when it changes
  if (key === "theme") {
    applyTheme(value as "dark" | "light" | "system");
  }

  // Last, because it can fail, and the new value holds all the same.
  let notSaved = false;
  try {
    localStorage.setItem(`relay:${key}`, String(value));
  } catch {
    notSaved = true;
  }
  setSettings({ notSaved });
}

export function applyTheme(theme: "dark" | "light" | "system") {
  const isDark = theme === "dark" ||
    (theme === "system" && window.matchMedia("(prefers-color-scheme: dark)").matches);

  document.documentElement.classList.toggle("dark", isDark);
}

// Initialize theme on module load
applyTheme(stored.theme);
