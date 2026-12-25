import { Show, onCleanup } from "solid-js";
import { open } from "@tauri-apps/plugin-dialog";
import { refuseFiles, thisVisit, transfer, setTransfer } from "../stores/transfer";
import { settingsSettled } from "../stores/connect-homes";
import { settings } from "../stores/settings";
import { startSend } from "../lib/tauri-bridge";
import { cancelAbandoned, leaveTransfer } from "../lib/leave-transfer";
import { startSession } from "../lib/start-session.mjs";
import CodeDisplay from "./CodeDisplay";
import FileList from "./FileList";

export default function SendView() {
  // While a start is on its way, its files are fixed: no new choice and no drop.
  const starting = () => transfer.starting !== false;
  let left = false;
  onCleanup(() => {
    left = true;
    setTransfer("starting", false);
  });

  async function select(directory: boolean) {
    const here = thisVisit();
    const selected = await open({ multiple: !directory, directory });
    if (!selected) return;
    if (here()) setTransfer("selectedFiles", [...transfer.selectedFiles, ...[selected].flat()]);
    // Only a start of this very screen can have begun while the picker was open.
    else if (!left) refuseFiles();
  }

  async function handleSend() {
    if (transfer.selectedFiles.length === 0) return;
    // One start at a time; `starting` stays true until this one ends.
    if (starting()) return;
    setTransfer("starting", "waiting");
    // If the user leaves or restarts while the nameplate is being allocated,
    // startSession cancels that session and calls neither apply nor fail.
    await startSession(
      thisVisit(),
      startSend,
      {
        values: [transfer.selectedFiles, settings.signalServerUrl || undefined],
        ready: settingsSettled,
        apply: (session, answer) =>
          setTransfer({
            ...session,
            code: answer.code,
            senderPort: answer.port,
            phase: "waiting",
            starting: false,
          }),
        cancel: cancelAbandoned,
        fail: (e) => setTransfer({ phase: "error", error: String(e), starting: false }),
      }
    );
  }

  return (
    // `relative` holds the hidden status line below. Without it, that line would lie
    // outside the scrolling area, and a long list of files would make the window scroll.
    <div class="relative w-full max-w-md space-y-6">
      <Show when={transfer.phase === "selecting"}>
        <div class="text-center space-y-6">
          <h2 tabindex="-1" data-screen-title class="text-2xl font-semibold">Send Files</h2>

          <div class="flex gap-3">
            <button
              class="flex-1 py-12 border-2 border-dashed border-line hover:border-focus rounded-xl text-muted hover:text-fg disabled:opacity-40 disabled:cursor-not-allowed transition-colors"
              onClick={() => select(false)}
              disabled={starting()}
            >
              <div class="space-y-2">
                <p class="text-lg">Select Files</p>
                <p class="text-sm">Choose individual files</p>
              </div>
            </button>

            <button
              class="flex-1 py-12 border-2 border-dashed border-line hover:border-focus rounded-xl text-muted hover:text-fg disabled:opacity-40 disabled:cursor-not-allowed transition-colors"
              onClick={() => select(true)}
              disabled={starting()}
            >
              <div class="space-y-2">
                <p class="text-lg">Select Folder</p>
                <p class="text-sm">Send an entire folder</p>
              </div>
            </button>
          </div>

          <Show when={transfer.selectedFiles.length > 0}>
            <FileList
              files={transfer.selectedFiles.map((path) => ({
                name: path.split("/").pop() || path,
              }))}
            />
            <div>
              <button
                class="w-full py-3 bg-accent hover:bg-accent-strong text-on-accent aria-disabled:opacity-40 aria-disabled:cursor-not-allowed rounded-lg font-semibold transition-colors"
                onClick={handleSend}
                // Not `disabled`, which would take the keyboard focus away.
                aria-disabled={starting()}
              >
                {starting() ? "Starting..." : "Start Sending"}
              </button>
              <p role="status" class="text-sm text-muted">
                <span class="sr-only">{starting() ? "Starting..." : ""}</span>
                <Show when={transfer.starting === "refused"}>
                  <span class="block pt-2">The files of this transfer are fixed.</span>
                </Show>
              </p>
            </div>
          </Show>

          <button
            class="text-sm text-muted hover:text-fg transition-colors"
            onClick={() => void leaveTransfer()}
          >
            Back
          </button>
        </div>
      </Show>

      <Show when={transfer.phase === "waiting"}>
        <div class="text-center space-y-6">
          <CodeDisplay code={transfer.code} />
          <div class="flex items-center justify-center gap-2 text-muted">
            <div class="w-2 h-2 bg-focus rounded-full animate-pulse" />
            <p>Waiting for receiver...</p>
          </div>
          <Show when={transfer.senderPort > 0}>
            <p class="text-xs text-muted">
              Listening on port {transfer.senderPort}
            </p>
          </Show>
          <button
            class="text-sm text-muted hover:text-fg transition-colors"
            onClick={() => void leaveTransfer()}
          >
            Cancel
          </button>
        </div>
      </Show>
    </div>
  );
}
