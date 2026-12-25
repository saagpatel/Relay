import { Show, createSignal } from "solid-js";
import {
  settings,
  setRequirePostQuantum,
  updateSetting,
} from "../stores/settings";
import { transfer } from "../stores/transfer";
import { mayStillRun } from "../lib/leave-transfer";
import { settingLocked } from "../lib/require-post-quantum.mjs";

interface Props {
  onClose: () => void;
}

export default function Settings(props: Props) {
  // Opening Settings also drops a start still in flight, so what is read here
  // is all that can be running.
  const transferActive = () => settingLocked(transfer.phase) || mayStillRun();
  const [saveFailed, setSaveFailed] = createSignal(false);

  return (
    <div class="w-full max-w-md space-y-6">
      <div class="flex items-center justify-between">
        <h2 tabindex="-1" data-screen-title class="text-xl font-semibold">Settings</h2>
        <button
          class="text-muted hover:text-fg transition-colors"
          onClick={props.onClose}
        >
          Close
        </button>
      </div>

      <div class="space-y-4">
        <div class="space-y-2">
          <label for="setting-signal-url" class="text-sm text-muted">
            Signaling Server URL
          </label>
          <input
            id="setting-signal-url"
            type="text"
            value={settings.signalServerUrl}
            onInput={(e) =>
              updateSetting("signalServerUrl", e.currentTarget.value)
            }
            class="w-full px-3 py-2 text-sm bg-raised border border-line rounded-lg focus:border-focus focus:outline-none"
          />
        </div>

        <div class="space-y-2">
          <label for="setting-save-dir" class="text-sm text-muted">
            Default Save Directory
          </label>
          <input
            id="setting-save-dir"
            type="text"
            value={settings.defaultSaveDir}
            onInput={(e) =>
              updateSetting("defaultSaveDir", e.currentTarget.value)
            }
            class="w-full px-3 py-2 text-sm bg-raised border border-line rounded-lg focus:border-focus focus:outline-none"
            placeholder="System Downloads folder"
          />
        </div>

        <div class="space-y-2">
          <label class="flex items-center gap-2 text-sm">
            <input
              type="checkbox"
              checked={settings.requirePostQuantum}
              disabled={transferActive()}
              onChange={(e) => {
                const wanted = e.currentTarget.checked;
                const saved = setRequirePostQuantum(wanted);
                if (!saved) e.currentTarget.checked = settings.requirePostQuantum;
                setSaveFailed(!saved);
              }}
            />
            Require post-quantum lock
          </label>
          <p class="text-xs text-muted">
            Off by default. When on, Relay connects only with the post-quantum
            lock. If the other copy is older, or this network blocks direct
            connections, the transfer stops before anything is sent. The relay
            is never used, because it uses the older lock. A change applies
            from the next transfer.
          </p>
          <Show when={transferActive()}>
            <p class="text-xs text-muted">
              Locked while a transfer or a waiting code is active.
            </p>
          </Show>
          <Show when={saveFailed()}>
            <p role="alert" class="text-xs text-bad">
              This setting could not be saved, so it was not changed.
            </p>
          </Show>
        </div>

        <div class="space-y-2">
          <label for="setting-theme" class="text-sm text-muted">
            Theme
          </label>
          <select
            id="setting-theme"
            value={settings.theme}
            onChange={(e) =>
              updateSetting(
                "theme",
                e.currentTarget.value as "dark" | "light" | "system"
              )
            }
            class="w-full px-3 py-2 text-sm bg-raised border border-line rounded-lg focus:border-focus focus:outline-none"
          >
            <option value="system">System</option>
            <option value="dark">Dark</option>
            <option value="light">Light</option>
          </select>
        </div>
      </div>
    </div>
  );
}
