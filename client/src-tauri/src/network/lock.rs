//! Which key exchange secured a QUIC connection.
//!
//! quinn does not report the key-exchange group a handshake settled on, so
//! Relay wraps every group in its rustls provider. The wrapper forwards each
//! call to the real group and notes which group completed. A group completes
//! on the connecting side through `ActiveKeyExchange::complete` (or
//! `complete_hybrid_component` when the peer picks the classical half of a
//! hybrid offer) and on the accepting side through `start_and_complete`, so
//! the note names the group that produced the session secret, not a group
//! that was merely offered.

use std::sync::{Arc, Mutex};

use rustls::crypto::aws_lc_rs::kx_group::{X25519, X25519MLKEM768};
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
    /// The hybrid group only: "Require post-quantum lock".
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

/// The key-exchange group one handshake completed with.
///
/// Each handshake has its own record (see `recording_provider`), so nothing
/// another connection does can reach it. As a second guard a record only moves
/// toward the older lock: once a group other than the hybrid one completed, a
/// later hybrid completion does not replace it, and a record is never cleared.
#[derive(Debug, Clone, Default)]
pub struct KxRecorder(Arc<Mutex<Option<NamedGroup>>>);

impl KxRecorder {
    /// The group the handshake completed with, if one completed.
    pub fn group(&self) -> Option<NamedGroup> {
        self.0.lock().map(|g| *g).unwrap_or(None)
    }

    pub fn lock(&self) -> KeyLock {
        KeyLock::from_group(self.group())
    }

    fn note(&self, group: NamedGroup) {
        if let Ok(mut slot) = self.0.lock() {
            if matches!(*slot, None | Some(NamedGroup::X25519MLKEM768)) {
                *slot = Some(group);
            }
        }
    }
}

/// aws-lc-rs with every key-exchange group wrapped to report to a new record.
///
/// Use the provider for one handshake only: the record is that handshake's.
///
/// With `KxPolicy::PostQuantumOnly` the provider offers and accepts the hybrid
/// group only, so a peer without it fails the handshake instead of falling
/// back to X25519.
///
/// rustls wants `&'static` groups, so the wrappers and the record are never
/// freed. That costs at most about 200 bytes for each handshake (24 for each of
/// the four groups, and the record). Sharing them between handshakes would save
/// that, but a late handshake could then write into another one's record.
pub(crate) fn recording_provider(policy: KxPolicy) -> (Arc<CryptoProvider>, KxRecorder) {
    let recorder = KxRecorder::default();
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    match policy {
        KxPolicy::Preferred => {}
        KxPolicy::PostQuantumOnly => provider.kx_groups = vec![X25519MLKEM768],
        KxPolicy::ClassicalOnly => provider.kx_groups = vec![X25519],
    }
    provider.kx_groups = provider
        .kx_groups
        .iter()
        .map(|inner| {
            let wrapped: &'static dyn SupportedKxGroup = Box::leak(Box::new(RecordingGroup {
                inner: *inner,
                recorder: recorder.clone(),
            }));
            wrapped
        })
        .collect();
    (Arc::new(provider), recorder)
}

#[derive(Debug)]
struct RecordingGroup {
    inner: &'static dyn SupportedKxGroup,
    recorder: KxRecorder,
}

impl SupportedKxGroup for RecordingGroup {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        Ok(Box::new(RecordingExchange {
            inner: self.inner.start()?,
            recorder: self.recorder.clone(),
        }))
    }

    fn start_and_complete(&self, peer_pub_key: &[u8]) -> Result<CompletedKeyExchange, Error> {
        let done = self.inner.start_and_complete(peer_pub_key)?;
        self.recorder.note(done.group);
        Ok(done)
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        self.inner.ffdhe_group()
    }

    fn name(&self) -> NamedGroup {
        self.inner.name()
    }

    fn fips(&self) -> bool {
        self.inner.fips()
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        self.inner.usable_for_version(version)
    }
}

struct RecordingExchange {
    inner: Box<dyn ActiveKeyExchange>,
    recorder: KxRecorder,
}

impl ActiveKeyExchange for RecordingExchange {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        let group = self.inner.group();
        let secret = self.inner.complete(peer_pub_key)?;
        self.recorder.note(group);
        Ok(secret)
    }

    fn complete_for_tls_version(
        self: Box<Self>,
        peer_pub_key: &[u8],
        tls_version: &SupportedProtocolVersion,
    ) -> Result<SharedSecret, Error> {
        let group = self.inner.group();
        let secret = self
            .inner
            .complete_for_tls_version(peer_pub_key, tls_version)?;
        self.recorder.note(group);
        Ok(secret)
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        self.inner.hybrid_component()
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, Error> {
        // The peer chose the classical half of our hybrid offer.
        let group = self.inner.hybrid_component().map(|(group, _)| group);
        let secret = self.inner.complete_hybrid_component(peer_pub_key)?;
        if let Some(group) = group {
            self.recorder.note(group);
        }
        Ok(secret)
    }

    fn pub_key(&self) -> &[u8] {
        self.inner.pub_key()
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        self.inner.ffdhe_group()
    }

    fn group(&self) -> NamedGroup {
        self.inner.group()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Finish `exchange` against a peer that uses `group`.
    fn finish(exchange: Box<dyn ActiveKeyExchange>, group: &dyn SupportedKxGroup) {
        let peer = group.start_and_complete(exchange.pub_key()).unwrap();
        exchange.complete(&peer.pub_key).unwrap();
    }

    /// An old handshake that outlives its endpoint finishes its hybrid exchange
    /// after a new handshake finished a classical one.
    #[test]
    fn a_late_exchange_cannot_change_another_handshakes_record() {
        let (old_provider, old_record) = recording_provider(KxPolicy::Preferred);
        let old_exchange = old_provider.kx_groups[0].start().unwrap();
        drop(old_provider);

        let (new_provider, new_record) = recording_provider(KxPolicy::ClassicalOnly);
        finish(new_provider.kx_groups[0].start().unwrap(), X25519);
        assert_eq!(new_record.group(), Some(NamedGroup::X25519));

        finish(old_exchange, X25519MLKEM768);
        assert_eq!(old_record.lock(), KeyLock::PostQuantum);
        assert_eq!(new_record.group(), Some(NamedGroup::X25519));
        assert_eq!(new_record.lock(), KeyLock::Classical);
    }

    /// Even two exchanges on one record cannot turn the older lock into the new one.
    #[test]
    fn a_record_never_goes_back_to_post_quantum() {
        let (provider, record) = recording_provider(KxPolicy::Preferred);
        let hybrid = provider.kx_groups[0].start().unwrap();
        let classical = provider
            .kx_groups
            .iter()
            .find(|g| g.name() == NamedGroup::X25519)
            .unwrap();
        finish(classical.start().unwrap(), X25519);
        finish(hybrid, X25519MLKEM768);
        assert_eq!(record.lock(), KeyLock::Classical);
    }
}
