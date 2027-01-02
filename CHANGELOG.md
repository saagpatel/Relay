# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- The server can tell clients their outside address over UDP, in the standard STUN format. Off unless `RELAY_STUN_ADDR` is set.
- A new setting, "Try direct connections between homes" (off by default, IPv4 only). When both sides turn it on, each tells the other its outside address, sealed, and both send to each other so that their routers let the connection in. It needs a server that tells clients their outside address. Tested with pretend routers in memory, not yet between two real homes.
- The server can take a client's address from `X-Forwarded-For`, only from the reverse proxies named in `RELAY_TRUSTED_PROXIES`. Off unless set.

### Changed

- When no folder is set, Relay asks where to save received files before it connects, and keeps the answer as the default in Settings. Before, they went to `/tmp/relay-received`, a folder that the system empties by itself.
- A sender can no longer offer a file or folder named `.relay-unfinished`. Relay needs that name for itself later.
- Protocol 3.0.1: a receiver tells a 3.0.1 sender which version it has, in an answer that can grow. Copies of 3.0.0 and 3.0.1 work with each other as before.
- Folders of small files no longer wait a round trip per file: up to 32 files are sent before the first is confirmed. After a file of 64 MiB or more the sender waits, because the other side may need long to save it. Works with 3.0.0 on the other side.
- Through the relay, small messages leave at once. TCP held the second one of every small file back for about 40 ms.
- Light theme: every screen and the speed graph use theme colors instead of fixed ones, all text reaches 4.5 to 1 in both themes, keyboard focus is visible, and the spinner and waiting dot stop under reduced motion. Padding and margin utilities now apply (an unlayered reset had been cancelling them).
- Keyboard and screen reader: each new screen, an incoming offer included, takes the focus to its title; word suggestions work with the arrow keys and Enter; the progress bar has a name and a value. Escape on an offer declines it, so the sender is told.
- The speed graph shows its numbers in full, chosen files no longer claim "0 B", and a typed dash does not stay in the number field.

### Fixed

- Files can be received onto a USB stick or disk in exFAT or FAT format, on macOS and Linux. Before, every file was deleted again after it had fully arrived, because Relay gave it its name in a way these formats do not know.
- A transfer no longer fails after about half a minute when the first message of the other side arrives before the word that they joined.
- When the sender cancels, the receiver is told so. It used to see a lost connection, and on a slow line it still can. A receiver that cancels while the last file is being saved still gets that file.
- A file that arrives damaged, or is not the size that was offered, is named to both people. The transfer still stops there.
- A transfer no longer waits forever on a silent network. A sender stops with a named error after 30 seconds without a sign of life (later while a person decides, or while sent data may still be on its way), a receiver after 5 minutes. A receiver that stops on an error tells the sender why, also in the middle of a big file. A file name that is already taken is reported before any data is sent.
- On a slow link the sender could close before its last message had arrived, and the receiver then reported an error although it had every file. The sender now waits for the receiver to close, and the receiver is done once every offered file is verified and saved.
- A direct connection no longer breaks while a person takes more than 30 seconds to accept.

### Security

- A received file gets its real name only if the partial file is still the very one that was checked. Another program that replaced it in that moment could have had its contents published as verified.
- QUIC key exchange is now hybrid post-quantum: the TLS 1.3 provider moved from ring to aws-lc-rs, which offers X25519MLKEM768 first and falls back to X25519 for older peers. Relay mode and SPAKE2 are unchanged and still classical.
- The status bar and log now say which lock secured a connection ("Direct, post-quantum lock", "Direct, older lock" or "Relayed, older lock"), recorded from the completed key exchange on each end. A new setting, "Require post-quantum lock" (off by default), offers and accepts the hybrid group only and refuses an older peer and the relay.
- QUIC certificate pinning: each peer pins the other's self-signed certificate to the fingerprint confirmed under the SPAKE2 key (mutual TLS with real signature checks). The sender no longer hands the transfer to whichever QUIC client connects first, and the receiver refuses impostor servers.
- Nameplate/password split: the server allocates a short room number (the nameplate) and the code's words are generated on the sender and never sent to the server. A malicious signaling server can no longer impersonate peers. Codes now look like `4-guitar-tiger` with a 1-5 digit number. Senders must use the new `/ws` allocation route, so update the server and clients together.
- Protocol 3.0.0: every peer message is sealed under per-direction HKDF keys with a counter nonce, and key confirmation is bound to role and direction. An on-path attacker without the code could previously forge a "verified" zero-length transfer, fake delivery confirmations, and pass key confirmation by reflection. 2.x clients and servers are refused. Formal model in `formal/`.

- Initial release
