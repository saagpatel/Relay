import { createSignal, onMount } from "solid-js";
import { getConnectHomes, setConnectHomes } from "../lib/tauri-bridge";

/** "Try direct connections between homes". The app keeps it, not the window. */
export default function ConnectHomes() {
  const [on, setOn] = createSignal(false);
  const [failed, setFailed] = createSignal(false);
  const [busy, setBusy] = createSignal(true);

  const change = async (wanted?: boolean) => {
    setBusy(true);
    try {
      if (wanted !== undefined) await setConnectHomes(wanted);
      setFailed(false);
    } catch {
      setFailed(true);
    }
    // What counts is what the next transfer will find.
    setOn(await getConnectHomes().catch(() => false));
    setBusy(false);
  };
  onMount(() => change());

  return (
    <div class="space-y-2">
      <label class="flex items-center gap-2 text-sm">
        <input
          type="checkbox"
          checked={on()}
          aria-disabled={busy()}
          aria-describedby="connect-homes-text"
          onChange={(e) => {
            const wanted = e.currentTarget.checked;
            e.currentTarget.checked = on();
            // Not "disabled" meanwhile: that would take the focus away.
            if (!busy()) void change(wanted);
          }}
        />
        Try direct connections between homes
      </label>
      <p id="connect-homes-text" class="text-xs opacity-80">
        Works when both sides turn it on. Your copy then asks the signaling
        server for the address of your internet connection and tells it to the
        other person's copy, also if their side has this off. If no direct
        connection comes about, everything goes as without this setting. It
        counts from the next transfer on.
      </p>
      <p role="alert" class="text-xs">
        {failed() ? "The setting could not be saved." : ""}
      </p>
    </div>
  );
}
