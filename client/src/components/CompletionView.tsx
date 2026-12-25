import { transfer, resetTransfer, setTransfer } from "../stores/transfer";
import { formatBytes, formatSpeed } from "../lib/format";

export default function CompletionView() {
  return (
    <div class="text-center space-y-6 max-w-md">
      <div class="w-16 h-16 mx-auto rounded-full bg-ok/20 flex items-center justify-center">
        <span class="text-ok text-3xl">{"\u2713"}</span>
      </div>

      <div class="space-y-1">
        <h2 tabindex="-1" data-screen-title class="text-2xl font-semibold">Transfer Complete</h2>
        <p class="text-muted">
          {transfer.summary.fileCount} file(s) transferred successfully
        </p>
      </div>

      <div class="grid grid-cols-3 gap-4 text-center">
        <div class="bg-surface rounded-lg p-3">
          <p class="text-xs text-muted uppercase">Total</p>
          <p class="font-semibold">{formatBytes(transfer.summary.totalBytes)}</p>
        </div>
        <div class="bg-surface rounded-lg p-3">
          <p class="text-xs text-muted uppercase">Duration</p>
          <p class="font-semibold">{transfer.summary.durationSeconds}s</p>
        </div>
        <div class="bg-surface rounded-lg p-3">
          <p class="text-xs text-muted uppercase">Avg Speed</p>
          <p class="font-semibold">
            {formatSpeed(transfer.summary.averageSpeed)}
          </p>
        </div>
      </div>

      <div class="flex gap-3 justify-center">
        <button
          class="px-6 py-3 bg-accent hover:bg-accent-strong text-on-accent rounded-lg font-semibold transition-colors"
          onClick={() => {
            resetTransfer();
            setTransfer("phase", "selecting");
            setTransfer("role", "sender");
          }}
        >
          Send More
        </button>
        <button
          class="px-6 py-3 bg-raised hover:bg-raised-hover border border-line rounded-lg transition-colors"
          onClick={() => {
            resetTransfer();
            setTransfer("phase", "entering-code");
            setTransfer("role", "receiver");
          }}
        >
          Receive More
        </button>
      </div>

      <button
        class="text-sm text-muted hover:text-fg transition-colors"
        onClick={resetTransfer}
      >
        Done
      </button>
    </div>
  );
}
