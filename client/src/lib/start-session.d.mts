import type { StartGuard } from "./start-guard.mjs";
import type { ProgressEvent } from "./tauri-bridge";

export interface NewSession {
  sessionId: string;
  connectionType: "negotiating";
  connectionLock: "unknown";
}
export declare function newSession(sessionId: string): NewSession;
export interface EarlyEvents<E extends { session_id: string }> {
  listen(handler: (event: E) => void): void;
  keep(event: E): void;
  begin(): void;
  replay(sessionId: string): void;
  end(): void;
}
export declare function createEarlyEvents(): EarlyEvents<ProgressEvent>;
export declare const earlyEvents: EarlyEvents<ProgressEvent>;
export declare function startSession<
  T extends string | { session_id: string },
  V extends unknown[],
>(
  guard: StartGuard,
  start: (...values: V) => Promise<T>,
  on: {
    values: V;
    ready: () => Promise<void>;
    apply: (session: NewSession, answer: T) => void;
    cancel: (sessionId: string) => Promise<unknown>;
    fail: (error: unknown) => void;
    early?: EarlyEvents<ProgressEvent>;
  }
): Promise<void>;
