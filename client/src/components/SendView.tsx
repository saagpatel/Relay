import { Show, onCleanup } from "solid-js";
import { open } from "@tauri-apps/plugin-dialog";
import { refuseFiles, transfer, setTransfer } from "../stores/transfer";
import { lockRule } from "../stores/lock-rule";
import { settings } from "../stores/settings";
import { startSend } from "../lib/tauri-bridge";
import { cancelAbandoned, leaveTransfer } from "../lib/leave-transfer";
import { useStartGuard } from "../lib/start-guard.mjs";
import { startSession } from "../lib/start-session.mjs";
import CodeDisplay from "./CodeDisplay";
import FileList from "./FileList";

export default function SendView() {
  // start_send allocates a nameplate before it returns, so a start can be in
  // flight when the user clicks again or goes Back.
  // Invalidated on unmount too, so Escape or Settings mid-start is safe.
  const guard = useStartGuard();
  // While a start is on its way, its files are fixed: no new choice and no drop.
  const starting = () => transfer.starting !== false;
  const setStarting = (on: boolean) => setTransfer("starting", on && "waiting");
  let left = false;
  onCleanup(() => {
    left = true;
    setStarting(false);
  });

  /** A file picker can stay open for long: this screen may be gone, or its start on the way. */
  function add(paths: string[]) {
    if (left || refuseFiles() || transfer.phase !== "selecting") return;
    setTransfer("selectedFiles", [...transfer.selectedFiles, ...paths]);
  }

  async function selectFiles() {
    const selected = await open({
      multiple: true,
      directory: false,
    });
    if (selected) add(Array.isArray(selected) ? selected : [selected]);
  }

  async function selectFolder() {
    const selected = await open({
      multiple: false,
      directory: true,
    });
    if (selected) add([Array.isArray(selected) ? selected[0] : selected]);
  }

  async function handleSend() {
    if (transfer.selectedFiles.length === 0) return;
    // One start at a time; `starting` stays true until this one ends.
    if (starting()) return;
    setStarting(true);
    // If the user leaves or restarts while the nameplate is being allocated,
    // startSession cancels that session and calls neither apply nor fail.
    await startSession(
      guard,
      startSend,
      {
        values: [transfer.selectedFiles, settings.signalServerUrl || undefined],
        ready: lockRule.settled,
        apply: (session, answer) => {
          setTransfer({
            ...session,
            code: answer.code,
            senderPort: answer.port,
            phase: "waiting",
          });
          setStarting(false);
        },
        cancel: cancelAbandoned,
        fail: (e) => {
          setTransfer("phase", "error");
          setTransfer("error", String(e));
          setStarting(false);
        },
      }
    );
  }

  function abandonStart() {
    guard.invalidate();
    setStarting(false);
  }

  return (
    <div class="w-full max-w-md space-y-6">
      <Show when={transfer.phase === "selecting"}>
        <div class="text-center space-y-6">
          <h2 class="text-2xl font-semibold">Send Files</h2>

          <div class="flex gap-3">
            <button
              class="flex-1 py-12 border-2 border-dashed border-[#333] hover:border-[#3b82f6] rounded-xl text-[#a0a0a0] hover:text-white disabled:opacity-40 disabled:cursor-not-allowed transition-colors"
              onClick={selectFiles}
              disabled={starting()}
            >
              <div class="space-y-2">
                <p class="text-lg">Select Files</p>
                <p class="text-sm">Choose individual files</p>
              </div>
            </button>

            <button
              class="flex-1 py-12 border-2 border-dashed border-[#333] hover:border-[#3b82f6] rounded-xl text-[#a0a0a0] hover:text-white disabled:opacity-40 disabled:cursor-not-allowed transition-colors"
              onClick={selectFolder}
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
                size: 0,
              }))}
            />
            <div>
              <button
                class="w-full py-3 bg-[#3b82f6] hover:bg-[#2563eb] disabled:opacity-40 disabled:cursor-not-allowed rounded-lg font-semibold transition-colors"
                onClick={handleSend}
                disabled={starting()}
              >
                {starting() ? "Starting..." : "Start Sending"}
              </button>
              <p role="status" class="text-sm text-[#a0a0a0]">
                <Show when={transfer.starting === "refused"}>
                  <span class="block pt-2">The files of this transfer are fixed.</span>
                </Show>
              </p>
            </div>
          </Show>

          <button
            class="text-sm text-[#a0a0a0] hover:text-white transition-colors"
            onClick={() => {
              abandonStart();
              void leaveTransfer();
            }}
          >
            Back
          </button>
        </div>
      </Show>

      <Show when={transfer.phase === "waiting"}>
        <div class="text-center space-y-6">
          <CodeDisplay code={transfer.code} />
          <div class="flex items-center justify-center gap-2 text-[#a0a0a0]">
            <div class="w-2 h-2 bg-[#3b82f6] rounded-full animate-pulse" />
            <p>Waiting for receiver...</p>
          </div>
          <Show when={transfer.senderPort > 0}>
            <p class="text-xs text-[#555]">
              Listening on port {transfer.senderPort}
            </p>
          </Show>
          <button
            class="text-sm text-[#a0a0a0] hover:text-white transition-colors"
            onClick={() => {
              abandonStart();
              void leaveTransfer();
            }}
          >
            Cancel
          </button>
        </div>
      </Show>
    </div>
  );
}
