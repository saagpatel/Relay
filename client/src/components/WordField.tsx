import { createSignal, createUniqueId, For, Show } from "solid-js";
import { WORDLIST } from "../lib/wordlist";
import { moveChoice, suggest } from "../lib/code-entry.mjs";

interface Props {
  label: string;
  value: string;
  onValue: (word: string) => void;
  /** After a suggestion was taken, by mouse or by keyboard. */
  onTaken?: () => void;
  /** Enter while no suggestion is chosen. */
  onEnter?: () => void;
  ref?: (el: HTMLInputElement) => void;
  disabled?: boolean;
}

/**
 * A word of the transfer code, with suggestions. Arrow keys choose one, Enter
 * takes it, Escape closes the list. The focus stays in the field throughout, so
 * a screen reader hears each choice through aria-activedescendant.
 */
export default function WordField(props: Props) {
  const listId = createUniqueId();
  const [open, setOpen] = createSignal(false);
  const [chosen, setChosen] = createSignal(-1);
  const words = () => (open() ? suggest(WORDLIST, props.value) : []);
  const optionId = (index: number) => `${listId}-${index}`;

  function show() {
    setOpen(true);
    setChosen(-1);
  }

  function take(word: string) {
    props.onValue(word);
    setOpen(false);
    props.onTaken?.();
  }

  function handleKeyDown(e: KeyboardEvent) {
    // These keys belong to an input method while it puts a word together.
    if (e.isComposing) return;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (!open()) show();
      setChosen(moveChoice(e.key, chosen(), words().length));
      document.getElementById(optionId(chosen()))?.scrollIntoView?.({ block: "nearest" });
    } else if (e.key === "Escape") {
      setOpen(false);
    } else if (e.key === "Enter") {
      // Held down, it would take the word and then connect before anyone has read the code.
      if (e.repeat) return;
      const word = words()[chosen()];
      if (word) take(word);
      else props.onEnter?.();
    }
  }

  return (
    <div class="relative">
      <input
        ref={props.ref}
        type="text"
        role="combobox"
        aria-label={props.label}
        aria-autocomplete="list"
        aria-expanded={words().length > 0}
        aria-controls={listId}
        aria-activedescendant={words()[chosen()] ? optionId(chosen()) : undefined}
        autocomplete="off"
        value={props.value}
        onInput={(e) => {
          props.onValue(e.currentTarget.value);
          show();
        }}
        onFocus={show}
        onBlur={() => setOpen(false)}
        onKeyDown={handleKeyDown}
        class="w-36 h-14 px-3 text-lg font-mono bg-raised border border-line rounded-lg focus:border-focus focus:outline-none transition-colors"
        placeholder="word"
        disabled={props.disabled}
      />
      <Show when={words().length > 0}>
        <div
          id={listId}
          role="listbox"
          aria-label={`${props.label}: suggestions`}
          class="absolute top-full left-0 w-full mt-1 bg-raised border border-line rounded-lg overflow-hidden z-10"
          // Pressing the mouse here must not take the focus out of the field:
          // that would close the list before the click arrives.
          onMouseDown={(e) => e.preventDefault()}
        >
          <For each={words()}>
            {(word, index) => (
              <div
                id={optionId(index())}
                role="option"
                aria-selected={index() === chosen()}
                class={`w-full px-3 py-2 text-left text-sm font-mono cursor-pointer ${
                  index() === chosen() ? "bg-accent text-on-accent" : "hover:bg-raised-hover"
                }`}
                onClick={() => take(word)}
              >
                {word}
              </div>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}
