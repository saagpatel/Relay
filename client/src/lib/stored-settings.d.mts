import type { SettingsStore } from "../stores/settings";
export declare function loadSettings(
  storage: () => { getItem(key: string): string | null }
): SettingsStore;
