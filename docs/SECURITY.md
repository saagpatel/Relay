# Security Model

## Overview

Relay encrypts file contents between peers with AES-256-GCM using keys derived through SPAKE2. Since protocol 3.0.0 every peer message (offer, accept, chunks, checksums, acknowledgements) is sealed and authenticated, on the direct QUIC path and through the relay alike. A signaling server that only forwards traffic sees peer network addresses, transfer timing and frame sizes, but not file names, paths, checksums or contents. The server never learns the words of the transfer code (see below), so even a malicious server can only impersonate a peer by guessing them online.

## Key exchange and peer authentication

A transfer code looks like `4-guitar-tiger`. The leading number is the nameplate: the server allocates it to the sender (`/ws`) and the receiver joins `/ws/{nameplate}`. The two words are chosen locally and never sent to the server; the whole code string is the SPAKE2 password. The server, network observers of `ws://` signaling and server logs therefore learn only the nameplate. Anyone who joins a nameplate without the words gets one online guess (1 in 65,536) per session, and a wrong guess fails key confirmation, which both peers report. Anyone who is told the whole code can take the receiver's place, so share it only with the intended recipient.

After SPAKE2, HKDF-SHA256 splits the shared secret into one key per direction and a chunk key (`crypto/session_keys.rs`). Each peer then sends its QUIC certificate fingerprint sealed with its own direction key and its role as associated data. Opening the peer's message is explicit key confirmation: it proves the peer derived the same key in the opposite role, and a reflected or forged message fails.

QUIC uses self-signed peer certificates, pinned in both directions to the fingerprints exchanged during key confirmation (`network/quic.rs`). The receiver, as QUIC client, accepts only the sender's certificate. The sender, as QUIC server, requires a client certificate and accepts only the receiver's, so a stranger who connects first is refused rather than served. Handshake signatures are verified, so a copy of a certificate is useless without its private key. Before pinning, the sender accepts no QUIC connection at all. Integrity of the transfer itself does not depend on this, because it comes from the sealed peer channel (`network/secure.rs`): every frame is opened with the direction key and a per-direction counter nonce, so an on-path attacker who does not know the code cannot forge, replay, reorder or reflect frames, and every frame a peer acts on is the next one its peer sent. Dropping frames is detected as silence: a side that hears nothing for too long stops with an error and keeps no half file. A sender gives up after 30 seconds, and later while a person has not answered or sent data may still be on its way to the receiver's disk. A receiver gives up after 5 minutes, because a sender is also silent while its own disk is. The final `TransferComplete` carries no news. The sender has succeeded once the receiver has confirmed every file, and the receiver once it has verified and saved every offered file, so withholding that message changes neither result. A party that knows the whole code can run its own SPAKE2 exchanges and act as a man in the middle; the signaling server and `ws://` observers see only the nameplate and cannot.

QUIC's TLS 1.3 handshake runs on the aws-lc-rs provider and offers the hybrid X25519MLKEM768 key exchange first (classical X25519 combined with ML-KEM-768), so a direct-path session recorded today stays sealed unless both are broken. A peer built before this change negotiates plain X25519 instead. This post-quantum layer covers the direct QUIC path only. SPAKE2 is classical, and relay mode carries frames over the signaling WebSocket without QUIC, so a relayed transfer that is recorded now rests on SPAKE2 alone until a post-quantum PAKE is available.

Relay records which key exchange completed each direct connection, on both ends, by wrapping the key-exchange groups and quinn's crypto sessions (`network/lock.rs`), because quinn does not report it. The record is part of the connection, so a refused, late or overlapping handshake cannot change what another connection says. A sender takes incoming handshakes one after another. One that stalls holds up those behind it for up to 30 seconds, so someone who reaches the port can keep the right peer from connecting directly; after 10 seconds the transfer then falls back to the relay (or stops, with the setting below on). The status line, during a transfer and after a finished one, and the log then say one of three things: "Direct, post-quantum lock" (X25519MLKEM768 completed), "Direct, older lock" (anything else completed, usually X25519 with a peer built before the hybrid group) or "Relayed, older lock". The screen claims the post-quantum lock only when the record says so; a missing or unknown record reads as the older lock. By default Relay connects the older way when the other copy cannot do better, and says so.

The setting "Require post-quantum lock" (off by default) makes Relay offer and accept the hybrid group only. Every start of a transfer looks for it by itself; when that cannot be done, the lock is required. A peer without it fails the handshake instead of falling back to X25519, and Relay never falls back to the relay either, because the relay path is classical: the transfer stops before anything is sent and the screen says why. Both ends can set it. If only one end sets it, that end refuses an older peer. The refusal reads the same whether the other copy is older, this network blocks direct connections or the other side left: Relay cannot tell which. The other end, if it has no rule of its own, stops too: a sender waits for a direct connection that never comes, and a receiver asks for the relay and is told that the other side left. Neither transfers anything over the relay. Released copies waiting for the relay are told to stop by the signaling server, so they depend on the server being updated too.

What this does not cover: SPAKE2 pairing and the relay path stay classical, and the QUIC handshake signatures and the self-signed certificates are classical too, so this protects recorded traffic from being decrypted later, not a live attacker who can break classical signatures. A network that blocks direct connections therefore also removes the new lock. This design has not been reviewed by an outside cryptographer.

The ProVerif models in `formal/` check these properties; see `formal/README.md` for what is proved and under which abstractions.

## File encryption and integrity

- File chunks use AES-256-GCM with nonces derived from the file and chunk indices. Those indices are also authenticated as associated data.
- Files are split into 256 KiB plaintext chunks.
- Each file has a SHA-256 checksum that the receiver checks before finalizing it.
- Peers refuse frames larger than 4 MiB before buffering them, and the server refuses peer messages larger than one frame. Transfer offers are also bounded by file-count and metadata limits.

These mechanisms provide confidentiality and tamper detection for chunk payloads and transfer metadata when the peers have established the intended shared key. Relay mode still exposes timing and frame sizes.

## Destination handling

The receiver writes incoming files to the selected save directory. When no directory is configured, the UI asks for one before it connects. The receiver validates offered paths and uses temporary partial files before making verified outputs available. Existing destination files must not be truncated or removed by a failed or cancelled transfer. On exFAT and FAT disks, which have no hard links, an empty file claims the name just before the rename; another program that replaces that empty file in the same instant would lose its file.

## Known limitations

- Post-quantum key exchange protects the direct QUIC path only; relay mode and the SPAKE2 step remain classical.
- With "Require post-quantum lock" on, a network that blocks direct connections stops the transfer instead of relaying it, and an older copy cannot connect at all.
- There is no certificate authority: certificates are pinned to fingerprints confirmed under the SPAKE2 key, so peer authentication still rests entirely on the transfer code.
- Anyone told the whole code can join in the receiver's place; share it only through a channel you trust.
- With "Try direct connections between homes" on (off by default), the client asks the signaling server's host over UDP for its outside IPv4 address and port, and tells them to the other side, sealed with its direction key. The other side is a person with the code. It can name any IPv4 address on the internet, with a port from 1024 up, and this computer then sends it a few QUIC packets for at most ten seconds. The answer to the question is plain UDP: the server, or anybody on the way who changes it, decides which address each side tells the other. Addresses inside a home are not used. This home's own outside address is not used either, but only if the answer was true. The address that is used without the setting is always tried as well. The certificates are pinned as always.
- The signaling server sees participant IP addresses and nameplates. Relay mode also exposes timing and message sizes.
- Two words give 65,536 possible passwords per nameplate. That is safe only because guessing is online: one attempt per session, visible to the peers.
- Protocol 3.0.0 peers and servers refuse 2.x; clients and self-hosted servers must be upgraded together.
- The server's `/health` endpoint is not an authentication or authorization boundary.

## Reporting a Vulnerability

Please use the repository's GitHub security reporting channel if available. Avoid posting exploitable details in a public issue before a fix is available.
