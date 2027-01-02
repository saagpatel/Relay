import { createSignal, onCleanup, Show } from "solid-js";
import { open } from "@tauri-apps/plugin-dialog";
import { thisVisit, transfer, setTransfer, resetTransfer } from "../stores/transfer";
import { settingsSettled } from "../stores/connect-homes";
import { settings, updateSetting } from "../stores/settings";
import { startReceive } from "../lib/tauri-bridge";
import { formatBytes } from "../lib/format";
import { startSession } from "../lib/start-session.mjs";
import { acceptOffer } from "../lib/end-session.mjs";
import { backend, cancelAbandoned, couldNotStop, leaveTransfer, wanted } from "../lib/leave-transfer";
import CodeInput from "./CodeInput";
import FileList from "./FileList";

export default function ReceiveView() {
  const [saveDir, setSaveDir] = createSignal("");

  onCleanup(() => {
    // Settings opened mid-start: come back to the code, not to a spinner
    // that waits for a session nobody started.
    if (transfer.phase === "connecting" && !transfer.sessionId) {
      setTransfer("phase", "entering-code");
    }
  });

  let asking = false;

  /** Asks where files go, once: the answer is the default from then on. Null without an answer. */
  async function askForFolder(): Promise<string | null> {
    if (asking) return null;
    asking = true;
    const here = thisVisit();
    try {
      const folder = await open({ multiple: false, directory: true, title: "Save received files in" });
      if (!folder || !here()) return null;
      updateSetting("defaultSaveDir", folder);
      return folder;
    } catch (e) {
      if (here()) {
        setTransfer("error", String(e));
        setTransfer("phase", "error");
      }
      return null;
    } finally {
      asking = false;
    }
  }

  async function handleCodeSubmit(code: string) {
    // Only to see whether it is empty: a folder name may begin or end with a space.
    const dir = [saveDir(), settings.defaultSaveDir].find((folder) => folder.trim()) ?? (await askForFolder());
    if (!dir) return;
    setTransfer("phase", "connecting");
    // Cancel, Escape or Settings while start_receive is in flight end this visit:
    // that session is cancelled instead of shown.
    await startSession(
      thisVisit(),
      startReceive,
      {
        values: [code, dir, settings.signalServerUrl || undefined],
        ready: settingsSettled,
        apply: (session) => setTransfer(session),
        cancel: cancelAbandoned,
        fail: (e) => {
          setTransfer("error", String(e));
          setTransfer("phase", "error");
        },
      }
    );
  }

  async function handleAccept() {
    const sessionId = transfer.sessionId;
    // A Decline may have failed before. "Try again" must not stop it now.
    wanted(sessionId);
    const failed = await acceptOffer(sessionId, backend);
    if (!failed) return;
    if (!failed.ended) return couldNotStop(sessionId);
    if (transfer.sessionId !== sessionId) return;
    setTransfer("error", String(failed.error));
    setTransfer("phase", "error");
  }

  return (
    <div class="w-full max-w-lg space-y-6">
      <Show when={transfer.phase === "entering-code"}>
        <div class="space-y-6">
          <h2 tabindex="-1" data-screen-title class="text-2xl font-semibold text-center">Receive Files</h2>
          <CodeInput onSubmit={handleCodeSubmit} />

          <div class="space-y-3 pt-2">
            <input
              type="text"
              value={saveDir()}
              onInput={(e) => setSaveDir(e.currentTarget.value)}
              class="w-full px-3 py-2 text-sm bg-raised border border-line rounded-lg focus:border-focus focus:outline-none"
              aria-label="Folder to save received files in"
              placeholder={
                settings.defaultSaveDir.trim()
                  ? `Save to (default: ${settings.defaultSaveDir})`
                  : "Save to (Relay asks if this is empty)"
              }
            />
          </div>

          <div class="text-center">
            <button
              class="text-sm text-muted hover:text-fg transition-colors"
              onClick={resetTransfer}
            >
              Back
            </button>
          </div>
        </div>
      </Show>

      <Show when={transfer.phase === "connecting"}>
        <div class="text-center space-y-4">
          <div class="w-12 h-12 mx-auto border-2 border-focus border-t-transparent rounded-full animate-spin" />
          <p tabindex="-1" data-screen-title class="text-muted">Connecting to sender...</p>
          <button
            class="text-sm text-muted hover:text-fg transition-colors"
            onClick={() => void leaveTransfer()}
          >
            Cancel
          </button>
        </div>
      </Show>

      <Show when={transfer.phase === "offer"}>
        <div class="space-y-6">
          <h2
            tabindex="-1"
            data-screen-title
            aria-describedby="offer-summary"
            class="text-xl font-semibold text-center"
          >
            Incoming Files
          </h2>
          <div class="bg-surface border border-line rounded-xl p-4">
            <FileList
              files={transfer.offerFiles.map((f) => ({
                name: f.name,
                size: f.size,
              }))}
            />
            <div id="offer-summary" class="mt-3 pt-3 border-t border-line text-sm text-muted text-right">
              {transfer.offerFiles.length} file(s),{" "}
              {formatBytes(
                transfer.offerFiles.reduce((sum, f) => sum + f.size, 0)
              )}
            </div>
          </div>
          <div class="flex gap-3 justify-center">
            <button
              class="px-6 py-3 bg-accent hover:bg-accent-strong text-on-accent rounded-lg font-semibold transition-colors"
              onClick={handleAccept}
            >
              Accept
            </button>
            <button
              class="px-6 py-3 bg-raised hover:bg-raised-hover border border-line rounded-lg transition-colors"
              onClick={() => leaveTransfer("decline")}
            >
              Decline
            </button>
          </div>
        </div>
      </Show>
    </div>
  );
}
