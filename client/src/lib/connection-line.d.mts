export declare const LINES: {
  directPostQuantum: string;
  directOlder: string;
  relayedOlder: string;
  connecting: string;
};
export declare function connectionLine(
  connectionType: "direct" | "relay" | "negotiating",
  lock: string
): string;
export declare function lockForEvent(
  connectionType: string,
  lock: string | undefined
): "post_quantum" | "classical";
export declare function connectionTone(
  connectionType: "direct" | "relay" | "negotiating",
  lock: string
): "ok" | "notice" | "idle";
