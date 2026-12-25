import { createSignal, onCleanup, Show } from "solid-js";
import { transfer, setTransfer, resetTransfer } from "../stores/transfer";
import { settings } from "../stores/settings";
import { startReceive, acceptTransfer } from "../lib/tauri-bridge";
import { cancelTransfer } from "../lib/tauri-bridge";
import { formatBytes } from "../lib/format";
import { useStartGuard } from "../lib/start-guard.mjs";
import { startSession } from "../lib/start-session.mjs";
import { declineOffer } from "../lib/decline-offer.mjs";
import CodeInput from "./CodeInput";
import FileList from "./FileList";

export default function ReceiveView() {
  const [saveDir, setSaveDir] = createSignal("");

  // Cancel, Escape or Settings while start_receive is in flight make its
  // answer stale: that session is cancelled instead of shown.
  const guard = useStartGuard();
  onCleanup(() => {
    // Settings opened mid-start: come back to the code, not to a spinner
    // that waits for a session nobody started.
    if (transfer.phase === "connecting" && !transfer.sessionId) {
      setTransfer("phase", "entering-code");
    }
  });

  async function handleCodeSubmit(code: string) {
    setTransfer("phase", "connecting");
    const dir = saveDir() || settings.defaultSaveDir || "/tmp/relay-received";
    await startSession(
      guard,
      () =>
        startReceive(
          code,
          dir,
          settings.signalServerUrl || undefined,
          settings.requirePostQuantum
        ),
      {
        apply: (session) => setTransfer(session),
        cancel: cancelTransfer,
        fail: (e) => {
          setTransfer("phase", "error");
          setTransfer("error", String(e));
        },
      }
    );
  }

  async function handleDecline() {
    const sessionId = transfer.sessionId;
    await declineOffer(sessionId, { answer: acceptTransfer, cancel: cancelTransfer });
    if (transfer.sessionId === sessionId) resetTransfer();
  }

  // An offer takes one answer. A second click is not an error.
  let accepted = "";
  async function handleAccept() {
    const sessionId = transfer.sessionId;
    if (accepted === sessionId) return;
    accepted = sessionId;
    try {
      await acceptTransfer(sessionId, true);
    } catch (e) {
      if (transfer.sessionId !== sessionId) return;
      setTransfer("phase", "error");
      setTransfer("error", String(e));
    }
  }

  return (
    <div class="w-full max-w-lg space-y-6">
      <Show when={transfer.phase === "entering-code"}>
        <div class="space-y-6">
          <h2 class="text-2xl font-semibold text-center">Receive Files</h2>
          <CodeInput onSubmit={handleCodeSubmit} />

          <div class="space-y-3 pt-2">
            <input
              type="text"
              value={saveDir()}
              onInput={(e) => setSaveDir(e.currentTarget.value)}
              class="w-full px-3 py-2 text-sm bg-[#1e1e1e] border border-[#333] rounded-lg focus:border-[#3b82f6] focus:outline-none"
              placeholder="Save to (default: /tmp/relay-received)"
            />
          </div>

          <div class="text-center">
            <button
              class="text-sm text-[#a0a0a0] hover:text-white transition-colors"
              onClick={resetTransfer}
            >
              Back
            </button>
          </div>
        </div>
      </Show>

      <Show when={transfer.phase === "connecting"}>
        <div class="text-center space-y-4">
          <div class="w-12 h-12 mx-auto border-2 border-[#3b82f6] border-t-transparent rounded-full animate-spin" />
          <p class="text-[#a0a0a0]">Connecting to sender...</p>
          <button
            class="text-sm text-[#a0a0a0] hover:text-white transition-colors"
            onClick={async () => {
              guard.invalidate();
              if (transfer.sessionId) await cancelTransfer(transfer.sessionId).catch(() => undefined);
              resetTransfer();
            }}
          >
            Cancel
          </button>
        </div>
      </Show>

      <Show when={transfer.phase === "offer"}>
        <div class="space-y-6">
          <h2 class="text-xl font-semibold text-center">Incoming Files</h2>
          <div class="bg-[#141414] border border-[#333] rounded-xl p-4">
            <FileList
              files={transfer.offerFiles.map((f) => ({
                name: f.name,
                size: f.size,
              }))}
            />
            <div class="mt-3 pt-3 border-t border-[#333] text-sm text-[#a0a0a0] text-right">
              {transfer.offerFiles.length} file(s),{" "}
              {formatBytes(
                transfer.offerFiles.reduce((sum, f) => sum + f.size, 0)
              )}
            </div>
          </div>
          <div class="flex gap-3 justify-center">
            <button
              class="px-6 py-3 bg-[#3b82f6] hover:bg-[#2563eb] rounded-lg font-semibold transition-colors"
              onClick={handleAccept}
            >
              Accept
            </button>
            <button
              class="px-6 py-3 bg-[#1e1e1e] hover:bg-[#2a2a2a] border border-[#333] rounded-lg transition-colors"
              onClick={handleDecline}
            >
              Decline
            </button>
          </div>
        </div>
      </Show>
    </div>
  );
}
