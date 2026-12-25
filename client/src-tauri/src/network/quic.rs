use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use quinn::{Connection, Endpoint, ServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, NamedGroup, SignatureScheme};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::error::{AppError, AppResult};
use crate::network::homes::is_inside_a_home;
use crate::network::lock::{self, negotiated_group, recording_provider, KeyLock, KxPolicy};

/// SHA-256 of a DER certificate: what peers exchange during key confirmation.
pub fn fingerprint(cert: &CertificateDer<'_>) -> [u8; 32] {
    Sha256::digest(cert.as_ref()).into()
}

/// A QUIC endpoint that can both listen (accept) and connect.
///
/// Each endpoint has a fresh self-signed certificate. Peers learn each
/// other's certificate fingerprint through the key-confirmation step
/// (`SignalingClient::exchange_cert_fingerprint`), which is authenticated by
/// the SPAKE2 key, and then pin it: the receiver (QUIC client) accepts only
/// the sender's certificate, and the sender (QUIC server) requires a client
/// certificate and accepts only the receiver's. Handshake signatures are
/// verified, so presenting a copy of a certificate without its key fails.
pub struct QuicEndpoint {
    endpoint: Endpoint,
    cert_der: CertificateDer<'static>,
    key_der: PrivatePkcs8KeyDer<'static>,
    cert_fingerprint: [u8; 32],
    /// The client fingerprint the server side accepts; None rejects everyone.
    expected_client: Arc<RwLock<Option<[u8; 32]>>>,
    /// Which key-exchange groups this endpoint offers and accepts.
    policy: KxPolicy,
    /// Set when a handshake failed because no key-exchange group was shared.
    /// That comes before the pin check, so it may have been anybody.
    no_shared_group: AtomicBool,
}

/// For the log: why a connection failed, without the words that the other side gave for it.
pub(crate) fn kind(error: &quinn::ConnectionError) -> String {
    use quinn::ConnectionError::*;
    match error {
        VersionMismatch => "no common QUIC version".into(),
        TransportError(e) => format!("transport error {}", u64::from(e.code)),
        ConnectionClosed(close) => format!("closed with code {}", u64::from(close.error_code)),
        ApplicationClosed(close) => format!("closed by the app with code {}", close.error_code),
        Reset => "reset".into(),
        TimedOut => "timed out".into(),
        LocallyClosed => "closed here".into(),
        CidsExhausted => "no connection ids left".into(),
    }
}

/// How long one handshake may take that comes from where only the way between homes lets it in.
/// QUIC sends a lost first packet again after one second, as RFC 9002 has it for an unknown round
/// trip (three times 333 ms). That leaves half a second for the round trip and the computing.
const STRANGER_LIMIT: Duration = Duration::from_millis(1500);

impl QuicEndpoint {
    /// Create a new QUIC endpoint bound to `0.0.0.0:{port}`.
    /// Use port 0 for OS-assigned. It rejects every incoming connection until
    /// `pin_peer` names the client certificate to accept.
    pub async fn new(port: u16) -> AppResult<Self> {
        Self::with_policy(port, KxPolicy::Preferred).await
    }

    /// Like `new`. With `require_post_quantum` the endpoint offers and accepts
    /// only the hybrid X25519MLKEM768 key exchange, so a peer that cannot use
    /// it fails the handshake instead of connecting the older way.
    pub async fn new_with(port: u16, require_post_quantum: bool) -> AppResult<Self> {
        Self::with_policy(port, KxPolicy::require_post_quantum(require_post_quantum)).await
    }

    /// Like `new`, with an explicit key-exchange policy.
    pub async fn with_policy(port: u16, policy: KxPolicy) -> AppResult<Self> {
        let addr = SocketAddr::from(([0, 0, 0, 0], port));
        Self::open(policy, |config| Endpoint::server(config, addr))
    }

    /// An endpoint on a socket that was in use before.
    pub fn on_socket(socket: std::net::UdpSocket, policy: KxPolicy) -> AppResult<Self> {
        Self::open(policy, |config| {
            let runtime = Arc::new(quinn::TokioRuntime);
            Endpoint::new(Default::default(), Some(config), socket, runtime)
        })
    }

    /// An endpoint on a pretend network.
    #[cfg(test)]
    pub(crate) fn on_pretend_socket(
        socket: Arc<dyn quinn::AsyncUdpSocket>,
        policy: KxPolicy,
    ) -> AppResult<Self> {
        Self::open(policy, |config| {
            let runtime = Arc::new(quinn::TokioRuntime);
            Endpoint::new_with_abstract_socket(Default::default(), Some(config), socket, runtime)
        })
    }

    fn open(
        policy: KxPolicy,
        bind: impl FnOnce(ServerConfig) -> std::io::Result<Endpoint>,
    ) -> AppResult<Self> {
        let subject_alt_names = vec!["relay.local".to_string()];
        let cert_params = rcgen::CertificateParams::new(subject_alt_names)
            .map_err(|e| AppError::Crypto(format!("cert params: {e}")))?;
        let key_pair =
            rcgen::KeyPair::generate().map_err(|e| AppError::Crypto(format!("keygen: {e}")))?;
        let cert = cert_params
            .self_signed(&key_pair)
            .map_err(|e| AppError::Crypto(format!("self-sign: {e}")))?;

        let cert_der = CertificateDer::from(cert.der().to_vec());
        let key_der = PrivatePkcs8KeyDer::from(key_pair.serialize_der());
        let cert_fingerprint = fingerprint(&cert_der);

        let expected_client = Arc::new(RwLock::new(None));
        let provider = Arc::new(recording_provider(policy));
        let server_crypto = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| AppError::Crypto(format!("server TLS versions: {e}")))?
            .with_client_cert_verifier(Arc::new(PinnedClientVerifier {
                expected: expected_client.clone(),
                algorithms: algorithms(),
            }))
            .with_single_cert(vec![cert_der.clone()], key_der.clone_key().into())
            .map_err(|e| AppError::Crypto(format!("server TLS config: {e}")))?;

        let mut server_config = ServerConfig::with_crypto(
            lock::server_config(server_crypto)
                .map_err(|e| AppError::Crypto(format!("QUIC server config: {e}")))?,
        );
        server_config.transport_config(keep_alive());

        let endpoint = bind(server_config)
            .map_err(|e| AppError::Network(format!("failed to bind QUIC endpoint: {e}")))?;

        let port = endpoint
            .local_addr()
            .map_err(|e| AppError::Network(e.to_string()))?
            .port();
        info!("QUIC endpoint listening on port {port}");

        Ok(Self {
            endpoint,
            cert_der,
            key_der,
            cert_fingerprint,
            expected_client,
            policy,
            no_shared_group: AtomicBool::new(false),
        })
    }

    /// Accept connections only from the client whose certificate has this
    /// fingerprint (the peer's, from key confirmation).
    pub fn pin_peer(&self, peer_fingerprint: [u8; 32]) -> AppResult<()> {
        let mut expected = self
            .expected_client
            .write()
            .map_err(|_| AppError::Crypto("pinned fingerprint lock poisoned".into()))?;
        *expected = Some(peer_fingerprint);
        Ok(())
    }

    /// Accept the next connection from the pinned peer. Handshakes that fail
    /// pinning (an impostor or a stray client) are logged and skipped; callers
    /// bound the wait with a timeout.
    pub async fn accept_peer(&self) -> AppResult<Connection> {
        self.accept_peer_with_lock().await.map(|(conn, _)| conn)
    }

    /// Like `accept_peer`, and says which lock secured the connection.
    pub async fn accept_peer_with_lock(&self) -> AppResult<(Connection, KeyLock)> {
        let (conn, group) = self.accept_peer_with_group().await?;
        Ok((conn, KeyLock::from_group(group)))
    }

    /// Like `accept_peer_with_lock`, for a peer in another home. This home's
    /// router lets the peer's packets in only once something was sent to it. So
    /// this side connects to the peer as well. The peer never accepts that
    /// connection: only its packets matter, and that they open the router.
    ///
    /// The pinned peer counts for both directions, so `pin_peer` comes before this.
    ///
    /// The caller checks `peer` first, because packets go there whoever that is. It also limits
    /// the time: this goes on until the peer comes or the future is dropped.
    ///
    /// `peer` may be a lie, and then the router is open for a stranger. Handshakes are taken one
    /// after another, or both sides could keep different connections. So one that stalls must not
    /// take the time of the right one: one from the internet has a limit, and after one that failed
    /// none from there gets another. That may be the peer's own address: somebody on the way can
    /// stall there as well. From inside a home everything is as without all this.
    pub async fn accept_peer_behind_router(
        &self,
        peer: SocketAddr,
    ) -> AppResult<(Connection, KeyLock)> {
        let pinned = self.expected_client.read().ok().and_then(|pin| *pin);
        let pinned = pinned.ok_or_else(|| AppError::Crypto("no peer is pinned".into()))?;
        let open_router = async {
            info!("sending to the peer to open the router; a failed connection here is expected");
            self.connect(peer, pinned).await.ok();
            std::future::pending().await
        };
        let is_stranger = |from: IpAddr| !is_inside_a_home(from);
        let (conn, group) = tokio::select! {
            accepted = self.accept_peer_among(is_stranger) => accepted?,
            never = open_router => never,
        };
        Ok((conn, KeyLock::from_group(group)))
    }

    /// Like `accept_peer`, and names the key-exchange group that secured the
    /// connection. The record is part of the connection, so a rejected or
    /// overlapping handshake cannot be mistaken for this one.
    pub async fn accept_peer_with_group(&self) -> AppResult<(Connection, Option<NamedGroup>)> {
        self.accept_peer_among(|_| false).await
    }

    async fn accept_peer_among(
        &self,
        is_stranger: impl Fn(IpAddr) -> bool,
    ) -> AppResult<(Connection, Option<NamedGroup>)> {
        let mut no_more_strangers = false;
        loop {
            let incoming = self
                .endpoint
                .accept()
                .await
                .ok_or_else(|| AppError::Network("endpoint closed".into()))?;
            let stranger = is_stranger(incoming.remote_address().ip());
            if stranger && no_more_strangers {
                incoming.ignore();
                continue;
            }
            let done = if stranger {
                let done = tokio::time::timeout(STRANGER_LIMIT, incoming).await;
                done.unwrap_or(Err(quinn::ConnectionError::TimedOut))
            } else {
                incoming.await
            };
            match done {
                Ok(conn) => {
                    let group = negotiated_group(&conn);
                    if self.lacks_required_lock(group) {
                        warn!("refused QUIC connection: not a post-quantum lock");
                        conn.close(1u32.into(), b"post-quantum lock required");
                        continue;
                    }
                    info!("accepted pinned QUIC connection ({group:?})");
                    return Ok((conn, group));
                }
                Err(e) => {
                    no_more_strangers |= stranger;
                    // A network interruption says nothing about what the
                    // other side supports; only this error does.
                    if e.to_string().contains("NoKxGroupsInCommon") {
                        self.no_shared_group.store(true, Ordering::SeqCst);
                    }
                    warn!("rejected QUIC connection: {}", kind(&e));
                }
            }
        }
    }

    /// True once someone without the post-quantum lock was turned away because
    /// this endpoint requires it. It may have been a stranger: for the log only.
    pub fn refused_older_lock(&self) -> bool {
        self.requires_post_quantum() && self.no_shared_group.load(Ordering::SeqCst)
    }

    /// Whether this endpoint refuses anything but the post-quantum lock.
    pub fn requires_post_quantum(&self) -> bool {
        self.policy.requires_post_quantum()
    }

    /// The group list already rules this out; the record is checked all the same.
    fn lacks_required_lock(&self, group: Option<NamedGroup>) -> bool {
        self.requires_post_quantum() && KeyLock::from_group(group) != KeyLock::PostQuantum
    }

    /// Connect to the peer at `addr`, accepting only a server certificate with
    /// `peer_fingerprint` and presenting our own certificate for the peer to pin.
    pub async fn connect(
        &self,
        addr: SocketAddr,
        peer_fingerprint: [u8; 32],
    ) -> AppResult<Connection> {
        self.connect_with_lock(addr, peer_fingerprint)
            .await
            .map(|(conn, _)| conn)
    }

    /// Like `connect`, and says which lock secured the connection.
    pub async fn connect_with_lock(
        &self,
        addr: SocketAddr,
        peer_fingerprint: [u8; 32],
    ) -> AppResult<(Connection, KeyLock)> {
        let (conn, group) = self.connect_with_group(addr, peer_fingerprint).await?;
        Ok((conn, KeyLock::from_group(group)))
    }

    /// Like `connect`, and names the key-exchange group that secured the
    /// connection, from the record in that connection alone.
    pub async fn connect_with_group(
        &self,
        addr: SocketAddr,
        peer_fingerprint: [u8; 32],
    ) -> AppResult<(Connection, Option<NamedGroup>)> {
        let provider = Arc::new(recording_provider(self.policy));
        let client_crypto = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| AppError::Crypto(format!("client TLS versions: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedServerVerifier {
                expected: peer_fingerprint,
                algorithms: algorithms(),
            }))
            .with_client_auth_cert(
                vec![self.cert_der.clone()],
                PrivateKeyDer::Pkcs8(self.key_der.clone_key()),
            )
            .map_err(|e| AppError::Crypto(format!("client TLS config: {e}")))?;

        let mut client_config = quinn::ClientConfig::new(
            lock::client_config(client_crypto)
                .map_err(|e| AppError::Crypto(format!("QUIC client config: {e}")))?,
        );
        client_config.transport_config(keep_alive());

        let conn = self
            .endpoint
            .connect_with(client_config, addr, "relay.local")
            .map_err(|e| match e {
                // The library's own text has the address in it.
                quinn::ConnectError::InvalidRemoteAddress(_) => {
                    AppError::Network("connect: this address cannot be used".into())
                }
                e => AppError::Network(format!("connect: {e}")),
            })?
            .await
            .map_err(|e| {
                warn!("QUIC connection failed: {}", kind(&e));
                AppError::Network(format!("connection failed: {e}"))
            })?;

        let group = negotiated_group(&conn);
        if self.lacks_required_lock(group) {
            conn.close(1u32.into(), b"post-quantum lock required");
            return Err(AppError::PostQuantumRequired);
        }
        info!("connected to pinned peer ({group:?})");
        Ok((conn, group))
    }

    /// Our certificate (public; its fingerprint is what peers pin).
    pub fn cert_der(&self) -> CertificateDer<'static> {
        self.cert_der.clone()
    }

    /// SHA-256 fingerprint of our certificate.
    pub fn cert_fingerprint(&self) -> [u8; 32] {
        self.cert_fingerprint
    }

    /// Local address the endpoint is bound to.
    pub fn local_addr(&self) -> AppResult<SocketAddr> {
        self.endpoint
            .local_addr()
            .map_err(|e| AppError::Network(e.to_string()))
    }
}

impl Drop for QuicEndpoint {
    fn drop(&mut self) {
        // Use wait_idle=false to avoid blocking in drop.
        // The connection should drain naturally via QUIC's protocol.
        self.endpoint.close(0u32.into(), b"done");
    }
}

/// QUIC drops a connection after 30 quiet seconds. A person may take longer to
/// press Accept, so an open connection sends a small packet now and then. The
/// limits on a silent transfer are in `network/secure.rs`.
fn keep_alive() -> Arc<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(std::time::Duration::from_secs(10)));
    Arc::new(transport)
}

/// The rustls provider behind every QUIC handshake, on both sides.
///
/// aws-lc-rs with `prefer-post-quantum` offers the hybrid X25519MLKEM768 key
/// exchange first (X25519 and ML-KEM-768 combined, so the session key holds
/// unless both break) and falls back to classical X25519 for a peer built
/// before this change. TLS 1.3 signs the whole handshake, so an attacker
/// cannot force that fallback between two current peers.
pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn algorithms() -> WebPkiSupportedAlgorithms {
    crypto_provider().signature_verification_algorithms
}

fn check_pin(cert: &CertificateDer<'_>, expected: Option<[u8; 32]>) -> Result<(), rustls::Error> {
    // Constant-time comparison is not needed: fingerprints are public.
    match expected {
        Some(fp) if fingerprint(cert) == fp => Ok(()),
        Some(_) => Err(rustls::Error::General(
            "peer certificate does not match the confirmed fingerprint".into(),
        )),
        None => Err(rustls::Error::General(
            "no peer fingerprint pinned yet".into(),
        )),
    }
}

/// Server side: the receiver's certificate, by fingerprint.
#[derive(Debug)]
struct PinnedClientVerifier {
    expected: Arc<RwLock<Option<[u8; 32]>>>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for PinnedClientVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let expected = *self
            .expected
            .read()
            .map_err(|_| rustls::Error::General("pinned fingerprint lock poisoned".into()))?;
        check_pin(end_entity, expected)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Client side: the sender's certificate, by fingerprint.
#[derive(Debug)]
struct PinnedServerVerifier {
    expected: [u8; 32],
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        check_pin(end_entity, Some(self.expected))?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_that_the_other_side_gives_is_not_logged() {
        let reason = quinn::ApplicationClose {
            error_code: 7u32.into(),
            reason: b"no room for 198.51.100.7".as_slice().into(),
        };
        let error = quinn::ConnectionError::ApplicationClosed(reason);
        assert!(error.to_string().contains("198.51.100.7"));
        assert_eq!(kind(&error), "closed by the app with code 7");
    }
}
