export type ConnectionType = "direct" | "relay" | "other" | "negotiating";

export declare const LINES: {
  directPostQuantum: string;
  directOlder: string;
  relayedOlder: string;
  unnamedOlder: string;
  connecting: string;
};
export declare function connectionForEvent(
  type: unknown,
  lock: unknown
): {
  connectionType: "direct" | "relay" | "other";
  connectionLock: "post_quantum" | "classical";
};
export declare function connectionLine(connectionType: ConnectionType, lock: string): string;
export declare function connectionTone(
  connectionType: ConnectionType,
  lock: string
): "ok" | "notice" | "idle";
