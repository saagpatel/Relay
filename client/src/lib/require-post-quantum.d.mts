export declare const REQUIRE_POST_QUANTUM_KEY: string;
export declare function parseRequirePostQuantum(raw: string | null | undefined): boolean;
export declare function readRequirePostQuantum(
  storage: () => { getItem(key: string): string | null }
): boolean;
export declare function watchRequirePostQuantum(
  target: EventTarget,
  refresh: () => void
): () => void;
export declare function saveRequirePostQuantum(
  storage: () => { setItem(key: string, value: string): void },
  value: boolean
): boolean;
