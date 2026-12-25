use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use quinn::{Connection, Endpoint, Incoming, ServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, NamedGroup, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, Mutex};
use tokio::task::AbortHandle;
use tracing::{info, warn};

use crate::error::{AppError, AppResult};
use crate::network::lock::{self, negotiated_group, recording_provider, KeyLock, KxPolicy};

/// How many incoming handshakes one endpoint runs at once. When all places are
/// taken, a new one gets the place of the oldest: the right peer needs about one
/// round trip, so the oldest is the likeliest to be stalled. A flood pushes the
/// right peer out only if this many more arrive within that round trip.
pub const MAX_HANDSHAKES: usize = 32;

/// How long one incoming handshake may take. A peer that starts one and falls
/// silent would otherwise stay for quinn's idle limit, 30 seconds.
/// From here on a handshake needs one round trip (two after a hello retry) and
/// about 8 KB, post-quantum keys and padding included. QUIC repeats a lost
/// flight after one second, so a slow line that also loses one still fits.
pub const HANDSHAKE_LIMIT: Duration = Duration::from_secs(3);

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
    incoming: IncomingHandshakes,
}

/// The incoming handshakes of one endpoint, shared by all callers that wait in
/// `accept_peer`, so that none of them drops a connection meant for another.
struct IncomingHandshakes {
    /// The handshakes that run, oldest first.
    running: std::sync::Mutex<VecDeque<AbortHandle>>,
    callers: Arc<AtomicUsize>,
    done: mpsc::UnboundedSender<Connection>,
    /// Connections whose handshake and pin check succeeded.
    accepted: Mutex<mpsc::UnboundedReceiver<Connection>>,
    /// Set when a handshake failed because no key-exchange group was shared.
    /// That comes before the pin check, so it may have been anybody.
    no_shared_group: Arc<AtomicBool>,
}

impl IncomingHandshakes {
    fn new() -> Self {
        let (done, accepted) = mpsc::unbounded_channel();
        Self {
            running: Default::default(),
            callers: Arc::default(),
            done,
            accepted: Mutex::new(accepted),
            no_shared_group: Arc::default(),
        }
    }

    /// Finish this handshake beside the others.
    fn run(&self, incoming: Incoming) {
        let (callers, done) = (self.callers.clone(), self.done.clone());
        let no_shared_group = self.no_shared_group.clone();
        let handshake = tokio::spawn(async move {
            let remote = incoming.remote_address();
            match tokio::time::timeout(HANDSHAKE_LIMIT, incoming).await {
                // Dropping a connection nobody waits for closes it.
                Ok(Ok(conn)) if callers.load(Ordering::SeqCst) > 0 => drop(done.send(conn)),
                Ok(Ok(_)) => info!("closed QUIC connection from {remote}: nobody waits for it"),
                Ok(Err(e)) => {
                    // A network interruption says nothing about what the
                    // other side supports; only this error does.
                    if e.to_string().contains("NoKxGroupsInCommon") {
                        no_shared_group.store(true, Ordering::SeqCst);
                    }
                    warn!("rejected QUIC connection from {remote}: {e}");
                }
                Err(_) => warn!("gave up on a QUIC handshake from {remote}: too slow"),
            }
        });
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        running.retain(|handshake| !handshake.is_finished());
        if running.len() >= MAX_HANDSHAKES {
            if let Some(oldest) = running.pop_front() {
                oldest.abort();
            }
        }
        running.push_back(handshake.abort_handle());
    }
}

/// Counts one caller for as long as it waits.
struct Caller<'a>(&'a IncomingHandshakes);

impl<'a> Caller<'a> {
    fn new(handshakes: &'a IncomingHandshakes) -> Self {
        handshakes.callers.fetch_add(1, Ordering::SeqCst);
        Self(handshakes)
    }
}

impl Drop for Caller<'_> {
    /// The last one to leave closes what is left, so that no peer holds a
    /// connection that nobody here will use.
    fn drop(&mut self) {
        if self.0.callers.fetch_sub(1, Ordering::SeqCst) == 1 {
            if let Ok(mut accepted) = self.0.accepted.try_lock() {
                while accepted.try_recv().is_ok() {}
            }
        }
    }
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

        let server_config = ServerConfig::with_crypto(
            lock::server_config(server_crypto)
                .map_err(|e| AppError::Crypto(format!("QUIC server config: {e}")))?,
        );

        let addr: SocketAddr = format!("0.0.0.0:{port}")
            .parse()
            .map_err(|e| AppError::Network(format!("bad bind address: {e}")))?;
        let endpoint = Endpoint::server(server_config, addr)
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
            incoming: IncomingHandshakes::new(),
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
    /// pinning (an impostor or a stray client) or take too long are logged and
    /// skipped, and do not hold up the others; callers bound the wait with a
    /// timeout. Several callers may wait at once: each gets its own connection.
    pub async fn accept_peer(&self) -> AppResult<Connection> {
        self.accept_peer_with_lock().await.map(|(conn, _)| conn)
    }

    /// Like `accept_peer`, and says which lock secured the connection.
    pub async fn accept_peer_with_lock(&self) -> AppResult<(Connection, KeyLock)> {
        let (conn, group) = self.accept_peer_with_group().await?;
        Ok((conn, KeyLock::from_group(group)))
    }

    /// Like `accept_peer`, and names the key-exchange group that secured the
    /// connection. The record is part of the connection, so a rejected or
    /// overlapping handshake cannot be mistaken for this one.
    pub async fn accept_peer_with_group(&self) -> AppResult<(Connection, Option<NamedGroup>)> {
        let _caller = Caller::new(&self.incoming);
        let accepted = || async { self.incoming.accepted.lock().await.recv().await };
        loop {
            tokio::select! {
                incoming = self.endpoint.accept() => match incoming {
                    Some(incoming) => self.incoming.run(incoming),
                    None => return Err(AppError::Network("endpoint closed".into())),
                },
                Some(conn) = accepted() => {
                    let group = negotiated_group(&conn);
                    if self.lacks_required_lock(group) {
                        warn!(
                            "refused QUIC connection from {}: not a post-quantum lock",
                            conn.remote_address()
                        );
                        conn.close(1u32.into(), b"post-quantum lock required");
                        continue;
                    }
                    info!(
                        "accepted pinned QUIC connection from {} ({group:?})",
                        conn.remote_address()
                    );
                    return Ok((conn, group));
                }
            }
        }
    }

    /// True once someone without the post-quantum lock was turned away because
    /// this endpoint requires it. It may have been a stranger: for the log only.
    pub fn refused_older_lock(&self) -> bool {
        self.requires_post_quantum() && self.incoming.no_shared_group.load(Ordering::SeqCst)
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

        let client_config = quinn::ClientConfig::new(
            lock::client_config(client_crypto)
                .map_err(|e| AppError::Crypto(format!("QUIC client config: {e}")))?,
        );

        let conn = self
            .endpoint
            .connect_with(client_config, addr, "relay.local")
            .map_err(|e| AppError::Network(format!("connect: {e}")))?
            .await
            .map_err(|e| AppError::Network(format!("connection failed: {e}")))?;

        let group = negotiated_group(&conn);
        if self.lacks_required_lock(group) {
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

    /// A handshake that ends when its caller has gone, and one that ended but
    /// was not taken before the caller left: both connections are closed, so
    /// the peer does not go on believing in one that nobody here uses.
    #[tokio::test]
    async fn a_connection_nobody_waits_for_is_closed() {
        for leaves_first in [true, false] {
            let sender = QuicEndpoint::new(0).await.unwrap();
            let receiver = QuicEndpoint::new(0).await.unwrap();
            sender.pin_peer(receiver.cert_fingerprint()).unwrap();
            let port = sender.local_addr().unwrap().port();
            let addr = format!("127.0.0.1:{port}").parse().unwrap();

            let caller = (!leaves_first).then(|| Caller::new(&sender.incoming));
            let accepting = async {
                let incoming = sender.endpoint.accept().await.unwrap();
                sender.incoming.run(incoming);
                while caller.is_some() && sender.incoming.accepted.lock().await.is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                drop(caller);
            };
            let connecting = async {
                if let Ok(conn) = receiver.connect(addr, sender.cert_fingerprint()).await {
                    conn.closed().await;
                }
            };
            let both = async { tokio::join!(accepting, connecting) };
            let ended = tokio::time::timeout(Duration::from_secs(5), both).await;
            assert!(
                ended.is_ok(),
                "left open (caller left first: {leaves_first})"
            );
        }
    }

    /// A peer that sends its first packet and falls silent is given up on after
    /// `HANDSHAKE_LIMIT`, not after quinn's 30 seconds.
    #[tokio::test]
    async fn a_silent_handshake_ends_at_its_limit() {
        let sender = QuicEndpoint::new(0).await.unwrap();
        let client = QuicEndpoint::new(0).await.unwrap();
        // Catch a real first packet on its way to a dead end and send it on.
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dead_end = socket.local_addr().unwrap();
        let mut first = [0; 2048];
        let len = tokio::select! {
            _ = client.connect(dead_end, [0; 32]) => panic!("a dead end answered"),
            got = socket.recv_from(&mut first) => got.unwrap().0,
        };
        let port = sender.local_addr().unwrap().port();
        let addr = format!("127.0.0.1:{port}");
        socket.send_to(&first[..len], &addr).await.unwrap();

        sender.incoming.run(sender.endpoint.accept().await.unwrap());
        let handshake = sender.incoming.running.lock().unwrap()[0].clone();
        let ended = async {
            while !handshake.is_finished() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let ended = tokio::time::timeout(HANDSHAKE_LIMIT + Duration::from_secs(2), ended).await;
        assert!(ended.is_ok(), "still running");
    }
}
