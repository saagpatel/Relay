import { Show, createEffect, onCleanup, onMount } from "solid-js";
import { lockRule } from "../stores/lock-rule";
import { settings, updateSetting } from "../stores/settings";

interface Props {
  onClose: () => void;
}

export default function Settings(props: Props) {
  let box!: HTMLInputElement;
  const unknown = () => lockRule.required() === undefined;
  createEffect(() => {
    box.checked = lockRule.required() === true;
    // Neither on nor off.
    box.indeterminate = unknown();
  });
  const refresh = () => void lockRule.refresh();
  onMount(refresh);
  // Another open copy of Relay may have changed it.
  window.addEventListener("focus", refresh);
  onCleanup(() => window.removeEventListener("focus", refresh));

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

      {settings.notSaved && (
        <p role="alert" class="text-sm">
          Relay could not save this. It holds until you close the app.
        </p>
      )}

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
          <div class="flex items-center gap-2">
            <label class="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                ref={box}
                disabled={unknown()}
                aria-describedby="lock-rule-unknown lock-rule-help"
                onChange={() => void lockRule.change(box.checked)}
              />
              Require post-quantum lock
            </label>
            <span role="status" class="text-xs text-[#a0a0a0]">
              {lockRule.saving() && "The last change is still being saved."}
            </span>
          </div>
          <Show when={unknown()}>
            <p id="lock-rule-unknown" class="text-xs text-[#a0a0a0]">
              It is not known whether this is on.{" "}
              {lockRule.saving()
                ? "Relay asks again when the last change has its answer."
                : "Relay asks again when its window comes to the front."}
            </p>
          </Show>
          <Show when={lockRule.error() !== undefined}>
            <p role="alert" class="text-xs text-red-400 wrap-anywhere">
              The last change was answered with an error. Check this setting
              before you start a transfer, or change it again. The error:{" "}
              {lockRule.error()}
            </p>
          </Show>
          <p id="lock-rule-help" class="text-xs text-[#a0a0a0]">
            Off by default. When on, Relay connects to the other copy only with
            the post-quantum lock. If that copy is older, or no direct
            connection is possible, the transfer stops before any file is sent.
            The relay is never used, because it uses the older lock. A change
            applies from the next transfer. One that has started, or whose code
            waits, keeps the rule it began with.
          </p>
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
