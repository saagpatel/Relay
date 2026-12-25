# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- The server can tell clients their outside address over UDP, in the standard STUN format. Off unless `RELAY_STUN_ADDR` is set.
- A new setting, "Try direct connections between homes" (off by default, IPv4 only). When both sides turn it on, each tells the other its outside address, sealed, and both send to each other so that their routers let the connection in. It needs a server that tells clients their outside address. Tested with pretend routers in memory, not yet between two real homes.
- The server can take a client's address from `X-Forwarded-For`, only from the reverse proxies named in `RELAY_TRUSTED_PROXIES`. Off unless set.

### Security

- QUIC key exchange is now hybrid post-quantum: the TLS 1.3 provider moved from ring to aws-lc-rs, which offers X25519MLKEM768 first and falls back to X25519 for older peers. Relay mode and SPAKE2 are unchanged and still classical.
- QUIC certificate pinning: each peer pins the other's self-signed certificate to the fingerprint confirmed under the SPAKE2 key (mutual TLS with real signature checks). The sender no longer hands the transfer to whichever QUIC client connects first, and the receiver refuses impostor servers.
- Nameplate/password split: the server allocates a short room number (the nameplate) and the code's words are generated on the sender and never sent to the server. A malicious signaling server can no longer impersonate peers. Codes now look like `4-guitar-tiger` with a 1-5 digit number. Senders must use the new `/ws` allocation route, so update the server and clients together.
- Protocol 3.0.0: every peer message is sealed under per-direction HKDF keys with a counter nonce, and key confirmation is bound to role and direction. An on-path attacker without the code could previously forge a "verified" zero-length transfer, fake delivery confirmations, and pass key confirmation by reflection. 2.x clients and servers are refused. Formal model in `formal/`.

- Initial release
