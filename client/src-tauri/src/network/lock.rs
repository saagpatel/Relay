//! Which key exchange secured a QUIC connection.
//!
//! rustls knows the group a handshake settled on, but quinn keeps its rustls
//! session private and does not report it. So Relay wraps both ends of quinn's
//! crypto interface:
//!
//! - Every key-exchange group is wrapped once per process. The wrapper forwards
//!   each call to the real group and, when an exchange completes, notes the
//!   group in a thread-local. A group completes on the connecting side through
//!   `ActiveKeyExchange::complete` (or `complete_hybrid_component` when the peer
//!   picks the classical half of a hybrid offer) and on the accepting side
//!   through `start_and_complete`, so the note names the group that produced the
//!   session secret, not one that was merely offered.
//! - Every connection's crypto session is wrapped. rustls completes a key
//!   exchange only while it reads handshake bytes, on the calling thread. The
//!   session clears the note just before that call and takes it right after, so
//!   the group it keeps is its own and is dropped with the connection.

use std::any::Any;
use std::cell::Cell;
use std::sync::{Arc, LazyLock};

use quinn::crypto::rustls::{NoInitialCipherSuite, QuicClientConfig, QuicServerConfig};
use quinn::crypto::{
    self, ExportKeyingMaterialError, HeaderKey, KeyPair, Keys, PacketKey, Session,
    UnsupportedVersion,
};
use quinn::{ConnectError, ConnectionId, Side};
use quinn_proto::{transport_parameters::TransportParameters, TransportError};
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup,
};
use rustls::ffdhe_groups::FfdheGroup;
use rustls::{Error, NamedGroup, ProtocolVersion, SupportedProtocolVersion};
use serde::Serialize;

/// The key exchange that secured a direct connection.
///
/// `PostQuantum` is claimed only when the completed group is the hybrid
/// X25519MLKEM768. Anything else, or no record at all, is `Classical`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyLock {
    PostQuantum,
    Classical,
}

impl KeyLock {
    pub fn from_group(group: Option<NamedGroup>) -> Self {
        match group {
            Some(NamedGroup::X25519MLKEM768) => KeyLock::PostQuantum,
            _ => KeyLock::Classical,
        }
    }

    /// The line shown to the user and written to the log.
    pub fn describe(self, relayed: bool) -> &'static str {
        match (relayed, self) {
            (true, _) => "Relayed, older lock",
            (false, KeyLock::PostQuantum) => "Direct, post-quantum lock",
            (false, KeyLock::Classical) => "Direct, older lock",
        }
    }
}

/// Which key-exchange groups an endpoint offers and accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KxPolicy {
    /// The hybrid post-quantum group first, X25519 as the fallback.
    #[default]
    Preferred,
    /// The hybrid group only: "Require post-quantum lock". A peer without it
    /// fails the handshake instead of falling back to X25519.
    PostQuantumOnly,
    /// X25519 only, like a build from before the hybrid group. For tests and
    /// for deliberately blocking the new lock.
    ClassicalOnly,
}

impl KxPolicy {
    pub fn require_post_quantum(require: bool) -> Self {
        if require {
            KxPolicy::PostQuantumOnly
        } else {
            KxPolicy::Preferred
        }
    }

    pub fn requires_post_quantum(self) -> bool {
        self == KxPolicy::PostQuantumOnly
    }
}

thread_local! {
    /// The group that completed during the handshake call now running on this thread.
    static COMPLETED: Cell<Option<NamedGroup>> = const { Cell::new(None) };
}

/// Two completions seen for one connection: the older lock wins. One handshake
/// completes one exchange, so this is only a second guard.
fn older_of(first: Option<NamedGroup>, next: Option<NamedGroup>) -> Option<NamedGroup> {
    match (first, next) {
        (None | Some(NamedGroup::X25519MLKEM768), Some(next)) => Some(next),
        _ => first,
    }
}

fn note(group: NamedGroup) {
    COMPLETED.set(older_of(COMPLETED.get(), Some(group)));
}

/// The wrapped groups of aws-lc-rs, in its order of preference. Made once.
static GROUPS: LazyLock<Vec<RecordingGroup>> = LazyLock::new(|| {
    let groups = rustls::crypto::aws_lc_rs::default_provider().kx_groups;
    groups.into_iter().map(RecordingGroup).collect()
});

/// aws-lc-rs with every key-exchange group wrapped to note its completion.
/// Use it with `client_config` and `server_config`, which read the note.
pub(crate) fn recording_provider(policy: KxPolicy) -> CryptoProvider {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = GROUPS
        .iter()
        .filter(|group| match policy {
            KxPolicy::Preferred => true,
            KxPolicy::PostQuantumOnly => group.name() == NamedGroup::X25519MLKEM768,
            KxPolicy::ClassicalOnly => group.name() == NamedGroup::X25519,
        })
        .map(|group| group as &'static dyn SupportedKxGroup)
        .collect();
    provider
}

/// quinn's client crypto for `tls`, with sessions that keep their group.
pub(crate) fn client_config(
    tls: rustls::ClientConfig,
) -> Result<Arc<dyn crypto::ClientConfig>, NoInitialCipherSuite> {
    Ok(Arc::new(RecordingClient(Arc::new(tls.try_into()?))))
}

/// quinn's server crypto for `tls`, with sessions that keep their group.
pub(crate) fn server_config(
    tls: rustls::ServerConfig,
) -> Result<Arc<dyn crypto::ServerConfig>, NoInitialCipherSuite> {
    Ok(Arc::new(RecordingServer(Arc::new(tls.try_into()?))))
}

/// The group that secured `conn`, from the record in its own session. None if
/// there is no record, which reads as the older lock.
pub fn negotiated_group(conn: &quinn::Connection) -> Option<NamedGroup> {
    completed_group(conn.handshake_data())
}

fn completed_group(data: Option<Box<dyn Any>>) -> Option<NamedGroup> {
    data?.downcast::<CompletedGroup>().ok()?.0
}

/// What a `RecordingSession` hands out as quinn's handshake data.
struct CompletedGroup(Option<NamedGroup>);

struct RecordingClient(Arc<QuicClientConfig>);

impl crypto::ClientConfig for RecordingClient {
    fn start_session(
        self: Arc<Self>,
        version: u32,
        server_name: &str,
        params: &TransportParameters,
    ) -> Result<Box<dyn Session>, ConnectError> {
        let inner = self.0.clone().start_session(version, server_name, params)?;
        Ok(Box::new(RecordingSession { inner, group: None }))
    }
}

struct RecordingServer(Arc<QuicServerConfig>);

impl crypto::ServerConfig for RecordingServer {
    fn initial_keys(
        &self,
        version: u32,
        dst_cid: &ConnectionId,
    ) -> Result<Keys, UnsupportedVersion> {
        self.0.initial_keys(version, dst_cid)
    }

    fn retry_tag(&self, version: u32, orig_dst_cid: &ConnectionId, packet: &[u8]) -> [u8; 16] {
        self.0.retry_tag(version, orig_dst_cid, packet)
    }

    fn start_session(
        self: Arc<Self>,
        version: u32,
        params: &TransportParameters,
    ) -> Box<dyn Session> {
        let inner = self.0.clone().start_session(version, params);
        Box::new(RecordingSession { inner, group: None })
    }
}

/// One connection's crypto session, and the group it completed with.
struct RecordingSession {
    inner: Box<dyn Session>,
    group: Option<NamedGroup>,
}

impl Session for RecordingSession {
    fn read_handshake(&mut self, buf: &[u8]) -> Result<bool, TransportError> {
        COMPLETED.set(None);
        let result = self.inner.read_handshake(buf);
        self.group = older_of(self.group, COMPLETED.take());
        result
    }

    /// Ready when quinn's own data is, but the group is named only once the
    /// whole handshake is done.
    fn handshake_data(&self) -> Option<Box<dyn Any>> {
        self.inner.handshake_data()?;
        let group = self.group.filter(|_| !self.inner.is_handshaking());
        Some(Box::new(CompletedGroup(group)))
    }

    fn initial_keys(&self, dst_cid: &ConnectionId, side: Side) -> Keys {
        self.inner.initial_keys(dst_cid, side)
    }

    fn peer_identity(&self) -> Option<Box<dyn Any>> {
        self.inner.peer_identity()
    }

    fn early_crypto(&self) -> Option<(Box<dyn HeaderKey>, Box<dyn PacketKey>)> {
        self.inner.early_crypto()
    }

    fn early_data_accepted(&self) -> Option<bool> {
        self.inner.early_data_accepted()
    }

    fn is_handshaking(&self) -> bool {
        self.inner.is_handshaking()
    }

    fn transport_parameters(&self) -> Result<Option<TransportParameters>, TransportError> {
        self.inner.transport_parameters()
    }

    fn write_handshake(&mut self, buf: &mut Vec<u8>) -> Option<Keys> {
        self.inner.write_handshake(buf)
    }

    fn next_1rtt_keys(&mut self) -> Option<KeyPair<Box<dyn PacketKey>>> {
        self.inner.next_1rtt_keys()
    }

    fn is_valid_retry(&self, orig_dst_cid: &ConnectionId, header: &[u8], payload: &[u8]) -> bool {
        self.inner.is_valid_retry(orig_dst_cid, header, payload)
    }

    fn export_keying_material(
        &self,
        output: &mut [u8],
        label: &[u8],
        context: &[u8],
    ) -> Result<(), ExportKeyingMaterialError> {
        self.inner.export_keying_material(output, label, context)
    }
}

#[derive(Debug)]
struct RecordingGroup(&'static dyn SupportedKxGroup);

impl SupportedKxGroup for RecordingGroup {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        Ok(Box::new(RecordingExchange(self.0.start()?)))
    }

    fn start_and_complete(&self, peer_pub_key: &[u8]) -> Result<CompletedKeyExchange, Error> {
        let done = self.0.start_and_complete(peer_pub_key)?;
        note(done.group);
        Ok(done)
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        self.0.ffdhe_group()
    }

    fn name(&self) -> NamedGroup {
        self.0.name()
    }

    fn fips(&self) -> bool {
        self.0.fips()
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        self.0.usable_for_version(version)
    }
}

struct RecordingExchange(Box<dyn ActiveKeyExchange>);

impl ActiveKeyExchange for RecordingExchange {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        let group = self.0.group();
        let secret = self.0.complete(peer_pub_key)?;
        note(group);
        Ok(secret)
    }

    fn complete_for_tls_version(
        self: Box<Self>,
        peer_pub_key: &[u8],
        tls_version: &SupportedProtocolVersion,
    ) -> Result<SharedSecret, Error> {
        let group = self.0.group();
        let secret = self.0.complete_for_tls_version(peer_pub_key, tls_version)?;
        note(group);
        Ok(secret)
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        self.0.hybrid_component()
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, Error> {
        // The peer chose the classical half of our hybrid offer.
        let group = self.0.hybrid_component().map(|(group, _)| group);
        let secret = self.0.complete_hybrid_component(peer_pub_key)?;
        if let Some(group) = group {
            note(group);
        }
        Ok(secret)
    }

    fn pub_key(&self) -> &[u8] {
        self.0.pub_key()
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        self.0.ffdhe_group()
    }

    fn group(&self) -> NamedGroup {
        self.0.group()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: u32 = 1;

    /// Both ends of one handshake, without a network, so that a test decides
    /// when each of its messages is read. All of it runs on the test's thread.
    struct Handshake {
        server_config: Arc<dyn crypto::ServerConfig>,
        ends: [Box<dyn Session>; 2],
        turn: usize,
    }

    impl Handshake {
        fn new(client: CryptoProvider, server: CryptoProvider) -> Self {
            let key = rcgen::KeyPair::generate().unwrap();
            let cert = rcgen::CertificateParams::new(vec!["relay.local".to_string()])
                .unwrap()
                .self_signed(&key)
                .unwrap();
            let mut roots = rustls::RootCertStore::empty();
            roots.add(cert.der().clone()).unwrap();
            let client = rustls::ClientConfig::builder_with_provider(Arc::new(client))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der());
            let server = rustls::ServerConfig::builder_with_provider(Arc::new(server))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert.der().clone()], key.into())
                .unwrap();
            let params = TransportParameters::read(Side::Client, &mut &[][..]).unwrap();
            let server_config = server_config(server).unwrap();
            let client = client_config(client)
                .unwrap()
                .start_session(V1, "relay.local", &params);
            let server = server_config.clone().start_session(V1, &params);
            Self {
                server_config,
                ends: [client.unwrap(), server],
                turn: 0,
            }
        }

        /// One end writes what it has for one encryption level, the other reads it.
        fn step(&mut self) {
            let mut bytes = Vec::new();
            self.ends[self.turn].write_handshake(&mut bytes);
            self.turn = 1 - self.turn;
            if !bytes.is_empty() {
                self.ends[self.turn].read_handshake(&bytes).unwrap();
            }
        }

        fn done(&self) -> bool {
            self.ends.iter().all(|end| !end.is_handshaking())
        }

        /// The group each end names: the client's, then the server's.
        fn groups(&self) -> [Option<NamedGroup>; 2] {
            [0, 1].map(|end| completed_group(self.ends[end].handshake_data()))
        }

        fn finish(mut self) -> Self {
            for _ in 0..20 {
                self.step();
            }
            assert!(self.done());
            self
        }
    }

    /// Complete an exchange on this thread that belongs to no session.
    fn stray_exchange(group: NamedGroup) {
        let group = GROUPS.iter().find(|g| g.name() == group).unwrap();
        let peer = group.0.start().unwrap();
        group.start_and_complete(peer.pub_key()).unwrap();
    }

    /// Two handshakes take turns on one thread, one hybrid and one classical,
    /// and before every message the other group completes somewhere else.
    #[test]
    fn interleaved_handshakes_each_keep_their_own_group() {
        let preferred = || recording_provider(KxPolicy::Preferred);
        let mut hybrid = Handshake::new(preferred(), preferred());
        let mut classical =
            Handshake::new(recording_provider(KxPolicy::ClassicalOnly), preferred());
        for _ in 0..20 {
            stray_exchange(NamedGroup::X25519);
            hybrid.step();
            stray_exchange(NamedGroup::X25519MLKEM768);
            classical.step();
        }
        assert!(hybrid.done() && classical.done());
        assert_eq!(hybrid.groups(), [Some(NamedGroup::X25519MLKEM768); 2]);
        assert_eq!(classical.groups(), [Some(NamedGroup::X25519); 2]);
    }

    /// The client's first hello has a share for P-384 only. The server takes
    /// nothing but the hybrid group, so it asks again (HelloRetryRequest).
    #[test]
    fn a_hello_retry_names_the_group_of_the_second_hello() {
        let mut client = recording_provider(KxPolicy::Preferred);
        client.kx_groups.reverse();
        assert_eq!(client.kx_groups[0].name(), NamedGroup::secp384r1);
        let mut server = recording_provider(KxPolicy::Preferred);
        server.kx_groups.truncate(1);
        let handshake = Handshake::new(client, server).finish();
        assert_eq!(handshake.groups(), [Some(NamedGroup::X25519MLKEM768); 2]);
    }

    /// Groups that are not wrapped leave no note, even for a hybrid exchange,
    /// and no group is named before the handshake is done.
    #[test]
    fn no_note_and_no_finished_handshake_name_no_group() {
        let plain = rustls::crypto::aws_lc_rs::default_provider;
        assert_eq!(
            Handshake::new(plain(), plain()).finish().groups(),
            [None; 2]
        );

        let preferred = || recording_provider(KxPolicy::Preferred);
        let mut handshake = Handshake::new(preferred(), preferred());
        while !handshake.done() {
            for (end, group) in handshake.ends.iter().zip(handshake.groups()) {
                assert!(group.is_none() || !end.is_handshaking());
            }
            handshake.step();
        }
    }

    #[test]
    fn the_older_lock_wins_over_a_second_completion() {
        let (new, old) = (NamedGroup::X25519MLKEM768, NamedGroup::X25519);
        assert_eq!(older_of(Some(old), Some(new)), Some(old));
        assert_eq!(older_of(Some(new), Some(old)), Some(old));
        assert_eq!(older_of(Some(new), None), Some(new));
        assert_eq!(older_of(None, None), None);
    }

    /// The calls that a plain transfer does not make reach the real session too.
    #[test]
    fn the_wrapped_session_answers_like_the_real_one() {
        let preferred = || recording_provider(KxPolicy::Preferred);
        let handshake = Handshake::new(preferred(), preferred()).finish();
        let [client, server] = &handshake.ends;

        let mut secrets = [[0; 32]; 2];
        for (end, secret) in handshake.ends.iter().zip(&mut secrets) {
            assert!(end.export_keying_material(secret, b"label", b"").is_ok());
        }
        assert_eq!(secrets[0], secrets[1]);
        assert_ne!(secrets[0], [0; 32]);

        let cid = ConnectionId::new(&[7; 8]);
        let tag = handshake.server_config.retry_tag(V1, &cid, b"headertoken");
        let payload = [&b"token"[..], &tag].concat();
        assert!(client.is_valid_retry(&cid, b"header", &payload));
        assert!(!client.is_valid_retry(&cid, b"Header", &payload));

        assert!(client.peer_identity().is_some() && server.peer_identity().is_none());
        assert_eq!(client.early_data_accepted(), Some(false));
        assert_eq!(server.early_data_accepted(), None);
        assert!(client.early_crypto().is_none());
    }
}
