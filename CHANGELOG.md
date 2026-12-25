# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- The server can tell clients their outside address over UDP, in the standard STUN format. Off unless `RELAY_STUN_ADDR` is set. No client uses it yet.
- The server can take a client's address from `X-Forwarded-For`, only from the reverse proxies named in `RELAY_TRUSTED_PROXIES`. Off unless set.

### Changed

- Through the relay, small messages leave at once. TCP held the second one of every small file back for about 40 ms.

### Fixed

- A direct connection no longer breaks while a person takes more than 30 seconds to accept.

### Security

- QUIC key exchange is now hybrid post-quantum: the TLS 1.3 provider moved from ring to aws-lc-rs, which offers X25519MLKEM768 first and falls back to X25519 for older peers. Relay mode and SPAKE2 are unchanged and still classical.
- The status bar and log now say which lock secured a connection ("Direct, post-quantum lock", "Direct, older lock" or "Relayed, older lock"), recorded from the completed key exchange on each end. A new setting, "Require post-quantum lock" (off by default), offers and accepts the hybrid group only and refuses an older peer and the relay.
- QUIC certificate pinning: each peer pins the other's self-signed certificate to the fingerprint confirmed under the SPAKE2 key (mutual TLS with real signature checks). The sender no longer hands the transfer to whichever QUIC client connects first, and the receiver refuses impostor servers.
- Nameplate/password split: the server allocates a short room number (the nameplate) and the code's words are generated on the sender and never sent to the server. A malicious signaling server can no longer impersonate peers. Codes now look like `4-guitar-tiger` with a 1-5 digit number. Senders must use the new `/ws` allocation route, so update the server and clients together.
- Protocol 3.0.0: every peer message is sealed under per-direction HKDF keys with a counter nonce, and key confirmation is bound to role and direction. An on-path attacker without the code could previously forge a "verified" zero-length transfer, fake delivery confirmations, and pass key confirmation by reflection. 2.x clients and servers are refused. Formal model in `formal/`.

- Initial release

### Changed

- Light theme: every screen and the speed graph use theme colors instead of fixed ones, all text reaches 4.5 to 1 in both themes, keyboard focus is visible, and the spinner and waiting dot stop under reduced motion. Padding and margin utilities now apply (an unlayered reset had been cancelling them).
- Keyboard and screen reader: each new screen, an incoming offer included, takes the focus to its title; word suggestions work with the arrow keys and Enter; the progress bar has a name and a value. Escape on an offer declines it, so the sender is told.
- The speed graph shows its numbers in full, chosen files no longer claim "0 B", and a typed dash does not stay in the number field.
