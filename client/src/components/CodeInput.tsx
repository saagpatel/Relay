import { createSignal } from "solid-js";
import { WORDLIST } from "../lib/wordlist";
import { cleanNumber } from "../lib/code-entry.mjs";
import WordField from "./WordField";

interface Props {
  onSubmit: (code: string) => void;
  disabled?: boolean;
}

export default function CodeInput(props: Props) {
  // Nameplate: the room number the server allocated (1-99999, usually short).
  const [nameplate, setNameplate] = createSignal("");
  const [word1, setWord1] = createSignal("");
  const [word2, setWord2] = createSignal("");

  let word1Ref: HTMLInputElement | undefined;
  let word2Ref: HTMLInputElement | undefined;

  function handleNameplateInput(field: HTMLInputElement) {
    // An input method may write full-width digits and a full-width dash.
    const typed = field.value.normalize("NFKC");
    // A dash typed after the number moves on to the first word. A Japanese keyboard
    // writes the long vowel mark or the minus sign with the same key.
    const next = /[-\u30fc\u2212]$/.test(typed);
    const number = cleanNumber(typed);
    // Written back by hand: when only the dash was new, the number is the same
    // as before, nothing is drawn again, and the dash would stay in the field.
    if (field.value !== number) field.value = number;
    setNameplate(number);
    if (next) word1Ref?.focus();
  }

  function handleSubmit() {
    const code = `${nameplate()}-${word1().toLowerCase()}-${word2().toLowerCase()}`;
    props.onSubmit(code);
  }

  function isValid(): boolean {
    return (
      nameplate().length >= 1 &&
      WORDLIST.includes(word1().toLowerCase()) &&
      WORDLIST.includes(word2().toLowerCase())
    );
  }

  return (
    <div class="space-y-4">
      <p class="text-sm text-muted uppercase tracking-wider text-center">
        Enter Transfer Code
      </p>
      <div class="flex items-center gap-2 justify-center">
        <input
          type="text"
          inputMode="numeric"
          maxLength={6}
          value={nameplate()}
          // Not while an input method is at work: writing back would disturb it.
          onInput={(e) => {
            if (!e.isComposing) handleNameplateInput(e.currentTarget);
          }}
          onCompositionEnd={(e) => handleNameplateInput(e.currentTarget)}
          aria-label="Transfer code number"
          class="w-20 h-14 text-center text-2xl font-mono bg-raised border border-line rounded-lg focus:border-focus focus:outline-none transition-colors"
          placeholder="1"
          disabled={props.disabled}
        />
        <span class="text-2xl text-muted">-</span>
        <WordField
          ref={(el) => (word1Ref = el)}
          label="First word of the transfer code"
          value={word1()}
          onValue={setWord1}
          onTaken={() => word2Ref?.focus()}
          disabled={props.disabled}
        />
        <span class="text-2xl text-muted">-</span>
        <WordField
          ref={(el) => (word2Ref = el)}
          label="Second word of the transfer code"
          value={word2()}
          onValue={setWord2}
          onEnter={() => {
            if (isValid()) handleSubmit();
          }}
          disabled={props.disabled}
        />
      </div>
      <div class="text-center">
        <button
          class="px-6 py-3 bg-accent hover:bg-accent-strong text-on-accent disabled:opacity-40 disabled:cursor-not-allowed rounded-lg font-semibold transition-colors"
          onClick={handleSubmit}
          disabled={!isValid() || props.disabled}
        >
          Connect
        </button>
      </div>
    </div>
  );
}
