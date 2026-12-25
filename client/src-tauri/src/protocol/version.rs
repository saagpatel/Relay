//! Protocol versioning and compatibility rules.
//!
//! Policy: N-1 minor compatibility within the same major version.
//! Example with local 1.2.0:
//! - Compatible: 1.1.x, 1.2.x
//! - Incompatible: 1.0.x, 2.x

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedVersion {
    major: u16,
    minor: u16,
    patch: u16,
}

/// Current wire protocol version used by Relay peers/signaling metadata.
/// 3.0.0: every peer frame is sealed under direction-split HKDF keys and key
/// confirmation is role-bound. 2.x peers are refused (major mismatch).
/// 3.0.1: adds messages that only a 3.0.1 peer is ever sent. Nothing else
/// changes, and a 3.0.0 peer takes any patch number, so both keep working
/// together.
pub const CURRENT_PROTOCOL_VERSION: &str = "3.0.1";

/// Human-readable policy marker for docs/telemetry.
pub const COMPATIBILITY_POLICY: &str = "N-1 minor (same major)";

fn parse_version(value: &str) -> Option<ParsedVersion> {
    let mut parts = value.split('.');
    let major = parts.next()?.parse::<u16>().ok()?;
    let minor = parts.next()?.parse::<u16>().ok()?;
    let patch = parts.next()?.parse::<u16>().ok()?;

    // Strict semver core-only format: exactly 3 numeric segments.
    if parts.next().is_some() {
        return None;
    }

    Some(ParsedVersion {
        major,
        minor,
        patch,
    })
}

/// Returns true when `peer_version` is compatible with local protocol.
///
/// Compatibility rule:
/// - Same major required.
/// - Peer minor must be in [local_minor - 1, local_minor].
pub fn is_peer_protocol_compatible(peer_version: &str) -> bool {
    let local = match parse_version(CURRENT_PROTOCOL_VERSION) {
        Some(v) => v,
        None => return false,
    };
    let peer = match parse_version(peer_version) {
        Some(v) => v,
        None => return false,
    };

    if peer.major != local.major {
        return false;
    }

    let min_minor = local.minor.saturating_sub(1);
    peer.minor >= min_minor && peer.minor <= local.minor
}

/// Whether a peer knows the messages added in 3.0.1. Only trust a version that
/// came through the sealed channel (`FileOffer`, `Accepted`): the ones in
/// signaling messages can be changed on the way.
pub fn knows_additions(peer_version: &str) -> bool {
    is_peer_protocol_compatible(peer_version)
        && parse_version(peer_version).is_some_and(|v| (v.minor, v.patch) >= (0, 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_same_minor() {
        assert!(is_peer_protocol_compatible("3.0.0"));
        assert!(is_peer_protocol_compatible("3.0.9"));
    }

    #[test]
    fn accepts_n_minus_one_minor() {
        assert!(is_peer_protocol_compatible("3.0.0"));
        assert!(is_peer_protocol_compatible("3.0.99"));
    }

    #[test]
    fn rejects_older_than_n_minus_one() {
        assert!(!is_peer_protocol_compatible("2.9.0"));
        // 2.x peers send unauthenticated frames; they must never be accepted.
        assert!(!is_peer_protocol_compatible("2.0.0"));
    }

    #[test]
    fn rejects_newer_minor_or_major() {
        assert!(!is_peer_protocol_compatible("3.1.0"));
        assert!(!is_peer_protocol_compatible("4.0.0"));
    }

    #[test]
    fn additions_need_a_peer_that_knows_them() {
        assert!(!knows_additions("3.0.0"));
        assert!(knows_additions("3.0.1"));
        assert!(knows_additions("3.0.12"));
        for refused in ["2.9.9", "3.1.0", "4.0.1", "3.0", "3.0.x", ""] {
            assert!(!knows_additions(refused), "{refused}");
        }
    }

    #[test]
    fn rejects_invalid_format() {
        assert!(!is_peer_protocol_compatible("1.1"));
        assert!(!is_peer_protocol_compatible("v1.1.0"));
        assert!(!is_peer_protocol_compatible("foo"));
    }
}
