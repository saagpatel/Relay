//! What two homes tell each other so that they can connect directly: the one
//! address and port at which each is seen from outside, sealed for the other.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use base64::prelude::*;
use tokio::net::UdpSocket;
use tokio_tungstenite::tungstenite::http::Uri;
use tracing::info;

use crate::crypto::aes_gcm::{ChunkDecryptor, ChunkEncryptor};
use crate::crypto::session_keys::{Role, SessionKeys};
use crate::error::{AppError, AppResult};
use crate::network::lock::KxPolicy;
use crate::network::outside::outside_address;
use crate::network::quic::QuicEndpoint;

/// The usual port for asking for an outside address (STUN).
const ADDRESS_PORT: u16 = 3478;

/// How long looking up the server and asking it may take together.
const ASK_LIMIT: Duration = Duration::from_secs(1);

/// This side's end of a direct connection, before the other side is there.
pub enum OwnEnd {
    /// An endpoint, and its outside address if that is known. Without one the
    /// other side is told nothing, and everything goes as without this module.
    Ready(Box<QuicEndpoint>, Option<SocketAddrV4>),
    /// A socket that asks for its outside address first. The question must come
    /// from the socket that QUIC will use, and QUIC then reads all its packets.
    Asks {
        socket: UdpSocket,
        /// Host and port.
        server: String,
        policy: KxPolicy,
    },
}

impl From<QuicEndpoint> for OwnEnd {
    fn from(endpoint: QuicEndpoint) -> Self {
        Self::Ready(Box::new(endpoint), None)
    }
}

impl OwnEnd {
    /// The end for a transfer that starts now.
    pub async fn open(connect_homes: bool, signal_url: &str, policy: KxPolicy) -> AppResult<Self> {
        if connect_homes {
            Self::that_asks(signal_url, policy).await
        } else {
            QuicEndpoint::with_policy(0, policy).await.map(Self::from)
        }
    }

    /// An end that will ask the machine of the signaling server, which is the
    /// one that the person chose, and never another one.
    async fn that_asks(signal_url: &str, policy: KxPolicy) -> AppResult<Self> {
        let host = signal_url.parse::<Uri>().ok();
        let host = host.as_ref().and_then(Uri::host).unwrap_or_default();
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await;
        Ok(Self::Asks {
            socket: socket.map_err(|e| AppError::Network(format!("UDP socket: {e}")))?,
            server: format!("{host}:{ADDRESS_PORT}"),
            policy,
        })
    }

    pub fn local_addr(&self) -> AppResult<SocketAddr> {
        match self {
            Self::Ready(endpoint, _) => endpoint.local_addr(),
            Self::Asks { socket, .. } => socket
                .local_addr()
                .map_err(|e| AppError::Network(e.to_string())),
        }
    }

    /// The endpoint, and the address to tell the other side. Call this when the
    /// other side is there: a router forgets a socket that is quiet for a while.
    pub async fn into_endpoint(self) -> AppResult<(QuicEndpoint, Option<SocketAddrV4>)> {
        let (socket, server, policy) = match self {
            Self::Ready(endpoint, outside) => return Ok((*endpoint, outside)),
            Self::Asks {
                socket,
                server,
                policy,
            } => (socket, server, policy),
        };
        let asking = async {
            let found = tokio::net::lookup_host(server).await.ok()?;
            let server = found.filter_map(v4).next()?;
            outside_address(&socket, server, ASK_LIMIT).await
        };
        let outside = tokio::time::timeout(ASK_LIMIT, asking).await;
        let outside = outside.ok().flatten().filter(on_the_internet);
        if outside.is_none() {
            info!("homes: the server told no outside address");
        }
        let socket = socket.into_std();
        let socket = socket.map_err(|e| AppError::Network(e.to_string()))?;
        Ok((QuicEndpoint::on_socket(socket, policy)?, outside))
    }
}

fn v4(address: SocketAddr) -> Option<SocketAddrV4> {
    match address {
        SocketAddr::V4(address) => Some(address),
        SocketAddr::V6(_) => None,
    }
}

/// Where else to try the other side if both told their outside address and seem to
/// be in two homes.
///
/// The other side is a person with the code, and could name any address to have
/// this computer send there. So it can only be one on the internet that is not
/// this home's own, and no port of a well-known service. What this home's own is,
/// the server says, or whoever changes its answer on the way: that check holds
/// only against the other side, and the two may well be in one home.
pub fn in_another_home(
    theirs: Option<SocketAddrV4>,
    ours: Option<SocketAddrV4>,
) -> Option<SocketAddr> {
    let (theirs, ours) = (theirs?, ours?);
    let other = on_the_internet(&theirs) && theirs.port() >= 1024 && theirs.ip() != ours.ip();
    other.then_some(theirs.into())
}

/// Whether a handshake from there is taken without a limit, as with the setting off:
/// from inside a home, and from where the server sees the other side.
pub fn is_open_as_ever(from: IpAddr, seen: Option<IpAddr>) -> bool {
    let inside = match from {
        IpAddr::V4(ip) => !on_the_internet(&SocketAddrV4::new(ip, 0)),
        IpAddr::V6(_) => false,
    };
    inside || Some(from) == seen
}

/// Not in a home, not this computer, not shared by a provider, not reserved.
fn on_the_internet(address: &SocketAddrV4) -> bool {
    !matches!(
        address.ip().octets(),
        [0 | 10 | 127 | 224.., ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0, _]
            | [192, 168, ..]
            | [198, 18..=19, ..]
    )
}

/// Associated data for the address that `role` sends.
fn address_aad(role: Role) -> Vec<u8> {
    [&b"relay/3.0.0 outside address "[..], role.label()].concat()
}

/// Nonce, address, port and tag, and the same as text.
const SEALED_BYTES: usize = 12 + 6 + 16;
const SEALED_CHARS: usize = 48;

/// The address as text for a signaling message. `shared` is the raw SPAKE2 output.
pub fn seal(address: SocketAddrV4, shared: &[u8; 32], role: Role) -> AppResult<String> {
    let keys = SessionKeys::derive(shared, role)?;
    let mut plain = address.ip().octets().to_vec();
    plain.extend(address.port().to_be_bytes());
    let sealer = ChunkEncryptor::new(&keys.send, 0)?;
    let (sealed, nonce) = sealer.encrypt_one(&plain, &address_aad(role))?;
    Ok(BASE64_STANDARD.encode([&nonce[..], &sealed].concat()))
}

/// The other side's address, or None if the text is not one from the person
/// with the code. `role` is this side's. It can be any address at all, also one
/// inside a home: whoever uses it has to check it first.
pub fn unseal(text: &str, shared: &[u8; 32], role: Role) -> Option<SocketAddrV4> {
    if text.len() != SEALED_CHARS {
        return None;
    }
    let packed = BASE64_STANDARD.decode(text).ok()?;
    let packed: [u8; SEALED_BYTES] = packed.try_into().ok()?;
    let keys = SessionKeys::derive(shared, role).ok()?;
    let (nonce, sealed) = packed.split_first_chunk()?;
    let plain = ChunkDecryptor::new(&keys.recv)
        .ok()?
        .decrypt_one(sealed, nonce, &address_aad(role.peer()))
        .ok()?;
    let [a, b, c, d, p0, p1] = plain.try_into().ok()?;
    let port = u16::from_be_bytes([p0, p1]);
    Some(SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::outside::tests::reply;

    /// The other side's address is used only if it is in another home.
    #[test]
    fn a_stranger_cannot_point_into_a_home_or_at_a_service() {
        let ours = Some("203.0.113.9:40001".parse().unwrap());
        let tried = |theirs: &str| in_another_home(Some(theirs.parse().unwrap()), ours).is_some();
        assert!(tried("198.51.100.7:1024"));
        for never in [
            "203.0.113.9:40002", // our own router
            "198.51.100.7:1023",
            "198.51.100.7:0",
            "0.0.0.0:50000",
            "10.0.0.5:50000",
            "100.64.0.1:50000",
            "127.0.0.1:50000",
            "169.254.1.1:50000",
            "172.17.0.2:50000",
            "192.0.0.1:50000",
            "192.168.1.1:50000",
            "198.18.0.1:50000",
            "224.0.0.251:50000",
            "255.255.255.255:50000",
        ] {
            assert!(!tried(never), "{never}");
        }
        let open = |from: &str, seen: &str| {
            is_open_as_ever(from.parse().unwrap(), Some(seen.parse().unwrap()))
        };
        assert!(open("192.168.1.31", "203.0.113.9") && open("203.0.113.9", "203.0.113.9"));
        assert!(!open("198.51.100.7", "203.0.113.9"));
        assert_eq!(in_another_home(None, ours), None);
        assert_eq!(in_another_home(ours, None), None);
    }

    /// Asks a server on this computer that says `answer` for every question.
    async fn told(answer: Option<[u8; 4]>) -> Option<SocketAddrV4> {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let place = server.local_addr().unwrap();
        let end = OwnEnd::open(true, "ws://127.0.0.1:8080", KxPolicy::Preferred);
        let mut end = end.await.unwrap();
        let port = end.local_addr().unwrap().port();
        let OwnEnd::Asks { server: asked, .. } = &mut end else {
            unreachable!()
        };
        assert_eq!(*asked, "127.0.0.1:3478");
        *asked = place.to_string();
        let answering = async {
            let mut question = [0; 64];
            loop {
                let (_, from) = server.recv_from(&mut question).await.unwrap();
                if let Some(ip) = answer {
                    let seen = SocketAddrV4::new(ip.into(), from.port());
                    let answer = reply(&question[8..20], seen);
                    server.send_to(&answer, from).await.unwrap();
                }
            }
        };
        let (endpoint, outside) = tokio::select! {
            ready = end.into_endpoint() => ready.unwrap(),
            () = answering => unreachable!(),
        };
        assert_eq!(endpoint.local_addr().unwrap().port(), port);
        assert!(outside.is_none_or(|outside| outside.port() == port));
        outside
    }

    /// The question comes from the socket that QUIC gets. An address inside a
    /// home, from a server that is in it, is of no use to anybody else.
    #[tokio::test]
    async fn an_end_knows_its_outside_address_if_the_server_tells_a_useful_one() {
        let useful = told(Some([203, 0, 113, 9])).await.unwrap();
        assert_eq!(*useful.ip(), Ipv4Addr::new(203, 0, 113, 9));
        assert_eq!(told(Some([192, 168, 1, 20])).await, None);
        let start = std::time::Instant::now();
        assert_eq!(told(None).await, None);
        assert!(start.elapsed() < ASK_LIMIT * 3);
    }

    #[tokio::test]
    async fn with_the_setting_off_nobody_is_asked() {
        let end = OwnEnd::open(false, "ws://127.0.0.1:8080", KxPolicy::Preferred);
        assert!(matches!(end.await.unwrap(), OwnEnd::Ready(_, None)));
    }

    #[test]
    fn only_the_other_side_can_open_an_address() {
        let (sender, receiver) = (Role::Sender, Role::Receiver);
        let address = "203.0.113.9:40001".parse().unwrap();
        let sealed = seal(address, &[1; 32], sender).unwrap();
        assert_eq!(unseal(&sealed, &[1; 32], receiver), Some(address));
        // another code, and our own address sent back to us
        assert_eq!(unseal(&sealed, &[2; 32], receiver), None);
        assert_eq!(unseal(&sealed, &[1; 32], sender), None);
    }

    #[test]
    fn anything_else_is_no_address() {
        let (sender, receiver) = (Role::Sender, Role::Receiver);
        let ours = [1; 32];
        let address = "203.0.113.9:40001".parse().unwrap();
        let sealed = seal(address, &[1; 32], sender).unwrap();
        for at in [0, 20, sealed.len() - 4] {
            let mut changed = sealed.clone().into_bytes();
            changed[at] = if changed[at] == b'A' { b'B' } else { b'A' };
            let changed = String::from_utf8(changed).unwrap();
            assert_eq!(unseal(&changed, &ours, receiver), None, "{at}");
        }
        for text in ["", "AAAA", &sealed[4..], &"?".repeat(sealed.len())] {
            assert_eq!(unseal(text, &ours, receiver), None);
        }
        // The same key seals certificate fingerprints, for another purpose, and
        // an address has one size only.
        let seal_other = |plain: &[u8], aad: &[u8]| {
            let theirs = SessionKeys::derive(&ours, sender).unwrap();
            let sealer = ChunkEncryptor::new(&theirs.send, 0).unwrap();
            let (sealed, nonce) = sealer.encrypt_one(plain, aad).unwrap();
            BASE64_STANDARD.encode([&nonce[..], &sealed].concat())
        };
        let fingerprint = seal_other(&[1; 6], b"relay/3.0.0 confirm sender");
        assert_eq!(unseal(&fingerprint, &ours, receiver), None);
        let own_role = seal_other(&[1; 6], &address_aad(receiver));
        assert_eq!(unseal(&own_role, &ours, receiver), None);
        let long = seal_other(&[1; 7], &address_aad(sender));
        assert_eq!(unseal(&long, &ours, receiver), None);
    }
}
