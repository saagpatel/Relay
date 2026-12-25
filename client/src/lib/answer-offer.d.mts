interface Backend {
  answer: (sessionId: string, accept: boolean) => Promise<unknown>;
  cancel: (sessionId: string) => Promise<unknown>;
}
export declare function acceptOffer(sessionId: string, on: Backend): Promise<void>;
export declare function declineOffer(sessionId: string, on: Backend): Promise<void>;
