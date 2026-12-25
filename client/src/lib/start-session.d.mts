import type { StartGuard } from "./start-guard.mjs";

export interface NewSession {
  sessionId: string;
  connectionType: "negotiating";
  connectionLock: "unknown";
}
export declare function newSession(sessionId: string): NewSession;
export declare function startSession<T extends string | { session_id: string }>(
  guard: StartGuard,
  start: () => Promise<T>,
  on: {
    apply: (session: NewSession, answer: T) => void;
    cancel: (sessionId: string) => Promise<unknown>;
    fail: (error: unknown) => void;
  }
): Promise<void>;
