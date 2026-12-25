import type { TransferPhase } from "../stores/transfer";
export function phaseForState(current: TransferPhase, role: "sender" | "receiver" | null, state: string): TransferPhase;
export function eventFate(phase: TransferPhase, sessionId: string, event: { session_id: string }): "apply" | "keep" | "drop";
