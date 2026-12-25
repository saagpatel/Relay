import { Show, createEffect, onCleanup, onMount } from "solid-js";
import { lockRule } from "../stores/lock-rule";
import { settings, updateSetting } from "../stores/settings";

interface Props {
  onClose: () => void;
}

export default function Settings(props: Props) {
  let box!: HTMLInputElement;
  const unknown = () => lockRule.required() === undefined;
  const status = () => {
    const saving = lockRule.saving() && lockRule.error() === undefined;
    // Short, so that it fits beside the box and nothing below jumps with a click.
    if (!unknown()) return saving && "Not confirmed yet.";
    return (
      "It is not known whether this is on. " +
      (saving
        ? "Relay is still waiting to hear about the last change, and asks again after that."
        : "Relay asks again when its window comes to the front.")
    );
  };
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
        <h2 tabindex="-1" data-screen-title class="text-xl font-semibold">Settings</h2>
        <button
          class="text-muted hover:text-fg transition-colors"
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
          <div class="flex flex-wrap items-center gap-2">
            <label class="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                ref={box}
                // Not `disabled`, which would take the keyboard focus away.
                aria-disabled={unknown()}
                class="aria-disabled:opacity-50"
                aria-describedby="lock-rule-status lock-rule-help"
                onClick={(e) => unknown() && e.preventDefault()}
                onChange={() => void lockRule.change(box.checked)}
              />
              Require post-quantum lock
            </label>
            <span id="lock-rule-status" role="status" class="text-xs text-muted">
              {status()}
            </span>
          </div>
          <Show when={lockRule.error() !== undefined}>
            <p role="alert" class="text-xs text-bad wrap-anywhere">
              The last change was answered with an error. Check this setting
              before you start a transfer, or change it again. The error:{" "}
              {lockRule.error()}
            </p>
          </Show>
          <p id="lock-rule-help" class="text-xs text-muted">
            Off by default. When on, Relay connects to the other copy only with
            the post-quantum lock. If that copy is older, or no direct
            connection is possible, the transfer stops before any file is sent.
            The relay is never used, because it uses the older lock. A change
            applies from the next transfer. One that has started, or whose code
            waits, keeps the rule it began with.
          </p>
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
