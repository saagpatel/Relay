import { Show } from "solid-js";
import { transfer } from "../stores/transfer";
import { connectionLine, connectionTone } from "../lib/connection-line.mjs";

/**
 * Status bar for a transfer, during and after it: how the peers are connected and which
 * lock secured it. The text comes from connectionLine so the wording lives in
 * one tested place.
 */
export default function ConnectionStatus() {
  const isActive = () =>
    transfer.phase === "transferring" ||
    transfer.phase === "connecting" ||
    transfer.phase === "waiting" ||
    // The receiver sees the lock before pressing Accept.
    transfer.phase === "offer" ||
    // It stays when the transfer is done: a small file is over before anyone
    // can read it.
    (transfer.phase === "completed" && transfer.connectionType !== "negotiating");

  const tone = () => connectionTone(transfer.connectionType, transfer.connectionLock);

  const indicatorClass = () => {
    if (tone() === "ok") return "bg-ok";
    if (tone() === "notice") return "bg-warn";
    return "bg-muted";
  };

  return (
    <Show when={isActive()}>
      <div
        class="flex items-center justify-between px-4 py-2 bg-bar border-t border-line-subtle text-xs text-muted"
        role="status"
        aria-live="polite"
      >
        <div class="flex items-center gap-4">
          <div class="flex items-center gap-1.5">
            <div class={`w-2 h-2 rounded-full ${indicatorClass()}`} aria-hidden="true" />
            <span data-testid="connection-line">
              {connectionLine(transfer.connectionType, transfer.connectionLock)}
            </span>
          </div>
          <div class="flex items-center gap-1.5">
            <span>AES-256-GCM</span>
          </div>
        </div>
      </div>
    </Show>
  );
}
