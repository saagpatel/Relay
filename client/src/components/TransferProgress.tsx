import { Show } from "solid-js";
import { transfer, resetTransfer } from "../stores/transfer";
import { cancelTransfer } from "../lib/tauri-bridge";
import { formatBytes, formatSpeed, formatETA } from "../lib/format";
import SpeedGraph from "./SpeedGraph";

export default function TransferProgress() {
  async function handleCancel() {
    try {
      await cancelTransfer(transfer.sessionId);
    } catch {
      // ignore
    }
    resetTransfer();
  }

  return (
    <div class="w-full max-w-md space-y-6">
      <h2 tabindex="-1" data-screen-title class="text-xl font-semibold text-center">
        {transfer.role === "sender" ? "Sending" : "Receiving"}...
      </h2>

      {/* Overall progress bar */}
      <div class="space-y-2">
        <div class="flex justify-between text-sm text-muted">
          <span>
            {formatBytes(transfer.progress.bytesTransferred)} /{" "}
            {formatBytes(transfer.progress.bytesTotal)}
          </span>
          <span>{transfer.progress.percent.toFixed(1)}%</span>
        </div>
        <div
          role="progressbar"
          aria-label="Transfer progress"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.min(Math.round(transfer.progress.percent), 100)}
          class="w-full h-3 bg-raised rounded-full overflow-hidden"
        >
          <div
            class="h-full bg-focus rounded-full transition-all duration-300 ease-out"
            style={{ width: `${Math.min(transfer.progress.percent, 100)}%` }}
          />
        </div>
      </div>

      {/* Stats */}
      <div class="grid grid-cols-2 gap-4">
        <div class="bg-surface rounded-lg p-3">
          <p class="text-xs text-muted uppercase">Speed</p>
          <p class="text-lg font-semibold">
            {formatSpeed(transfer.progress.speedBps)}
          </p>
        </div>
        <div class="bg-surface rounded-lg p-3">
          <p class="text-xs text-muted uppercase">ETA</p>
          <p class="text-lg font-semibold">
            {formatETA(transfer.progress.etaSeconds)}
          </p>
        </div>
      </div>

      {/* Speed graph */}
      <Show when={transfer.progress.speedHistory.length > 0}>
        <SpeedGraph speedHistory={transfer.progress.speedHistory} />
      </Show>

      {/* Current file */}
      <Show when={transfer.progress.currentFile}>
        <div class="text-center text-sm text-muted">
          Transferring: {transfer.progress.currentFile}
        </div>
      </Show>

      {/* Completed files */}
      <Show when={transfer.progress.completedFiles.length > 0}>
        <div class="text-xs text-muted space-y-1">
          {transfer.progress.completedFiles.map((name) => (
            <div class="flex items-center gap-1">
              <span class="text-ok">{"\u2713"}</span> {name}
            </div>
          ))}
        </div>
      </Show>

      <div class="text-center">
        <button
          class="px-6 py-2 text-sm text-muted hover:text-bad border border-line hover:border-bad/50 rounded-lg transition-colors"
          onClick={handleCancel}
        >
          Cancel Transfer
        </button>
      </div>
    </div>
  );
}
