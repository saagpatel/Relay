# Relay Architecture

## System Overview

Relay is a peer-to-peer file transfer application with automatic connection fallback.

```
┌──────────────────┐                    ┌──────────────────┐
│   Sender Client  │                    │ Receiver Client  │
│  (Tauri + Rust)  │                    │  (Tauri + Rust)  │
└────────┬─────────┘                    └─────────┬────────┘
         │                                        │
         │  1. Allocate / join nameplate          │
         ├───────────────────┐   ┌───────────────┤
         │                   ▼   ▼                │
         │          ┌─────────────────┐           │
         │          │ Signaling Server│           │
         │          │   (Go + WebSocket)          │
         │          └─────────────────┘           │
         │                   │                    │
         │  2. Exchange keys (SPAKE2)            │
         │◄──────────────────┼──────────────────►│
         │                                        │
         │  3. Try direct QUIC connection        │
         │◄─────────────────────────────────────►│
         │                                        │
         │  4. Fallback to relay if QUIC fails   │
         │◄────── (encrypted via server) ───────►│
         │                                        │
         │  5. Transfer encrypted file chunks    │
         │◄─────────────────────────────────────►│
         │                                        │
         └────────────────────────────────────────┘
```

## Layer Architecture

### 1. Frontend Layer (Solid.js + TypeScript)
**Location**: `client/src/`

- **Components**: Dumb UI components (`SendView.tsx`, `ReceiveView.tsx`, `TransferProgress.tsx`)
- **Stores**: Solid.js reactive stores (`transfer.ts`, `settings.ts`)
- **State Machine**: App.tsx orchestrates phases (idle → selecting → waiting → transferring → completed)
- **Events**: Listens to Tauri backend events via `transfer:progress` channel

**Key Files**:
- `App.tsx` — Main state machine
- `stores/transfer.ts` — Transfer state (connection type, progress, speed history)
- `stores/settings.ts` — User settings (signal server URL, theme)
- `components/SpeedGraph.tsx` — Canvas-based real-time speed visualization

### 2. Tauri Backend Layer (Rust)
**Location**: `client/src-tauri/src/`

#### Crypto Module
- `crypto/spake.rs` — SPAKE2 password-authenticated key exchange
- `crypto/aes_gcm.rs` — AES-256-GCM symmetric encryption with per-file, per-chunk nonces
- `crypto/checksum.rs` — SHA-256 file integrity verification

#### Protocol Module
- `protocol/messages.rs` — MessagePack wire protocol (10 message types)
- `protocol/chunker.rs` — File chunking (256 KB chunks) with streaming encryption
- `protocol/reassembler.rs` — Chunk decryption + reassembly with path sanitization

#### Network Module
- `network/quic.rs` — QUIC endpoint (self-signed TLS, custom cert verifier)
- `network/signaling.rs` — WebSocket client for peer discovery
- `network/relay.rs` — WebSocket relay for encrypted forwarding
- `network/transport.rs` — Abstraction over Direct (QUIC) vs Relayed (WebSocket)

#### Transfer Module
- `transfer/sender.rs` — Sender pipeline: offer → chunks → verify
- `transfer/receiver.rs` — Receiver pipeline: accept → chunks → verify
- `transfer/code.rs` — Transfer codes: server-allocated nameplate plus two local words (`4-guitar-tiger`)
- `transfer/session.rs` — Session state machine (WaitingForPeer → Exchanging → Connecting → Transferring → Completed)
- `transfer/progress.rs` — Real-time speed/ETA tracking (3-second sliding window)

#### Commands Module (Tauri IPC)
- `commands/send.rs` — `start_send` handler
- `commands/receive.rs` — `start_receive`, `accept_transfer` handlers
- `commands/transfer.rs` — `cancel_transfer` handler
- `commands/lock_rule.rs` — `get_require_post_quantum`, `set_require_post_quantum`: the stored rule that every start asks for

### 3. Signaling Server (Go)
**Location**: `server/`

- **Session Management**: In-memory map with TTL cleanup (10 min default)
- **Peer Registration**: Code-based pairing (sender + receiver)
- **Message Forwarding**: SPAKE2 messages, cert fingerprints
- **Relay Negotiation**: Both peers must agree to relay mode
- **Binary Relay**: Rate-limited (10 MB/s default) bidirectional forwarding

**Key Files**:
- `main.go` — CLI + server initialization
- `server.go` — Session map, capacity limits, TTL
- `handler.go` — WebSocket upgrade, peer registration, message routing
- `relay.go` — Token bucket rate limiter + relay loop
- `session.go` — Thread-safe session/peer data structures

## Data Flow

### File Transfer Sequence

1. **Code Generation** (Sender)
   - User selects files → `start_send` command
   - Ask the server for a nameplate (`/ws`), then pick two words locally (e.g., `42-guitar-tiger`)
   - Register with signaling server as "sender"
   - Listen on QUIC port

2. **Peer Discovery** (Receiver)
   - User enters code → `start_receive` command
   - Register with signaling server as "receiver"
   - Server notifies sender: "peer connected"

3. **Key Exchange** (Both)
   - Exchange SPAKE2 messages via signaling server
   - Derive a shared key from the whole code as the SPAKE2 password; the server saw only the nameplate
   - Split the shared secret with HKDF into per-direction keys and a chunk key
   - Key confirmation: exchange QUIC certificate fingerprints sealed with each side's direction key and role; each side then pins the other's certificate for the direct QUIC connection

4. **Connection Negotiation** (Both)
   - **Try Direct**: Receiver connects to sender's QUIC endpoint
   - **On Success**: Direct P2P transfer (LAN speed)
   - **On Failure**: Both request relay from server
   - Server accepts relay → establishes relay loop
   - A peer waiting for the relay stops after 30 seconds in all, or as soon as the server says the other peer left. The server also sends an `error` in that case, and when a relay request arrives with nobody on the other side, because older clients ignore `peer_disconnected` while they wait

5. **File Transfer** (Both)
   - Every peer message from here on is sealed with the sender's direction key and a counter nonce (`network/secure.rs`)
   - Sender offers files (metadata: name, size, path)
   - Receiver accepts/declines
   - For each file:
     - Sender reads 256 KB chunk → encrypts → sends
     - Receiver receives → decrypts → writes to disk
   - After all chunks: verify SHA-256 checksum
   - Repeat for all files

6. **Completion** (Both)
   - All files verified → `TransferComplete` event
   - Frontend shows summary (file count, bytes, duration, speed)

## Security Model

### Threat Model
- **Users trust each other**: Share the transfer code only with the intended peer. Its nameplate is the public room number; the whole code is the SPAKE2 password.
- **Signaling server**: Sees peer IPs, nameplates, timing and frame sizes, and only sealed peer frames. It never learns a code's words, so even a malicious server can only guess them online, one attempt per session.
- **Peer identity**: QUIC peer certificates are self-signed, and each side pins the other's to the fingerprint it confirmed under the SPAKE2 key (mutual TLS, real handshake signature checks). Against an attacker without the code, key confirmation, pinning and the sealed peer channel provide mutual authentication from the code; see `formal/README.md`.

### Encryption Layers

1. **Key Exchange**: SPAKE2 (symmetric, password = transfer code)
   - Prevents MITM attacks during key derivation by anyone who does not know the code
   - Both parties must know the code; explicit key confirmation follows

2. **Transport Encryption**: AES-256-GCM
   - Chunk-level encryption with nonces derived from file and chunk indices
   - File and chunk indices are authenticated as associated data
   - Authenticated encryption detects ciphertext tampering

3. **Integrity Verification**: SHA-256
   - Per-file checksum computed during transfer
   - Verified after all chunks received
   - Mismatch triggers error + cleanup

### Input Validation

- **Path Traversal**: Validates and confines output paths to the selected save directory
- **Code Validation**: Enforces digit-word-word format
- **Offer Limits**: File count and metadata size are bounded
- **Message Length**: peers refuse frames above 4 MiB before authenticating them, and the server refuses peer messages above one frame
- **Signaling route**: senders use `/ws` (nameplate allocation), receivers `/ws/{nameplate}`; the default client URL is `ws://localhost:8080`
- **Destination default**: When no save directory is configured, the UI asks for one before it connects and keeps the answer as the default

## Performance Characteristics

- **Chunk Size**: 256 KB (optimal for Tokio + QUIC)
- **Memory**: Streaming I/O (no full file loads)
- **Speed Tracking**: 3-second sliding window for smoothing
- **Graph Update**: Every 500ms (30-second history)
- **Concurrency**: Async throughout (Tokio multi-threaded)

## Deployment

- **Client**: Tauri desktop app (macOS, Linux)
- **Server**: Self-hostable Go signaling and relay service
- **Health**: GET /health endpoint (active session count)
- **Monitoring**: Tracing logs (info level)
