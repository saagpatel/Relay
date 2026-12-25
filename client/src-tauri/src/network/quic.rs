use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use quinn::{Connection, Endpoint, ServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, NamedGroup, SignatureScheme};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::error::{AppError, AppResult};
use crate::network::lock::{recording_provider, KeyLock, KxPolicy, KxRecorder};

/// How many incoming handshakes one endpoint takes in its lifetime. The real
/// peer needs one. A stranger who reaches the port can start handshakes that
/// fail the pin, and each leaves a little memory behind (see
/// `recording_provider`), so past this many the endpoint refuses them all. The
/// right peer is then refused too and goes to the relay, with the older lock.
/// Only addresses that answered a retry count, so forged ones cannot do this
/// unless the sender can read the replies: someone on the network path can take
/// the token from a retry.
pub const MAX_INCOMING_HANDSHAKES: u64 = 32;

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
    /// Set when a peer was turned away for lacking the post-quantum lock.
    refused_older_lock: Arc<AtomicBool>,
    /// Incoming connections seen so far (see `MAX_INCOMING_HANDSHAKES`).
    incoming_seen: AtomicU64,
}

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
        // quinn needs a config to listen with. Every handshake gets its own in
        // `accept_peer_with_group`, so this one's record is never read.
        let (listen_config, _) = server_config(&cert_der, &key_der, &expected_client, policy)?;

        let addr: SocketAddr = format!("0.0.0.0:{port}")
            .parse()
            .map_err(|e| AppError::Network(format!("bad bind address: {e}")))?;
        let endpoint = Endpoint::server(listen_config, addr)
            .map_err(|e| AppError::Network(format!("failed to bind QUIC endpoint: {e}")))?;

        info!(
            "QUIC endpoint listening on {}",
            endpoint
                .local_addr()
                .map_err(|e| AppError::Network(e.to_string()))?
        );

        Ok(Self {
            endpoint,
            cert_der,
            key_der,
            cert_fingerprint,
            expected_client,
            policy,
            refused_older_lock: Arc::new(AtomicBool::new(false)),
            incoming_seen: AtomicU64::new(0),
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

    /// Like `accept_peer`, and names the key-exchange group that secured the
    /// connection. Each handshake has its own record, so a rejected or
    /// overlapping one cannot be mistaken for this one.
    pub async fn accept_peer_with_group(&self) -> AppResult<(Connection, Option<NamedGroup>)> {
        loop {
            let incoming = self
                .endpoint
                .accept()
                .await
                .ok_or_else(|| AppError::Network("endpoint closed".into()))?;
            let remote = incoming.remote_address();
            // A forged address never answers this, so it costs nothing here.
            if !incoming.remote_address_validated() {
                incoming.retry().ok();
                continue;
            }
            // Counted before anything is made for this handshake.
            let seen = self.incoming_seen.fetch_add(1, Ordering::SeqCst);
            if seen >= MAX_INCOMING_HANDSHAKES {
                if seen == MAX_INCOMING_HANDSHAKES {
                    warn!("too many incoming QUIC handshakes; refusing any more");
                }
                incoming.refuse();
                continue;
            }
            let (config, record) = server_config(
                &self.cert_der,
                &self.key_der,
                &self.expected_client,
                self.policy,
            )?;
            let accepted = match incoming.accept_with(Arc::new(config)) {
                Ok(connecting) => connecting.await,
                Err(e) => Err(e),
            };
            match accepted {
                Ok(conn) => {
                    let group = record.group();
                    if self.policy.requires_post_quantum()
                        && KeyLock::from_group(group) != KeyLock::PostQuantum
                    {
                        warn!("refused QUIC connection from {remote}: not a post-quantum lock");
                        self.refused_older_lock.store(true, Ordering::SeqCst);
                        conn.close(1u32.into(), b"post-quantum lock required");
                        continue;
                    }
                    info!(
                        "accepted pinned QUIC connection from {} ({group:?})",
                        conn.remote_address()
                    );
                    return Ok((conn, group));
                }
                Err(e) => {
                    // Only a handshake that failed because no key-exchange group
                    // was shared counts as turning away an older peer; a network
                    // interruption says nothing about what the peer supports.
                    if self.policy.requires_post_quantum()
                        && record.group().is_none()
                        && e.to_string().contains("NoKxGroupsInCommon")
                    {
                        self.refused_older_lock.store(true, Ordering::SeqCst);
                    }
                    warn!("rejected QUIC connection from {remote}: {e}");
                }
            }
        }
    }

    /// True once a peer has been turned away for lacking the post-quantum
    /// lock (only meaningful when the endpoint requires it).
    pub fn refused_older_lock(&self) -> bool {
        self.refused_older_lock.load(Ordering::SeqCst)
    }

    /// Whether this endpoint refuses anything but the post-quantum lock.
    pub fn requires_post_quantum(&self) -> bool {
        self.policy.requires_post_quantum()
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
    /// connection, from a record that belongs to this handshake alone.
    pub async fn connect_with_group(
        &self,
        addr: SocketAddr,
        peer_fingerprint: [u8; 32],
    ) -> AppResult<(Connection, Option<NamedGroup>)> {
        let (provider, record) = recording_provider(self.policy);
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

        let client_config = quinn::ClientConfig::new(Arc::new(
            quinn::crypto::rustls::QuicClientConfig::try_from(client_crypto)
                .map_err(|e| AppError::Crypto(format!("QUIC client config: {e}")))?,
        ));

        let conn = self
            .endpoint
            .connect_with(client_config, addr, "relay.local")
            .map_err(|e| AppError::Network(format!("connect: {e}")))?
            .await
            .map_err(|e| AppError::Network(format!("connection failed: {e}")))?;

        let group = record.group();
        if self.policy.requires_post_quantum() && KeyLock::from_group(group) != KeyLock::PostQuantum
        {
            conn.close(1u32.into(), b"post-quantum lock required");
            return Err(AppError::PostQuantumRequired);
        }
        info!("connected to pinned peer at {addr} ({group:?})");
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

/// A server config for one handshake, and the record of its key exchange.
fn server_config(
    cert: &CertificateDer<'static>,
    key: &PrivatePkcs8KeyDer<'static>,
    expected_client: &Arc<RwLock<Option<[u8; 32]>>>,
    policy: KxPolicy,
) -> AppResult<(ServerConfig, KxRecorder)> {
    let (provider, record) = recording_provider(policy);
    let crypto = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| AppError::Crypto(format!("server TLS versions: {e}")))?
        .with_client_cert_verifier(Arc::new(PinnedClientVerifier {
            expected: expected_client.clone(),
            algorithms: algorithms(),
        }))
        .with_single_cert(vec![cert.clone()], key.clone_key().into())
        .map_err(|e| AppError::Crypto(format!("server TLS config: {e}")))?;
    let config = ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto)
            .map_err(|e| AppError::Crypto(format!("QUIC server config: {e}")))?,
    ));
    Ok((config, record))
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
