// QUIC key exchange is hybrid post-quantum (X25519MLKEM768) in both
// directions, with classical X25519 kept only as a fallback for older peers.
// Each test runs a peer that offers or accepts a single key-exchange group,
// so a handshake succeeds only if Relay's endpoint supports that group.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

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

async fn relay_client_connects_to(group: &'static dyn SupportedKxGroup) -> bool {
    let (server, server_fp) = server_with(group);
    let server_addr = loopback(server.local_addr().unwrap());
    let accept = tokio::spawn(async move {
        if let Some(incoming) = server.accept().await {
            let _ = incoming.await;
        }
    });
    let client = QuicEndpoint::new(0).await.unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        client.connect(server_addr, server_fp),
    )
    .await
    .expect("connect must not hang");
    accept.abort();
    result.is_ok()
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
    assert!(relay_client_connects_to(X25519MLKEM768).await);
}

/// A peer without ML-KEM still connects over X25519, so mixed versions
/// interoperate during an upgrade.
#[tokio::test]
async fn client_falls_back_to_x25519() {
    assert!(relay_client_connects_to(X25519).await);
}

/// The sender (QUIC server) completes a handshake with a pinned client that
/// offers nothing but X25519MLKEM768.
#[tokio::test]
async fn server_negotiates_hybrid_key_exchange() {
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

    let sender = QuicEndpoint::new(0).await.unwrap();
    let (cert, key) = self_signed();
    sender.pin_peer(fingerprint(&cert)).unwrap();
    let sender_addr = loopback(sender.local_addr().unwrap());

    let tls = rustls::ClientConfig::builder_with_provider(only(X25519MLKEM768))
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
        tokio::time::timeout(Duration::from_secs(5), sender.accept_peer())
            .await
            .is_ok_and(|r| r.is_ok())
    });
    let connected = tokio::time::timeout(
        Duration::from_secs(5),
        client.connect(sender_addr, "relay.local").unwrap(),
    )
    .await
    .is_ok_and(|r| r.is_ok());
    assert!(connected, "pinned hybrid-only client could not connect");
    assert!(
        accept.await.unwrap(),
        "sender did not accept the hybrid-only client"
    );
}
