export declare function declineOffer(
  sessionId: string,
  on: {
    answer: (sessionId: string, accept: boolean) => Promise<unknown>;
    cancel: (sessionId: string) => Promise<unknown>;
  }
): Promise<void>;
