import { Show, createEffect, onCleanup, onMount } from "solid-js";
import type { JSX } from "solid-js";
import type { lockRule } from "../stores/lock-rule";

interface Props {
  id: string;
  setting: typeof lockRule;
  label: string;
  /** What it does. */
  children: JSX.Element;
}

/** A setting that the backend keeps, not the window. */
export default function StoredCheckbox(props: Props) {
  let box!: HTMLInputElement;
  const unknown = () => props.setting.required() === undefined;
  const status = () => {
    const saving = props.setting.saving() && props.setting.error() === undefined;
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
    box.checked = props.setting.required() === true;
    // Neither on nor off.
    box.indeterminate = unknown();
  });
  const refresh = () => void props.setting.refresh();
  onMount(refresh);
  // Another open copy of Relay may have changed it.
  window.addEventListener("focus", refresh);
  onCleanup(() => window.removeEventListener("focus", refresh));

  return (
    <div class="space-y-2">
      <div class="flex flex-wrap items-center gap-2">
        <label class="flex items-center gap-2 text-sm">
          <input
            type="checkbox"
            ref={box}
            // Not `disabled`, which would take the keyboard focus away.
            aria-disabled={unknown()}
            class="aria-disabled:opacity-50"
            aria-describedby={`${props.id}-status ${props.id}-help`}
            onClick={(e) => unknown() && e.preventDefault()}
            onChange={() => void props.setting.change(box.checked)}
          />
          {props.label}
        </label>
        <span id={`${props.id}-status`} role="status" class="text-xs text-muted">
          {status()}
        </span>
      </div>
      <Show when={props.setting.error() !== undefined}>
        <p role="alert" class="text-xs text-bad wrap-anywhere">
          The last change was answered with an error. Check this setting
          before you start a transfer, or change it again. The error:{" "}
          {props.setting.error()}
        </p>
      </Show>
      <p id={`${props.id}-help`} class="text-xs text-muted">
        {props.children}
      </p>
    </div>
  );
}
