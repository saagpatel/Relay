import type { StartGuard } from "./start-guard.mjs";

export interface NewSession {
  sessionId: string;
  connectionType: "negotiating";
  connectionLock: "unknown";
}
export declare function newSession(sessionId: string): NewSession;
export declare function startSession(
  guard: StartGuard,
  start: () => Promise<string>,
  on: {
    apply: (session: NewSession) => void;
    cancel: (sessionId: string) => Promise<unknown>;
    fail: (error: unknown) => void;
  }
): Promise<void>;
