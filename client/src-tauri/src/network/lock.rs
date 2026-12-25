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

/// Holds the group the most recent handshake completed with.
#[derive(Debug, Clone, Default)]
pub struct KxRecorder(Arc<Mutex<Option<NamedGroup>>>);

impl KxRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget the previous handshake before starting the next one.
    pub fn clear(&self) {
        self.set(None);
    }

    /// The group the last handshake completed with, if one completed.
    pub fn group(&self) -> Option<NamedGroup> {
        self.0.lock().map(|g| *g).unwrap_or(None)
    }

    pub fn lock(&self) -> KeyLock {
        KeyLock::from_group(self.group())
    }

    fn set(&self, group: Option<NamedGroup>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = group;
        }
    }
}

/// A recorder and the provider that reports to it, on loan to one endpoint
/// direction. The lease is returned by dropping it.
pub struct Leased {
    pub recorder: KxRecorder,
    pub provider: Arc<CryptoProvider>,
    /// Held while the loan lasts; the pool sees it come back when this is the
    /// only copy left.
    pub lease: Arc<()>,
}

struct PoolEntry {
    policy: KxPolicy,
    lease: Arc<()>,
    recorder: KxRecorder,
    provider: Arc<CryptoProvider>,
}

static POOL: Mutex<Vec<PoolEntry>> = Mutex::new(Vec::new());

/// Lend a recording provider for `policy`.
///
/// rustls wants `&'static` groups, so the wrappers behind a provider can never
/// be freed. Instead of making new ones for every endpoint, finished ones are
/// reused: an entry is lent again only when nobody holds its lease, so the
/// total ever made is the most endpoints open at once, not the number of
/// transfers. Entries are handed out under the pool's lock, so two endpoints
/// never share one.
pub fn lease_provider(policy: KxPolicy) -> Leased {
    let mut pool = POOL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(entry) = pool
        .iter()
        .find(|e| e.policy == policy && Arc::strong_count(&e.lease) == 1)
    {
        // Forget what the previous borrower's last handshake recorded.
        entry.recorder.clear();
        return Leased {
            recorder: entry.recorder.clone(),
            provider: entry.provider.clone(),
            lease: entry.lease.clone(),
        };
    }
    let recorder = KxRecorder::new();
    let provider = recording_provider(&recorder, policy);
    let lease = Arc::new(());
    pool.push(PoolEntry {
        policy,
        lease: lease.clone(),
        recorder: recorder.clone(),
        provider: provider.clone(),
    });
    Leased {
        recorder,
        provider,
        lease,
    }
}

/// aws-lc-rs with every key-exchange group wrapped to report to `recorder`.
///
/// With `KxPolicy::PostQuantumOnly` the provider offers and accepts the hybrid
/// group only, so a peer without it fails the handshake instead of falling
/// back to X25519.
///
/// Prefer `lease_provider`: the wrappers are leaked (see there).
fn recording_provider(recorder: &KxRecorder, policy: KxPolicy) -> Arc<CryptoProvider> {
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
    Arc::new(provider)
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
        self.recorder.set(Some(done.group));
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
        self.recorder.set(Some(group));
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
        self.recorder.set(Some(group));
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
        self.recorder.set(group);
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

    /// How many classical-only sets exist. No other unit test lends one, so
    /// tests running at the same time cannot change the count.
    fn sets_made() -> usize {
        let pool = POOL.lock().unwrap();
        pool.iter()
            .filter(|e| e.policy == KxPolicy::ClassicalOnly)
            .count()
    }

    #[test]
    fn live_loans_never_share_a_set_and_returned_ones_are_reused() {
        let first = lease_provider(KxPolicy::ClassicalOnly);
        let second = lease_provider(KxPolicy::ClassicalOnly);
        assert!(
            !Arc::ptr_eq(&first.lease, &second.lease),
            "two live loans share one provider set"
        );
        first.recorder.set(Some(NamedGroup::X25519));
        second.recorder.set(Some(NamedGroup::X25519));
        drop((first, second));

        // Fifty more endpoints' worth of loans, one at a time: no new sets.
        assert_eq!(sets_made(), 2);
        for _ in 0..50 {
            let loan = lease_provider(KxPolicy::ClassicalOnly);
            assert_eq!(
                loan.recorder.group(),
                None,
                "a reused set kept an old record"
            );
            drop(loan);
        }
        assert_eq!(sets_made(), 2, "the pool grew for sequential loans");

        // Another policy never gets one of them.
        let a = lease_provider(KxPolicy::Preferred);
        let b = lease_provider(KxPolicy::ClassicalOnly);
        assert!(!Arc::ptr_eq(&a.lease, &b.lease));
        assert_ne!(
            a.provider.kx_groups.len(),
            b.provider.kx_groups.len(),
            "a classical-only set offers one group; the default offers more"
        );
    }
}
