import { createSignal } from "solid-js";

interface Props {
  code: string;
}

export default function CodeDisplay(props: Props) {
  const [copied, setCopied] = createSignal(false);

  async function copyCode() {
    await navigator.clipboard.writeText(props.code);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  }

  return (
    <div class="space-y-3 text-center">
      <h2 tabindex="-1" data-screen-title class="text-sm text-muted uppercase tracking-wider">
        Transfer Code
      </h2>
      <div
        class="inline-flex items-center gap-3 px-6 py-4 bg-raised border border-line rounded-xl cursor-pointer hover:border-focus transition-colors"
        onClick={copyCode}
      >
        <span class="text-3xl font-mono font-bold tracking-widest">
          {props.code}
        </span>
        <button class="text-muted hover:text-fg text-sm transition-colors">
          {copied() ? "Copied!" : "Copy"}
        </button>
      </div>
      <p class="text-sm text-muted">
        Share this code with the receiver
      </p>
    </div>
  );
}
