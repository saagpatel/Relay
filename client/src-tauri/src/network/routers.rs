//! Pretend homes behind pretend routers, so that direct connections between
//! homes can be tested on one computer with the real QUIC code. Test code only.
//!
//! Every router lets a packet in only from an address the home has sent to
//! before. They differ in one habit, and that habit decides whether two homes
//! can meet: which outside port a home's socket gets.
//!
//! What real networks also do and these do not: lose, delay or reorder packets,
//! or forget an opening after a while.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{ready, Context, Poll};

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Habit {
    /// One outside port for a socket, whoever it talks to. Most homes.
    Friendly,
    /// A new outside port for every address it talks to. Phones, large offices.
    Blocking,
    /// Lets nothing in, so whoever is there starts a handshake and never goes on.
    Deaf,
}

/// Where the server is that tells a socket its outside address.
const SERVER: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 1), 3478);

/// An outside port, whose it is, and to whom packets left through it.
struct Door {
    inside: SocketAddrV4,
    /// For a blocking router: the only address that this port is for.
    toward: Option<SocketAddrV4>,
    sent_to: HashSet<SocketAddrV4>,
}

struct Home {
    outside: Ipv4Addr,
    habit: Habit,
    doors: Vec<Door>,
    computers: HashMap<SocketAddrV4, UnboundedSender<Packet>>,
}

const FIRST_PORT: u16 = 40_001;

impl Home {
    /// Lets a packet out and says where it comes from, seen from outside.
    fn out(&mut self, inside: SocketAddrV4, to: SocketAddrV4) -> SocketAddrV4 {
        let toward = (self.habit == Habit::Blocking).then_some(to);
        let known = |d: &Door| d.inside == inside && d.toward == toward;
        let at = self.doors.iter().position(known).unwrap_or_else(|| {
            self.doors.push(Door {
                inside,
                toward,
                sent_to: HashSet::new(),
            });
            self.doors.len() - 1
        });
        self.doors[at].sent_to.insert(to);
        SocketAddrV4::new(self.outside, FIRST_PORT + at as u16)
    }

    /// The computer that gets a packet from outside, if any does.
    fn back_in(&self, port: u16, from: SocketAddrV4) -> Option<SocketAddrV4> {
        if self.habit == Habit::Deaf {
            return None;
        }
        let door = self.doors.get(usize::from(port.checked_sub(FIRST_PORT)?))?;
        door.sent_to.contains(&from).then_some(door.inside)
    }
}

type Packet = (SocketAddrV4, Vec<u8>);

#[derive(Default)]
pub struct World(Mutex<Vec<Home>>);

impl World {
    /// Adds a home and returns its number.
    pub fn home(&self, habit: Habit) -> usize {
        let mut homes = self.0.lock().unwrap();
        let number = homes.len();
        homes.push(Home {
            outside: Ipv4Addr::new(203, 0, 113, 1 + number as u8),
            habit,
            doors: Vec::new(),
            computers: HashMap::new(),
        });
        number
    }

    /// A computer in that home. Two homes may well use the same inside address.
    pub fn computer(self: &Arc<Self>, home: usize, inside: &str) -> Arc<Socket> {
        let inside = inside.parse().unwrap();
        let (sender, inbox) = unbounded_channel();
        self.0.lock().unwrap()[home]
            .computers
            .insert(inside, sender);
        Arc::new(Socket {
            world: self.clone(),
            home,
            inside,
            inbox: Mutex::new(inbox),
        })
    }

    fn send(&self, home: usize, inside: SocketAddrV4, to: SocketAddrV4, bytes: &[u8]) {
        let mut homes = self.0.lock().unwrap();
        if let Some(neighbor) = homes[home].computers.get(&to) {
            neighbor.send((inside, bytes.to_vec())).ok();
            return;
        }
        let from = homes[home].out(inside, to);
        let Some(there) = homes.iter().find(|home| home.outside == *to.ip()) else {
            return;
        };
        if let Some(inside) = there.back_in(to.port(), from) {
            there.computers[&inside].send((from, bytes.to_vec())).ok();
        }
    }
}

pub struct Socket {
    world: Arc<World>,
    home: usize,
    inside: SocketAddrV4,
    inbox: Mutex<UnboundedReceiver<Packet>>,
}

impl Socket {
    /// What the server answers when this socket asks for its outside address.
    pub fn seen_from_outside(&self) -> SocketAddrV4 {
        self.world.0.lock().unwrap()[self.home].out(self.inside, SERVER)
    }
}

impl fmt::Debug for Socket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pretend socket {}", self.inside)
    }
}

#[derive(Debug)]
struct AlwaysReady;

impl UdpPoller for AlwaysReady {
    fn poll_writable(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(AlwaysReady)
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let SocketAddr::V4(to) = transmit.destination else {
            return Err(io::ErrorKind::AddrNotAvailable.into());
        };
        self.world
            .send(self.home, self.inside, to, transmit.contents);
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let Some((from, bytes)) = ready!(self.inbox.lock().unwrap().poll_recv(cx)) else {
            return Poll::Ready(Err(io::ErrorKind::NotConnected.into()));
        };
        bufs[0][..bytes.len()].copy_from_slice(&bytes);
        meta[0] = RecvMeta {
            addr: from.into(),
            len: bytes.len(),
            stride: bytes.len(),
            ecn: None,
            dst_ip: None,
        };
        Poll::Ready(Ok(1))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.inside.into())
    }
}

mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;
    use crate::network::lock::KxPolicy;
    use crate::network::quic::QuicEndpoint;

    /// Long enough for the second try of a first packet that came too early.
    const LIMIT: Duration = Duration::from_secs(3);

    /// Whether a sender and a receiver in two homes get a connection, and the
    /// same one: a word is sent over it.
    async fn they_meet(one: Habit, two: Habit, sender_knocks: bool) -> bool {
        let world = Arc::new(World::default());
        // Both homes use the same inside address, as homes do.
        let [sender_at, receiver_at] =
            [one, two].map(|habit| world.computer(world.home(habit), "192.168.1.20:50000"));
        let [sender_seen, receiver_seen] =
            [&sender_at, &receiver_at].map(|socket| socket.seen_from_outside());
        let sender = QuicEndpoint::on_pretend_socket(sender_at, KxPolicy::Preferred).unwrap();
        let receiver = QuicEndpoint::on_pretend_socket(receiver_at, KxPolicy::Preferred).unwrap();
        let (pin, receiver_pin) = (sender.cert_fingerprint(), receiver.cert_fingerprint());
        sender.pin_peer(receiver_pin).unwrap();

        let accept = async {
            if sender_knocks {
                let peer = receiver_seen.into();
                sender.accept_peer_behind_router(peer).await
            } else {
                sender.accept_peer_with_lock().await
            }
        };
        let connect = receiver.connect_with_lock(sender_seen.into(), pin);
        let (accepted, connected) = tokio::join!(timeout(LIMIT, accept), timeout(LIMIT, connect));
        let (Ok(accepted), Ok(connected)) = (accepted, connected) else {
            return false;
        };
        let ((accepted, lock), (connected, same_lock)) = (accepted.unwrap(), connected.unwrap());
        assert_eq!(lock, same_lock);
        let word = async {
            let mut out = accepted.open_uni().await.unwrap();
            out.write_all(b"a word").await.unwrap();
            out.finish().unwrap();
            let mut word = connected.accept_uni().await.unwrap();
            word.read_to_end(64).await.unwrap()
        };
        let word = timeout(LIMIT, word).await;
        assert_eq!(word.expect("not the same connection"), b"a word");
        true
    }

    #[tokio::test]
    async fn two_friendly_homes_meet() {
        assert!(they_meet(Habit::Friendly, Habit::Friendly, true).await);
    }

    /// Why the sender must send, too: otherwise its own router stays shut.
    #[tokio::test]
    async fn friendly_homes_do_not_meet_when_the_sender_only_waits() {
        assert!(!they_meet(Habit::Friendly, Habit::Friendly, false).await);
    }

    #[tokio::test]
    async fn one_blocking_home_is_enough_to_need_the_relay() {
        let (friendly, blocking) = (Habit::Friendly, Habit::Blocking);
        let (one, two, both) = tokio::join!(
            they_meet(friendly, blocking, true),
            they_meet(blocking, friendly, true),
            they_meet(blocking, blocking, true),
        );
        assert_eq!([one, two, both], [false; 3]);
    }

    /// The sender was told a wrong address. From there one handshake after another
    /// comes in and goes silent, before the receiver in the same home connects.
    #[tokio::test]
    async fn a_stranger_at_a_wrong_address_does_not_keep_the_receiver_out() {
        for policy in [KxPolicy::Preferred, KxPolicy::PostQuantumOnly] {
            let world = Arc::new(World::default());
            let (home, elsewhere) = (world.home(Habit::Friendly), world.home(Habit::Deaf));
            let [sender_at, receiver_at, stranger_at] = [
                (home, "192.168.1.20:50000"),
                (home, "192.168.1.31:50000"),
                (elsewhere, "192.168.1.20:50000"),
            ]
            .map(|(home, inside)| world.computer(home, inside));
            let [door, wrong] = [&sender_at, &stranger_at].map(|at| at.seen_from_outside().into());
            let [sender, receiver, stranger] = [sender_at, receiver_at, stranger_at]
                .map(|at| Arc::new(QuicEndpoint::on_pretend_socket(at, policy).unwrap()));
            let (pin, receiver_pin) = (sender.cert_fingerprint(), receiver.cert_fingerprint());
            sender.pin_peer(receiver_pin).unwrap();
            let knocking = tokio::spawn(async move {
                loop {
                    let stranger = stranger.clone();
                    tokio::spawn(async move { stranger.connect(door, pin).await.ok() });
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            });
            let accept = sender.accept_peer_behind_router(wrong);
            let connect = async {
                tokio::time::sleep(Duration::from_millis(700)).await;
                let there = "192.168.1.20:50000".parse().unwrap();
                timeout(LIMIT, receiver.connect_with_lock(there, pin)).await
            };
            let (accepted, connected) = tokio::join!(timeout(LIMIT * 2, accept), connect);
            knocking.abort();
            assert!(connected.is_ok_and(|c| c.is_ok()), "{policy:?}");
            assert!(accepted.is_ok_and(|a| a.is_ok()), "{policy:?}");
        }
    }

    /// Only the pinned peer, though the other one is where it is said to be, and
    /// though somebody tries to pin that one in the meantime.
    #[tokio::test]
    async fn the_pin_decides_who_is_accepted_and_has_to_be_there() {
        let world = Arc::new(World::default());
        let [sender, other] = [0, 1].map(|_| {
            let socket = world.computer(world.home(Habit::Friendly), "192.168.1.20:50000");
            let seen = SocketAddr::from(socket.seen_from_outside());
            (
                QuicEndpoint::on_pretend_socket(socket, KxPolicy::Preferred).unwrap(),
                seen,
            )
        });
        let unpinned = timeout(LIMIT, sender.0.accept_peer_behind_router(other.1)).await;
        assert!(unpinned.expect("it waited").is_err());
        sender.0.pin_peer([7; 32]).unwrap();
        let accept = timeout(LIMIT, sender.0.accept_peer_behind_router(other.1));
        let connect = async {
            sender.0.pin_peer([7; 32]).unwrap();
            assert!(sender.0.pin_peer(other.0.cert_fingerprint()).is_err());
            let connect = other.0.connect(sender.1, sender.0.cert_fingerprint());
            timeout(LIMIT, connect).await
        };
        let (accepted, _) = tokio::join!(accept, connect);
        assert!(accepted.is_err(), "it took another peer");
    }
}
