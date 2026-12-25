import { createSignal, For } from "solid-js";
import { WORDLIST } from "../lib/wordlist";

interface Props {
  onSubmit: (code: string) => void;
  disabled?: boolean;
}

export default function CodeInput(props: Props) {
  // Nameplate: the room number the server allocated (1-99999, usually short).
  const [nameplate, setNameplate] = createSignal("");
  const [word1, setWord1] = createSignal("");
  const [word2, setWord2] = createSignal("");
  const [suggestions1, setSuggestions1] = createSignal<string[]>([]);
  const [suggestions2, setSuggestions2] = createSignal<string[]>([]);

  let word1Ref: HTMLInputElement | undefined;
  let word2Ref: HTMLInputElement | undefined;

  function getSuggestions(input: string): string[] {
    if (input.length < 1) return [];
    const lower = input.toLowerCase();
    return WORDLIST.filter((w) => w.startsWith(lower)).slice(0, 5);
  }

  function handleNameplateInput(value: string) {
    // A dash typed after the number moves on to the first word.
    if (value.endsWith("-")) {
      word1Ref?.focus();
    }
    setNameplate(value.replace(/\D/g, "").replace(/^0+/, "").slice(0, 5));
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
          onInput={(e) => handleNameplateInput(e.currentTarget.value)}
          aria-label="Transfer code number"
          class="w-20 h-14 text-center text-2xl font-mono bg-raised border border-line rounded-lg focus:border-focus focus:outline-none transition-colors"
          placeholder="1"
          disabled={props.disabled}
        />
        <span class="text-2xl text-muted">-</span>
        <div class="relative">
          <input
            ref={word1Ref}
            type="text"
            value={word1()}
            onInput={(e) => {
              setWord1(e.currentTarget.value);
              setSuggestions1(getSuggestions(e.currentTarget.value));
            }}
            onFocus={() => setSuggestions1(getSuggestions(word1()))}
            onBlur={() => setTimeout(() => setSuggestions1([]), 200)}
            class="w-36 h-14 px-3 text-lg font-mono bg-raised border border-line rounded-lg focus:border-focus focus:outline-none transition-colors"
            aria-label="First word of the transfer code"
            placeholder="word"
            disabled={props.disabled}
          />
          {suggestions1().length > 0 && (
            <div class="absolute top-full left-0 w-full mt-1 bg-raised border border-line rounded-lg overflow-hidden z-10">
              <For each={suggestions1()}>
                {(word) => (
                  <button
                    class="suggestion w-full px-3 py-2 text-left text-sm font-mono hover:bg-raised-hover transition-colors"
                    onMouseDown={() => {
                      setWord1(word);
                      setSuggestions1([]);
                      word2Ref?.focus();
                    }}
                  >
                    {word}
                  </button>
                )}
              </For>
            </div>
          )}
        </div>
        <span class="text-2xl text-muted">-</span>
        <div class="relative">
          <input
            ref={word2Ref}
            type="text"
            value={word2()}
            onInput={(e) => {
              setWord2(e.currentTarget.value);
              setSuggestions2(getSuggestions(e.currentTarget.value));
            }}
            onFocus={() => setSuggestions2(getSuggestions(word2()))}
            onBlur={() => setTimeout(() => setSuggestions2([]), 200)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && isValid()) handleSubmit();
            }}
            class="w-36 h-14 px-3 text-lg font-mono bg-raised border border-line rounded-lg focus:border-focus focus:outline-none transition-colors"
            aria-label="Second word of the transfer code"
            placeholder="word"
            disabled={props.disabled}
          />
          {suggestions2().length > 0 && (
            <div class="absolute top-full left-0 w-full mt-1 bg-raised border border-line rounded-lg overflow-hidden z-10">
              <For each={suggestions2()}>
                {(word) => (
                  <button
                    class="suggestion w-full px-3 py-2 text-left text-sm font-mono hover:bg-raised-hover transition-colors"
                    onMouseDown={() => {
                      setWord2(word);
                      setSuggestions2([]);
                    }}
                  >
                    {word}
                  </button>
                )}
              </For>
            </div>
          )}
        </div>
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
