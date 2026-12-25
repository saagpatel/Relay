interface Backend {
  answer: (sessionId: string, accept: boolean) => Promise<unknown>;
  cancel: (sessionId: string) => Promise<unknown>;
}
export declare function endSession(
  sessionId: string,
  backend: Backend,
  decline?: boolean
): Promise<boolean>;
export declare function acceptOffer(
  sessionId: string,
  backend: Backend
): Promise<null | { error: unknown; ended: boolean }>;
