// QUIC key exchange is hybrid post-quantum (X25519MLKEM768) in both
// directions, with classical X25519 kept only as a fallback for older peers.
// Each test runs a peer that offers or accepts a single key-exchange group,
// so a handshake succeeds only if Relay's endpoint supports that group, and
// Relay's record of the completed group (the "lock") matches what was used.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use relay_lib::network::lock::{KeyLock, KxRecorder};
use relay_lib::network::quic::{crypto_provider, fingerprint, QuicEndpoint};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs::kx_group::{X25519, X25519MLKEM768};
use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, NamedGroup, SignatureScheme};

fn loopback(addr: SocketAddr) -> SocketAddr {
    format!("127.0.0.1:{}", addr.port()).parse().unwrap()
}

fn only(group: &'static dyn SupportedKxGroup) -> Arc<CryptoProvider> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = vec![group];
    Arc::new(provider)
}

fn self_signed() -> (CertificateDer<'static>, PrivatePkcs8KeyDer<'static>) {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["relay.local".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    (
        CertificateDer::from(cert.der().to_vec()),
        PrivatePkcs8KeyDer::from(key.serialize_der()),
    )
}

/// A plain QUIC server that accepts only `group` for key exchange.
fn server_with(group: &'static dyn SupportedKxGroup) -> (quinn::Endpoint, [u8; 32]) {
    let (cert, key) = self_signed();
    let fp = fingerprint(&cert);
    let tls = rustls::ServerConfig::builder_with_provider(only(group))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key.into())
        .unwrap();
    let config = quinn::ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap(),
    ));
    let endpoint = quinn::Endpoint::server(config, "0.0.0.0:0".parse().unwrap()).unwrap();
    (endpoint, fp)
}

/// Connect Relay's client to a server that accepts only `group`; the lock it
/// recorded, or None when the handshake failed.
async fn relay_client_connects_to_with(
    endpoint: &QuicEndpoint,
    group: &'static dyn SupportedKxGroup,
) -> Option<KeyLock> {
    let (server, server_fp) = server_with(group);
    let server_addr = loopback(server.local_addr().unwrap());
    let accept = tokio::spawn(async move {
        if let Some(incoming) = server.accept().await {
            let _ = incoming.await;
        }
    });
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        endpoint.connect_with_lock(server_addr, server_fp),
    )
    .await
    .expect("connect must not hang");
    accept.abort();
    result.ok().map(|(_, lock)| lock)
}

async fn relay_client_connects_to(group: &'static dyn SupportedKxGroup) -> Option<KeyLock> {
    let endpoint = QuicEndpoint::new(0).await.unwrap();
    relay_client_connects_to_with(&endpoint, group).await
}

/// Two connects overlapping on one endpoint, one to a hybrid server and one to
/// a classical-only server, each report their own lock.
#[tokio::test]
async fn overlapping_connects_each_report_their_own_lock() {
    let (hybrid, hybrid_fp) = server_with(X25519MLKEM768);
    let (classical, classical_fp) = server_with(X25519);
    let (hybrid_addr, classical_addr) = (
        loopback(hybrid.local_addr().unwrap()),
        loopback(classical.local_addr().unwrap()),
    );
    for server in [hybrid, classical] {
        tokio::spawn(async move {
            while let Some(incoming) = server.accept().await {
                tokio::spawn(async move {
                    let _ = incoming.await;
                });
            }
        });
    }
    let endpoint = Arc::new(QuicEndpoint::new(0).await.unwrap());
    for _ in 0..5 {
        let (a, b) = (endpoint.clone(), endpoint.clone());
        let hybrid_conn =
            tokio::spawn(async move { a.connect_with_lock(hybrid_addr, hybrid_fp).await });
        let classical_conn =
            tokio::spawn(async move { b.connect_with_lock(classical_addr, classical_fp).await });
        let (h, c) = (
            hybrid_conn.await.unwrap().unwrap(),
            classical_conn.await.unwrap().unwrap(),
        );
        assert_eq!(h.1, KeyLock::PostQuantum);
        assert_eq!(c.1, KeyLock::Classical);
    }
}

#[test]
fn hybrid_group_is_offered_first() {
    let provider = crypto_provider();
    assert_eq!(provider.kx_groups[0].name(), NamedGroup::X25519MLKEM768);
}

/// The receiver (QUIC client) completes a handshake with a server that
/// accepts nothing but X25519MLKEM768.
#[tokio::test]
async fn client_negotiates_hybrid_key_exchange() {
    let endpoint = QuicEndpoint::new(0).await.unwrap();
    assert_eq!(
        relay_client_connects_to_with(&endpoint, X25519MLKEM768).await,
        Some(KeyLock::PostQuantum)
    );
    assert_eq!(endpoint.connected_group(), Some(NamedGroup::X25519MLKEM768));
}

/// A peer without ML-KEM still connects over X25519, so mixed versions
/// interoperate during an upgrade.
#[tokio::test]
async fn client_falls_back_to_x25519() {
    let endpoint = QuicEndpoint::new(0).await.unwrap();
    assert_eq!(
        relay_client_connects_to_with(&endpoint, X25519).await,
        Some(KeyLock::Classical)
    );
    // The record names X25519, not "nothing": a wrapper that recorded nothing
    // would also read as the older lock, so check the group itself.
    assert_eq!(endpoint.connected_group(), Some(NamedGroup::X25519));
}

#[derive(Debug)]
struct AnyServer;
impl ServerCertVerifier for AnyServer {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Connect a pinned client that offers only `group` to Relay's server side
/// (`sender`); the lock the sender recorded, or None when no connection was
/// accepted within `wait`.
async fn relay_server_accepts_with(
    sender: QuicEndpoint,
    group: &'static dyn SupportedKxGroup,
    wait: Duration,
) -> (Option<KeyLock>, QuicEndpoint) {
    let (cert, key) = self_signed();
    sender.pin_peer(fingerprint(&cert)).unwrap();
    let sender_addr = loopback(sender.local_addr().unwrap());

    let tls = rustls::ClientConfig::builder_with_provider(only(group))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyServer))
        .with_client_auth_cert(vec![cert], PrivateKeyDer::Pkcs8(key))
        .unwrap();
    let config = quinn::ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap(),
    ));
    let mut client = quinn::Endpoint::client("0.0.0.0:0".parse().unwrap()).unwrap();
    client.set_default_client_config(config);

    let accept = tokio::spawn(async move {
        let got = tokio::time::timeout(wait, sender.accept_peer_with_lock())
            .await
            .ok()
            .and_then(|r| r.ok())
            .map(|(_, lock)| lock);
        (got, sender)
    });
    let _client_side = tokio::time::timeout(
        Duration::from_secs(5),
        client.connect(sender_addr, "relay.local").unwrap(),
    )
    .await;
    accept.await.unwrap()
}

/// The sender (QUIC server) completes a handshake with a pinned client that
/// offers nothing but X25519MLKEM768.
#[tokio::test]
async fn server_negotiates_hybrid_key_exchange() {
    let sender = QuicEndpoint::new(0).await.unwrap();
    let (lock, sender) =
        relay_server_accepts_with(sender, X25519MLKEM768, Duration::from_secs(5)).await;
    assert_eq!(lock, Some(KeyLock::PostQuantum));
    assert_eq!(sender.accepted_group(), Some(NamedGroup::X25519MLKEM768));
}

/// A classical-only client still connects to the sender, and the sender
/// records the older lock rather than the new one.
#[tokio::test]
async fn server_records_x25519_fallback() {
    let sender = QuicEndpoint::new(0).await.unwrap();
    let (lock, sender) = relay_server_accepts_with(sender, X25519, Duration::from_secs(5)).await;
    assert_eq!(lock, Some(KeyLock::Classical));
    assert_eq!(sender.accepted_group(), Some(NamedGroup::X25519));
}

/// Two Relay endpoints agree on the new lock, and both ends record it.
#[tokio::test]
async fn relay_to_relay_records_post_quantum_on_both_ends() {
    let sender = QuicEndpoint::new(0).await.unwrap();
    let receiver = QuicEndpoint::new(0).await.unwrap();
    sender.pin_peer(receiver.cert_fingerprint()).unwrap();
    let sender_addr = loopback(sender.local_addr().unwrap());
    let sender_fp = sender.cert_fingerprint();
    let accept = tokio::spawn(async move {
        let lock = tokio::time::timeout(Duration::from_secs(5), sender.accept_peer_with_lock())
            .await
            .unwrap()
            .unwrap()
            .1;
        (lock, sender.accepted_group())
    });
    let (_conn, receiver_lock) = receiver
        .connect_with_lock(sender_addr, sender_fp)
        .await
        .unwrap();
    assert_eq!(receiver_lock, KeyLock::PostQuantum);
    assert_eq!(receiver.connected_group(), Some(NamedGroup::X25519MLKEM768));
    let (sender_lock, sender_group) = accept.await.unwrap();
    assert_eq!(sender_lock, KeyLock::PostQuantum);
    assert_eq!(sender_group, Some(NamedGroup::X25519MLKEM768));
}

/// A hybrid client and a classical-only client reach one Relay endpoint at the
/// same time (they share the pinned certificate). Each accepted connection
/// reports the lock of its own handshake, whichever is taken first.
#[tokio::test]
async fn overlapping_incoming_connections_each_report_their_own_lock() {
    let sender = Arc::new(QuicEndpoint::new(0).await.unwrap());
    let (cert, key) = self_signed();
    sender.pin_peer(fingerprint(&cert)).unwrap();
    let sender_addr = loopback(sender.local_addr().unwrap());

    let client_for = |group: &'static dyn SupportedKxGroup| {
        let tls = rustls::ClientConfig::builder_with_provider(only(group))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyServer))
            .with_client_auth_cert(vec![cert.clone()], PrivateKeyDer::Pkcs8(key.clone_key()))
            .unwrap();
        let config = quinn::ClientConfig::new(Arc::new(
            quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap(),
        ));
        let mut client = quinn::Endpoint::client("0.0.0.0:0".parse().unwrap()).unwrap();
        client.set_default_client_config(config);
        client
    };
    let (hybrid_client, classical_client) = (client_for(X25519MLKEM768), client_for(X25519));
    let hybrid_port = hybrid_client.local_addr().unwrap().port();

    // Two accepts wait at once; the endpoint takes handshakes one at a time.
    let accepts: Vec<_> = (0..2)
        .map(|_| {
            let sender = sender.clone();
            tokio::spawn(async move {
                tokio::time::timeout(Duration::from_secs(10), sender.accept_peer_with_lock())
                    .await
                    .unwrap()
                    .unwrap()
            })
        })
        .collect();
    let hybrid = hybrid_client.connect(sender_addr, "relay.local").unwrap();
    let classical = classical_client
        .connect(sender_addr, "relay.local")
        .unwrap();
    let (h, c) = tokio::join!(hybrid, classical);
    let (_keep_h, _keep_c) = (h.unwrap(), c.unwrap());

    for accept in accepts {
        let (conn, lock) = accept.await.unwrap();
        let from_hybrid_client = conn.remote_address().port() == hybrid_port;
        assert_eq!(
            lock,
            if from_hybrid_client {
                KeyLock::PostQuantum
            } else {
                KeyLock::Classical
            },
            "the lock belongs to the connection it was read for"
        );
    }
}

/// Strict mode: a client that requires the new lock does not connect to a
/// server that lacks it, and never falls back to X25519.
#[tokio::test]
async fn strict_client_refuses_a_classical_only_server() {
    let strict = QuicEndpoint::new_with(0, true).await.unwrap();
    assert_eq!(relay_client_connects_to_with(&strict, X25519).await, None);
}

/// Strict mode still connects to a peer that has the new lock.
#[tokio::test]
async fn strict_client_connects_to_a_hybrid_server() {
    let strict = QuicEndpoint::new_with(0, true).await.unwrap();
    assert_eq!(
        relay_client_connects_to_with(&strict, X25519MLKEM768).await,
        Some(KeyLock::PostQuantum)
    );
}

/// Strict mode: a server that requires the new lock turns away a
/// classical-only client and says it did.
#[tokio::test]
async fn strict_server_refuses_a_classical_only_client() {
    let strict = QuicEndpoint::new_with(0, true).await.unwrap();
    let (lock, strict) = relay_server_accepts_with(strict, X25519, Duration::from_secs(2)).await;
    assert_eq!(lock, None);
    assert!(strict.refused_older_lock());
}

/// A strict server accepts a client that offers the new lock.
#[tokio::test]
async fn strict_server_accepts_a_hybrid_client() {
    let strict = QuicEndpoint::new_with(0, true).await.unwrap();
    let (lock, strict) =
        relay_server_accepts_with(strict, X25519MLKEM768, Duration::from_secs(5)).await;
    assert_eq!(lock, Some(KeyLock::PostQuantum));
    assert!(!strict.refused_older_lock());
}

/// Blocking the new lock on purpose: with only X25519 allowed on the peer,
/// Relay never reports the post-quantum lock.
#[test]
fn no_record_is_never_post_quantum() {
    assert_eq!(KeyLock::from_group(None), KeyLock::Classical);
    assert_eq!(
        KeyLock::from_group(Some(NamedGroup::X25519)),
        KeyLock::Classical
    );
    assert_eq!(
        KeyLock::from_group(Some(NamedGroup::X25519MLKEM768)),
        KeyLock::PostQuantum
    );
    assert_eq!(KxRecorder::new().lock(), KeyLock::Classical);
    assert_eq!(KeyLock::Classical.describe(false), "Direct, older lock");
    assert_eq!(
        KeyLock::PostQuantum.describe(false),
        "Direct, post-quantum lock"
    );
    assert_eq!(KeyLock::PostQuantum.describe(true), "Relayed, older lock");
}
