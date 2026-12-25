import { createSignal } from "solid-js";
import { createStore } from "solid-js/store";
import { createVisits } from "../lib/visit.mjs";
import type { FileOfferInfo } from "../lib/tauri-bridge";

export interface SpeedDataPoint {
  timestamp: number;
  speedBps: number;
}

export interface TransferProgress {
  bytesTransferred: number;
  bytesTotal: number;
  speedBps: number;
  etaSeconds: number;
  currentFile: string;
  percent: number;
  completedFiles: string[];
  speedHistory: SpeedDataPoint[];
}

export interface TransferSummary {
  fileCount: number;
  totalBytes: number;
  durationSeconds: number;
  averageSpeed: number;
}

export type TransferPhase =
  | "idle"
  | "selecting"
  | "waiting"
  | "entering-code"
  | "connecting"
  | "offer"
  | "transferring"
  | "completed"
  | "error";

export interface TransferStore {
  phase: TransferPhase;
  role: "sender" | "receiver" | null;
  code: string;
  sessionId: string;
  senderPort: number;
  selectedFiles: string[];
  /**
   * A start of sending is on its way, with the files that were selected then.
   * "refused": other files came since, and the screen says why it did not take them.
   */
  starting: false | "waiting" | "refused";
  offerFiles: FileOfferInfo[];
  progress: TransferProgress;
  summary: TransferSummary;
  error: string;
  connectionType: "direct" | "relay" | "other" | "negotiating";
  /** Key exchange of the connection; anything but "post_quantum" is shown as the older lock. */
  connectionLock: "post_quantum" | "classical" | "unknown";
}

const defaultProgress: TransferProgress = {
  bytesTransferred: 0,
  bytesTotal: 0,
  speedBps: 0,
  etaSeconds: 0,
  currentFile: "",
  percent: 0,
  completedFiles: [],
  speedHistory: [],
};

const defaultSummary: TransferSummary = {
  fileCount: 0,
  totalBytes: 0,
  durationSeconds: 0,
  averageSpeed: 0,
};

export const [transfer, setTransfer] = createStore<TransferStore>({
  phase: "idle",
  role: null,
  code: "",
  sessionId: "",
  senderPort: 0,
  selectedFiles: [],
  starting: false,
  offerFiles: [],
  progress: { ...defaultProgress },
  summary: { ...defaultSummary },
  error: "",
  connectionType: "negotiating",
  connectionLock: "unknown",
});

export function resetTransfer() {
  setTransfer({
    phase: "idle",
    role: null,
    code: "",
    sessionId: "",
    senderPort: 0,
    selectedFiles: [],
    starting: false,
    offerFiles: [],
    progress: { ...defaultProgress },
    summary: { ...defaultSummary },
    error: "",
    connectionType: "negotiating",
    connectionLock: "unknown",
  });
}

/** For files that come now: whether a start on its way refuses them. */
export function refuseFiles(): boolean {
  if (transfer.starting) setTransfer("starting", "refused");
  return transfer.starting !== false;
}

export const [showSettings, setShowSettings] = createSignal(false);

/** Whatever waits for an answer takes this first, and the answer counts in the same visit only. */
export const thisVisit = createVisits(() =>
  [showSettings(), transfer.phase, transfer.role, transfer.sessionId, !!transfer.starting].join()
);

export function addSpeedDataPoint(speedBps: number) {
  const now = Date.now();
  setTransfer("progress", "speedHistory", (prev) => {
    // Keep only last 30 seconds of data
    const filtered = prev.filter(p => now - p.timestamp < 30000);
    return [...filtered, { timestamp: now, speedBps }];
  });
}
