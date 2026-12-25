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
        <h2 class="text-xl font-semibold">Settings</h2>
        <button
          class="text-[#a0a0a0] hover:text-white transition-colors"
          onClick={props.onClose}
        >
          Close
        </button>
      </div>

      <div class="space-y-4">
        <div class="space-y-2">
          <label class="text-sm text-[#a0a0a0]">Signaling Server URL</label>
          <input
            type="text"
            value={settings.signalServerUrl}
            onInput={(e) =>
              updateSetting("signalServerUrl", e.currentTarget.value)
            }
            class="w-full px-3 py-2 text-sm bg-[#1e1e1e] border border-[#333] rounded-lg focus:border-[#3b82f6] focus:outline-none"
          />
        </div>

        <div class="space-y-2">
          <label class="text-sm text-[#a0a0a0]">Default Save Directory</label>
          <input
            type="text"
            value={settings.defaultSaveDir}
            onInput={(e) =>
              updateSetting("defaultSaveDir", e.currentTarget.value)
            }
            class="w-full px-3 py-2 text-sm bg-[#1e1e1e] border border-[#333] rounded-lg focus:border-[#3b82f6] focus:outline-none"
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
          <p class="text-xs text-[#a0a0a0]">
            Off by default. When on, Relay connects only with the post-quantum
            lock. If the other copy is older, or this network blocks direct
            connections, the transfer stops before anything is sent. The relay
            is never used, because it uses the older lock. A change applies
            from the next transfer.
          </p>
          <Show when={transferActive()}>
            <p class="text-xs text-[#a0a0a0]">
              Locked while a transfer or a waiting code is active.
            </p>
          </Show>
          <Show when={saveFailed()}>
            <p role="alert" class="text-xs text-red-400">
              This setting could not be saved, so it was not changed.
            </p>
          </Show>
        </div>

        <div class="space-y-2">
          <label class="text-sm text-[#a0a0a0]">Theme</label>
          <select
            value={settings.theme}
            onChange={(e) =>
              updateSetting(
                "theme",
                e.currentTarget.value as "dark" | "light" | "system"
              )
            }
            class="w-full px-3 py-2 text-sm bg-[#1e1e1e] border border-[#333] rounded-lg focus:border-[#3b82f6] focus:outline-none"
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
