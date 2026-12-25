import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWebview, type DragDropEvent } from "@tauri-apps/api/webview";

export interface SendStarted {
  code: string;
  session_id: string;
  port: number;
}

export interface FileOfferInfo {
  name: string;
  size: number;
  relativePath?: string;
}

export interface TransferProgress {
  type: "transferProgress";
  session_id: string;
  bytes_transferred: number;
  bytes_total: number;
  speed_bps: number;
  eta_seconds: number;
  current_file: string;
  percent: number;
}

export interface TransferCompleteEvent {
  type: "transferComplete";
  session_id: string;
  duration_seconds: number;
  average_speed: number;
  total_bytes: number;
  file_count: number;
}

export interface FileOfferEvent {
  type: "fileOffer";
  session_id: string;
  files: FileOfferInfo[];
}

export interface FileCompletedEvent {
  type: "fileCompleted";
  session_id: string;
  name: string;
}

export interface ErrorEvent {
  type: "error";
  session_id: string;
  message: string;
}

export interface StateChangedEvent {
  type: "stateChanged";
  session_id: string;
  state: string;
}

export interface ConnectionTypeChangedEvent {
  type: "connectionTypeChanged";
  session_id: string;
  connection_type: "direct" | "relay";
  /** Key exchange that secured the connection; relayed transfers are "classical". */
  lock: "post_quantum" | "classical";
}

export type ProgressEvent =
  | TransferProgress
  | TransferCompleteEvent
  | FileOfferEvent
  | FileCompletedEvent
  | ErrorEvent
  | StateChangedEvent
  | ConnectionTypeChangedEvent;

export async function startSend(
  filePaths: string[],
  signalServerUrl?: string
): Promise<SendStarted> {
  return invoke<SendStarted>("start_send", {
    filePaths,
    signalServerUrl,
  });
}

export async function startReceive(
  code: string,
  saveDir: string,
  signalServerUrl?: string
): Promise<string> {
  return invoke<string>("start_receive", {
    code,
    saveDir,
    signalServerUrl,
  });
}

/** Both starts look for this rule by themselves. The window only shows and changes it. */
export async function getRequirePostQuantum(): Promise<boolean> {
  return invoke<boolean>("get_require_post_quantum");
}

export async function setRequirePostQuantum(required: boolean): Promise<void> {
  return invoke("set_require_post_quantum", { required });
}

export async function acceptTransfer(
  sessionId: string,
  accept: boolean
): Promise<void> {
  return invoke("accept_transfer", { sessionId, accept });
}

export async function cancelTransfer(sessionId: string): Promise<void> {
  return invoke("cancel_transfer", { sessionId });
}

export async function getConnectHomes(): Promise<boolean> {
  return invoke("get_connect_homes");
}

export async function setConnectHomes(on: boolean): Promise<void> {
  return invoke("set_connect_homes", { on });
}

export function onTransferProgress(
  handler: (event: ProgressEvent) => void
): Promise<UnlistenFn> {
  return listen<ProgressEvent>("transfer:progress", (e) => handler(e.payload));
}

export type FileDrag = DragDropEvent;

/** Files that are dragged over the window or dropped on it, with their paths. */
export async function onFileDrag(handler: (event: FileDrag) => void): Promise<UnlistenFn> {
  return getCurrentWebview().onDragDropEvent((e) => handler(e.payload));
}
