import { createEffect, createSignal, on, onMount, onCleanup, Switch, Match, Show } from "solid-js";
import { transfer, setTransfer, resetTransfer, refuseFiles, addSpeedDataPoint } from "./stores/transfer";
import { settings, applyTheme } from "./stores/settings";
import { onTransferProgress, type ProgressEvent } from "./lib/tauri-bridge";
import { open } from "@tauri-apps/plugin-dialog";
import { eventFate, phaseForState } from "./lib/phase-transition.mjs";
import { connectionForEvent } from "./lib/connection-line.mjs";
import { failedAgain, hasEnded, leaveTransfer, stopAgain, trying, unstopped } from "./lib/leave-transfer";
import { composing } from "./lib/code-entry.mjs";
import { escapeAction } from "./lib/escape-action.mjs";
import { earlyEvents } from "./lib/start-session.mjs";
import SendView from "./components/SendView";
import ReceiveView from "./components/ReceiveView";
import TransferProgress from "./components/TransferProgress";
import CompletionView from "./components/CompletionView";
import ConnectionStatus from "./components/ConnectionStatus";
import Settings from "./components/Settings";
import { lockRule } from "./stores/lock-rule";
import "./styles/app.css";

export default function App() {
  let unlisten: (() => void) | undefined;
  const [showSettings, setShowSettings] = createSignal(false);
  const [isDragActive, setIsDragActive] = createSignal(false);

  // A new screen takes away the button that was pressed, and the focus with it.
  // So the title of the new screen gets it: Tab goes on from there, and a screen
  // reader says what came up, an offer included. The warning below the screens
  // stays when they change, and so does the focus on its button. When the warning
  // goes, its button goes too, and the title gets the focus again.
  createEffect(
    on(
      () => [showSettings() ? "settings" : transfer.phase, unstopped()],
      () => {
        const focused = document.activeElement;
        if (focused && focused !== document.body) return;
        document.querySelector<HTMLElement>("[data-screen-title]")?.focus();
      },
      { defer: true }
    )
  );

  onMount(async () => {
    earlyEvents.listen(handleProgressEvent);
    unlisten = await onTransferProgress(handleProgressEvent);

    // Add drag-and-drop handlers
    const handleDragOver = (e: DragEvent) => {
      e.preventDefault();
      e.stopPropagation();
      const taken = !transfer.starting && !showSettings();
      if (e.dataTransfer) {
        e.dataTransfer.dropEffect = taken ? "copy" : "none";
        // After "none" no drop follows, so a start has to say here why it takes no files.
        if (e.dataTransfer.types.includes("Files")) refuseFiles();
      }
      setIsDragActive(taken);
    };

    const handleDragLeave = (e: DragEvent) => {
      e.preventDefault();
      e.stopPropagation();
      setIsDragActive(false);
    };

    const handleDrop = async (e: DragEvent) => {
      e.preventDefault();
      e.stopPropagation();
      setIsDragActive(false);

      // The send screen may be behind Settings, where nobody sees its files change.
      if (showSettings()) return;

      // Only handle drops when in idle or selecting phase
      if (transfer.phase !== "idle" && transfer.phase !== "selecting") {
        return;
      }

      if (e.dataTransfer?.files && e.dataTransfer.files.length > 0) {
        const paths: string[] = [];
        for (let i = 0; i < e.dataTransfer.files.length; i++) {
          const file = e.dataTransfer.files[i];
          // @ts-ignore - Tauri adds path property to File objects
          if (file.path) {
            // @ts-ignore
            paths.push(file.path);
          }
        }

        if (paths.length > 0 && !refuseFiles()) {
          setTransfer("phase", "selecting");
          setTransfer("role", "sender");
          setTransfer("selectedFiles", paths);
        }
      }
    };

    document.addEventListener("dragover", handleDragOver);
    document.addEventListener("dragleave", handleDragLeave);
    document.addEventListener("drop", handleDrop);

    // Listen for system theme changes
    const mediaQuery = window.matchMedia("(prefers-color-scheme: dark)");
    const handleThemeChange = () => {
      if (settings.theme === "system") {
        applyTheme("system");
      }
    };
    mediaQuery.addEventListener("change", handleThemeChange);

    // Add keyboard shortcuts. A picker or the clipboard can take long to answer, and by
    // then something else may be on screen.
    const isHome = () => transfer.phase === "idle" && !showSettings();
    const handleKeyDown = async (e: KeyboardEvent) => {
      if (composing(e)) return;
      const isMac = navigator.platform.toUpperCase().indexOf("MAC") >= 0;
      const metaKey = isMac ? e.metaKey : e.ctrlKey;

      // Escape closes Settings first, also from one of its fields. A key held
      // down closes only that: the repeats must not reach what comes up behind.
      const escape = e.key === "Escape" ? escapeAction(transfer.phase, showSettings()) : "none";
      if (escape === "close-settings") {
        e.preventDefault();
        if (!e.repeat) setShowSettings(false);
        return;
      }

      // Don't trigger shortcuts when user is typing in an input/textarea
      const target = e.target as HTMLElement;
      if (target.tagName === "INPUT" || target.tagName === "TEXTAREA") {
        return;
      }

      // Cmd+O / Ctrl+O: Open file picker
      if (metaKey && e.key === "o") {
        e.preventDefault();
        if (isHome()) {
          const selected = await open({ multiple: true, directory: false });
          if (selected && isHome()) {
            const paths = Array.isArray(selected) ? selected : [selected];
            setTransfer("phase", "selecting");
            setTransfer("role", "sender");
            setTransfer("selectedFiles", paths);
          }
        }
      }

      // Cmd+V / Ctrl+V: Paste transfer code
      if (metaKey && e.key === "v") {
        if (isHome()) {
          e.preventDefault();
          try {
            const clipboardText = await navigator.clipboard.readText();
            if (clipboardText && isHome()) {
              // Check if it matches transfer code format (number-word-word)
              const codePattern = /^[1-9]\d{0,4}-[a-z]+-[a-z]+$/i;
              if (codePattern.test(clipboardText.trim())) {
                setTransfer("phase", "entering-code");
                setTransfer("role", "receiver");
              }
            }
          } catch (err) {
            // Clipboard permission denied or not available
            console.warn("Clipboard read failed:", err);
          }
        }
      }

      // Escape: cancel the transfer, decline the offer, or go back
      if (escape !== "none" && !e.repeat) {
        e.preventDefault();
        if (escape === "leave") resetTransfer();
        else await leaveTransfer(escape);
      }

      // Cmd+, / Ctrl+,: Open settings
      if (metaKey && e.key === ",") {
        e.preventDefault();
        setShowSettings(!showSettings());
      }
    };
    document.addEventListener("keydown", handleKeyDown);

    return () => {
      document.removeEventListener("dragover", handleDragOver);
      document.removeEventListener("dragleave", handleDragLeave);
      document.removeEventListener("drop", handleDrop);
      mediaQuery.removeEventListener("change", handleThemeChange);
      document.removeEventListener("keydown", handleKeyDown);
    };
  });

  onCleanup(() => {
    unlisten?.();
  });

  function handleProgressEvent(event: ProgressEvent) {
    if (event.type === "error" || event.type === "transferComplete") hasEnded(event.session_id);
    const fate = eventFate(transfer.phase, transfer.sessionId, event);
    if (fate === "keep") earlyEvents.keep(event);
    if (fate !== "apply") return;
    switch (event.type) {
      case "transferProgress":
        setTransfer("phase", "transferring");
        setTransfer("progress", {
          bytesTransferred: event.bytes_transferred,
          bytesTotal: event.bytes_total,
          speedBps: event.speed_bps,
          etaSeconds: event.eta_seconds,
          currentFile: event.current_file,
          percent: event.percent,
          completedFiles: transfer.progress.completedFiles,
          speedHistory: transfer.progress.speedHistory,
        });
        // Add speed data point for graph
        addSpeedDataPoint(event.speed_bps);
        break;
      case "fileCompleted":
        setTransfer("progress", "completedFiles", [
          ...transfer.progress.completedFiles,
          event.name,
        ]);
        break;
      case "transferComplete":
        setTransfer("phase", "completed");
        setTransfer("summary", {
          fileCount: event.file_count,
          totalBytes: event.total_bytes,
          durationSeconds: event.duration_seconds,
          averageSpeed: event.average_speed,
        });
        break;
      case "fileOffer":
        // The phase comes last: it gives the title the focus, and the files describe it.
        // Keep an existing session id if an older backend omits it in FileOffer.
        if (event.session_id && event.session_id.trim().length > 0) {
          setTransfer("sessionId", event.session_id);
        }
        setTransfer("offerFiles", event.files);
        setTransfer("phase", "offer");
        break;
      case "error":
        setTransfer("error", event.message);
        setTransfer("phase", "error");
        break;
      case "stateChanged":
        setTransfer("phase", phaseForState(transfer.phase, transfer.role, event.state));
        if (event.state === "connecting" && transfer.role === "receiver") {
          setTransfer("connectionType", "negotiating");
          setTransfer("connectionLock", "unknown");
        }
        break;
      case "connectionTypeChanged":
        setTransfer(connectionForEvent(event.connection_type, event.lock));
        break;
    }
  }

  return (
    <div class="flex flex-col h-screen bg-app text-fg">
      <Show when={lockRule.unconfirmed() && !showSettings()}>
        <p role="alert" class="px-6 py-3 text-sm text-center text-bad">
          The last change to "Require post-quantum lock" is not confirmed. Check
          it in Settings before you start a transfer.
        </p>
      </Show>
      <main class="flex-1 flex p-6 overflow-auto">
        {/* m-auto centers short screens and lets tall ones scroll from the top;
            items-center on the scrolling box would push the top out of reach. */}
        <div class="m-auto flex w-full justify-center">
        <Switch>
          <Match when={showSettings()}>
            <Settings onClose={() => setShowSettings(false)} />
          </Match>
          <Match when={transfer.phase === "idle"}>
            <HomeScreen onOpenSettings={() => setShowSettings(true)} />
          </Match>
          <Match
            when={
              transfer.phase === "selecting" || transfer.phase === "waiting"
            }
          >
            <SendView />
          </Match>
          <Match
            when={
              transfer.phase === "entering-code" ||
              transfer.phase === "connecting" ||
              transfer.phase === "offer"
            }
          >
            <ReceiveView />
          </Match>
          <Match when={transfer.phase === "transferring"}>
            <TransferProgress />
          </Match>
          <Match when={transfer.phase === "completed"}>
            <CompletionView />
          </Match>
          <Match when={transfer.phase === "error"}>
            <ErrorScreen />
          </Match>
        </Switch>
        </div>
      </main>
      <Show when={unstopped().length > 0}>
        <p role="alert" class="px-6 py-3 text-sm text-center text-bad">
          {failedAgain().length > 0
            ? "That did not work. A transfer may still be running."
            : "A transfer could not be stopped and may still be running."}{" "}
          <button class="underline" onClick={() => stopAgain()}>
            {trying() ? "Trying..." : "Try again"}
          </button>
        </p>
      </Show>
      <ConnectionStatus />

      {/* Drag-and-drop overlay */}
      <Show when={isDragActive()}>
        <div class="drag-overlay">
          <div class="drag-overlay-content">
            <svg class="w-16 h-16 text-on-scrim mb-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M7 16a4 4 0 01-.88-7.903A5 5 0 1115.9 6L16 6a5 5 0 011 9.9M15 13l-3-3m0 0l-3 3m3-3v12"></path>
            </svg>
            <p class="text-2xl font-bold text-on-scrim">Drop files to send</p>
            <p class="text-sm text-on-scrim-muted mt-2">Files and folders are supported</p>
          </div>
        </div>
      </Show>
    </div>
  );
}

function HomeScreen(props: { onOpenSettings: () => void }) {
  return (
    <div class="text-center space-y-8 max-w-md">
      <div class="flex justify-end">
        <button
          class="text-sm text-muted hover:text-fg transition-colors"
          onClick={props.onOpenSettings}
        >
          Settings
        </button>
      </div>
      <div class="space-y-2">
        <h1 tabindex="-1" data-screen-title class="text-4xl font-bold tracking-tight">Relay</h1>
        <p class="text-muted text-lg">
          Share files. No cloud. No accounts.
        </p>
      </div>
      <div class="flex gap-4 justify-center">
        <button
          class="px-8 py-4 bg-accent hover:bg-accent-strong text-on-accent rounded-xl text-lg font-semibold transition-colors"
          onClick={() => {
            setTransfer("phase", "selecting");
            setTransfer("role", "sender");
          }}
        >
          Send
        </button>
        <button
          class="px-8 py-4 bg-raised hover:bg-raised-hover border border-line rounded-xl text-lg font-semibold transition-colors"
          onClick={() => {
            setTransfer("phase", "entering-code");
            setTransfer("role", "receiver");
          }}
        >
          Receive
        </button>
      </div>
    </div>
  );
}

function ErrorScreen() {
  return (
    <div class="text-center space-y-6 max-w-md">
      <div class="w-16 h-16 mx-auto rounded-full bg-bad/20 flex items-center justify-center">
        <span class="text-bad text-2xl">!</span>
      </div>
      <div class="space-y-2" role="alert">
        <h2 tabindex="-1" data-screen-title class="text-xl font-semibold">Transfer Failed</h2>
        <p class="text-muted">{transfer.error}</p>
      </div>
      <button
        class="px-6 py-3 bg-raised hover:bg-raised-hover border border-line rounded-lg transition-colors"
        onClick={resetTransfer}
      >
        Try Again
      </button>
    </div>
  );
}
