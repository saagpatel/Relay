// QUIC key exchange is hybrid post-quantum (X25519MLKEM768) in both
// directions, with classical X25519 kept only as a fallback for older peers.
// Each test runs a peer that offers or accepts a single key-exchange group,
// so a handshake succeeds only if Relay's endpoint supports that group, and
// Relay's record of the completed group (the "lock") matches what was used.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use relay_lib::network::lock::{KeyLock, KxPolicy};
use relay_lib::network::quic::{crypto_provider, fingerprint, QuicEndpoint};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs::kx_group::{SECP384R1, X25519, X25519MLKEM768};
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

type Identity = (CertificateDer<'static>, PrivatePkcs8KeyDer<'static>);

fn self_signed() -> Identity {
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

/// Connect Relay's client to a server that accepts only `group`; the group it
/// recorded, or None when the handshake failed. Comparing the group itself
/// matters: a wrapper that recorded nothing would also read as the older lock.
async fn relay_client_connects_to_with(
    endpoint: &QuicEndpoint,
    group: &'static dyn SupportedKxGroup,
) -> Option<NamedGroup> {
    let (server, server_fp) = server_with(group);
    let server_addr = loopback(server.local_addr().unwrap());
    let accept = tokio::spawn(async move {
        if let Some(incoming) = server.accept().await {
            let _ = incoming.await;
        }
    });
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        endpoint.connect_with_group(server_addr, server_fp),
    )
    .await
    .expect("connect must not hang");
    accept.abort();
    result
        .ok()
        .map(|(_, group)| group.expect("no group recorded"))
}

#[test]
fn hybrid_group_is_offered_first() {
    let provider = crypto_provider();
    assert_eq!(provider.kx_groups[0].name(), NamedGroup::X25519MLKEM768);
}

/// The receiver (QUIC client) connects to a server that accepts one group only,
/// and records that group: the hybrid one, X25519 (a peer without ML-KEM), and
/// one that is in neither half of the first offer, so the server asks again
/// with a hello retry.
#[tokio::test]
async fn client_connects_and_records_the_group_that_completed() {
    let endpoint = QuicEndpoint::new(0).await.unwrap();
    for group in [X25519MLKEM768, X25519, SECP384R1] {
        let recorded = relay_client_connects_to_with(&endpoint, group).await;
        assert_eq!(recorded, Some(group.name()));
    }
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

/// A plain QUIC client that offers only `group` and presents this certificate.
fn client_with(group: &'static dyn SupportedKxGroup, (cert, key): &Identity) -> quinn::Endpoint {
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
}

/// Connect a pinned client that offers only `group` to Relay's server side
/// (`sender`); the group the sender recorded, or None when no connection was
/// accepted within `wait`.
async fn relay_server_accepts_with(
    sender: QuicEndpoint,
    group: &'static dyn SupportedKxGroup,
    wait: Duration,
) -> (Option<NamedGroup>, QuicEndpoint) {
    let identity = self_signed();
    sender.pin_peer(fingerprint(&identity.0)).unwrap();
    let sender_addr = loopback(sender.local_addr().unwrap());
    let client = client_with(group, &identity);

    let accept = tokio::spawn(async move {
        let got = tokio::time::timeout(wait, sender.accept_peer_with_group())
            .await
            .ok()
            .and_then(|r| r.ok())
            .map(|(_, group)| group.expect("no group recorded"));
        (got, sender)
    });
    let _client_side = tokio::time::timeout(
        Duration::from_secs(5),
        client.connect(sender_addr, "relay.local").unwrap(),
    )
    .await;
    accept.await.unwrap()
}

/// A client with the wrong certificate finishes its key exchange and is then
/// refused by the pin. The client accepted after it is named by its own group,
/// whichever of the two was hybrid, so the two cannot share a record.
#[tokio::test]
async fn a_refused_clients_group_is_not_given_to_the_next_one() {
    for (refused, accepted) in [(X25519MLKEM768, X25519), (X25519, X25519MLKEM768)] {
        let sender = QuicEndpoint::new(0).await.unwrap();
        let (impostor, peer) = (self_signed(), self_signed());
        sender.pin_peer(fingerprint(&peer.0)).unwrap();
        let addr = loopback(sender.local_addr().unwrap());
        let accept = tokio::spawn(async move { sender.accept_peer_with_group().await.unwrap() });

        be_refused(&client_with(refused, &impostor), addr).await;
        assert!(!accept.is_finished(), "the impostor was accepted");

        let right = client_with(accepted, &peer);
        assert_eq!(accepted_group(&right, addr, accept).await, accepted.name());
    }
}

/// Connect the right client and wait for the server to name the group. Neither
/// side may fail or hang, and the client's connection stays open until then.
async fn accepted_group(
    client: &quinn::Endpoint,
    addr: SocketAddr,
    accept: tokio::task::JoinHandle<(quinn::Connection, Option<NamedGroup>)>,
) -> NamedGroup {
    let limit = Duration::from_secs(5);
    let connecting = client.connect(addr, "relay.local").unwrap();
    let conn = tokio::time::timeout(limit, connecting).await;
    let conn = conn
        .expect("the right client's handshake hung")
        .expect("the right client was refused");
    let accepted = tokio::time::timeout(limit, accept).await;
    let (_accepted, group) = accepted.expect("the server never accepted it").unwrap();
    drop(conn);
    group.expect("no group recorded")
}

/// Connect and wait for the refusal: the client's own side may finish first. A
/// server that does not answer fails the test, as it would stay silent for long.
async fn be_refused(client: &quinn::Endpoint, addr: SocketAddr) {
    let refusal = async {
        if let Ok(conn) = client.connect(addr, "relay.local").unwrap().await {
            conn.closed().await;
        }
    };
    let refused = tokio::time::timeout(Duration::from_secs(5), refusal).await;
    refused.expect("the server neither accepted nor refused");
}

/// Failed attempts use nothing up: after many strangers who fail the pin, the
/// pinned peer still connects directly and gets the new lock.
#[tokio::test]
async fn many_failed_attempts_do_not_shut_out_the_pinned_peer() {
    let sender = QuicEndpoint::new(0).await.unwrap();
    let (impostor, peer) = (self_signed(), self_signed());
    sender.pin_peer(fingerprint(&peer.0)).unwrap();
    let addr = loopback(sender.local_addr().unwrap());
    let accept = tokio::spawn(async move { sender.accept_peer_with_group().await.unwrap() });

    let stranger = client_with(X25519, &impostor);
    for _ in 0..100 {
        be_refused(&stranger, addr).await;
    }
    assert!(!accept.is_finished(), "a stranger was accepted");
    let right = client_with(X25519MLKEM768, &peer);
    let group = accepted_group(&right, addr, accept).await;
    assert_eq!(group, NamedGroup::X25519MLKEM768);
}

/// An endpoint held to the older lock cannot reach a hybrid-only server.
#[tokio::test]
async fn a_classical_only_endpoint_never_uses_the_hybrid_group() {
    let old = QuicEndpoint::with_policy(0, KxPolicy::ClassicalOnly);
    let old = old.await.unwrap();
    assert_eq!(
        relay_client_connects_to_with(&old, X25519MLKEM768).await,
        None
    );
    let group = relay_client_connects_to_with(&old, X25519).await;
    assert_eq!(group, Some(NamedGroup::X25519));
}

/// The sender (QUIC server) accepts a pinned client that offers only the hybrid
/// group, and one that offers only X25519, and records which it was.
#[tokio::test]
async fn server_accepts_and_records_the_group_that_completed() {
    for group in [X25519MLKEM768, X25519] {
        let sender = QuicEndpoint::new(0).await.unwrap();
        let (recorded, _sender) =
            relay_server_accepts_with(sender, group, Duration::from_secs(5)).await;
        assert_eq!(recorded, Some(group.name()));
    }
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
        tokio::time::timeout(Duration::from_secs(5), sender.accept_peer_with_lock())
            .await
            .unwrap()
            .unwrap()
            .1
    });
    let (_conn, receiver_lock) = receiver
        .connect_with_lock(sender_addr, sender_fp)
        .await
        .unwrap();
    assert_eq!(receiver_lock, KeyLock::PostQuantum);
    assert_eq!(accept.await.unwrap(), KeyLock::PostQuantum);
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
        Some(NamedGroup::X25519MLKEM768)
    );
}

/// Strict mode: a server that requires the new lock turns away a
/// classical-only client and says it did.
#[tokio::test]
async fn strict_server_refuses_a_classical_only_client() {
    let strict = QuicEndpoint::new_with(0, true).await.unwrap();
    let (group, strict) = relay_server_accepts_with(strict, X25519, Duration::from_secs(2)).await;
    assert_eq!(group, None);
    assert!(strict.refused_older_lock());
}

/// A strict server accepts a client that offers the new lock.
#[tokio::test]
async fn strict_server_accepts_a_hybrid_client() {
    let strict = QuicEndpoint::new_with(0, true).await.unwrap();
    let (group, strict) =
        relay_server_accepts_with(strict, X25519MLKEM768, Duration::from_secs(5)).await;
    assert_eq!(group, Some(NamedGroup::X25519MLKEM768));
    assert!(!strict.refused_older_lock());
}

/// Only the hybrid group reads as post-quantum. Any other group, or no record
/// at all, reads as the older lock, and so does every relayed transfer.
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
    assert_eq!(KeyLock::Classical.describe(false), "Direct, older lock");
    assert_eq!(
        KeyLock::PostQuantum.describe(false),
        "Direct, post-quantum lock"
    );
    assert_eq!(KeyLock::PostQuantum.describe(true), "Relayed, older lock");
}
