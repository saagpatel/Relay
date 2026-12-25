//! Asks a server which address and port this socket is seen at from outside.
//!
//! The question and the answer use the standard STUN format (RFC 8489, Binding
//! only, IPv4 only). It must be asked from the very socket that QUIC will use,
//! because a home router gives every socket its own outside port.
//!
//! The answer is a hint and no more. It is plain UDP, so the server or anybody on the way can make
//! it say any address. Whoever uses it has to check it first.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::time::{sleep, timeout};

const COOKIE: u32 = 0x2112_a442;
const HEADER_BYTES: usize = 20;
const BINDING_REQUEST: [u8; 2] = [0x00, 0x01];
const BINDING_SUCCESS: [u8; 2] = [0x01, 0x01];
const MAPPED_ADDRESS: [u8; 2] = [0x00, 0x01];
const XOR_MAPPED_ADDRESS: [u8; 2] = [0x00, 0x20];
const IPV4: u8 = 1;
/// A question or its answer may get lost, so it is asked again this often. The
/// server answers one home at most 10 times a second.
const ASK_EVERY: Duration = Duration::from_millis(250);

/// What fits into one IPv4 packet with a UDP header.
const LONGEST_DATAGRAM: usize = 65_507;

type Number = [u8; 12];

fn request(number: &Number) -> [u8; HEADER_BYTES] {
    let mut packet = [0; HEADER_BYTES];
    packet[..2].copy_from_slice(&BINDING_REQUEST);
    packet[4..8].copy_from_slice(&COOKIE.to_be_bytes());
    packet[8..].copy_from_slice(number);
    packet
}

/// The address in an answer to `number`, or None for anything else.
fn read_reply(packet: &[u8], number: &Number) -> Option<SocketAddrV4> {
    let (header, mut rest) = packet.split_at_checked(HEADER_BYTES)?;
    let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
    if header[..2] != BINDING_SUCCESS
        || header[4..8] != COOKIE.to_be_bytes()
        || header[8..] != number[..]
        || length != rest.len()
    {
        return None;
    }
    let mut address = None;
    while !rest.is_empty() {
        let [a, b, c, d, after @ ..] = rest else {
            return None;
        };
        let length = usize::from(u16::from_be_bytes([*c, *d]));
        let value = after.get(..length)?;
        match [*a, *b] {
            // The first one counts.
            XOR_MAPPED_ADDRESS if address.is_none() => {
                // The port and the address are mixed with the cookie.
                let [_, IPV4, p0, p1, ip @ ..] = value else {
                    return None;
                };
                let port = u16::from_be_bytes([*p0, *p1]) ^ (COOKIE >> 16) as u16;
                let ip = u32::from_be_bytes(ip.try_into().ok()?) ^ COOKIE;
                address = Some(SocketAddrV4::new(Ipv4Addr::from(ip), port));
            }
            XOR_MAPPED_ADDRESS | MAPPED_ADDRESS | [0x80..=0xff, _] => {}
            // It has to be understood, and is not.
            _ => return None,
        }
        // Attributes are padded to four bytes.
        rest = after.get(length.next_multiple_of(4)..)?;
    }
    address
}

/// Asks `server` from `socket`, for at most `limit`. Packets from anyone else
/// and anything that is not the answer are ignored.
pub async fn outside_address(
    socket: &UdpSocket,
    server: SocketAddrV4,
    limit: Duration,
) -> Option<SocketAddrV4> {
    let number: Number = rand::random();
    let ask = async {
        loop {
            // One that fails counts as lost.
            socket.send_to(&request(&number), server).await.ok();
            sleep(ASK_EVERY).await;
        }
    };
    let listen = async {
        // A longer one would be cut without a word, and could then pass for a whole one.
        let mut packet = vec![0; LONGEST_DATAGRAM];
        loop {
            match socket.recv_from(&mut packet).await {
                Ok((size, from)) if from == server.into() => {
                    if let Some(address) = read_reply(&packet[..size], &number) {
                        return address;
                    }
                }
                Ok(_) => {}
                // One failed read says nothing about the next. Windows, for one,
                // reports a packet that is too long that way.
                Err(_) => sleep(Duration::from_millis(5)).await,
            }
        }
    };
    timeout(limit, async {
        tokio::select! {
            address = listen => address,
            () = ask => unreachable!("it asks until the answer is there"),
        }
    })
    .await
    .ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use tokio::time::Instant;

    use super::*;

    // Values from the published STUN test vectors (RFC 5769, sections 2.2 and 2.3).
    const NUMBER: Number = [
        0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
    ];
    const V4: [u8; 12] = [
        0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43,
    ];
    const V6: [u8; 24] = [
        0x00, 0x20, 0x00, 0x14, 0x00, 0x02, 0xa1, 0x47, 0x01, 0x13, 0xa9, 0xfa, 0xa5, 0xd3, 0xf1,
        0x79, 0xbc, 0x25, 0xf4, 0xb5, 0xbe, 0xd2, 0xb9, 0xd9,
    ];
    /// SOFTWARE "test vector", padded, as real servers put it first.
    const SOFTWARE: [u8; 16] = *b"\x80\x22\x00\x0btest vector ";

    /// The answer that a server gives when it sees `address`.
    pub(crate) fn reply(number: &[u8], address: SocketAddrV4) -> Vec<u8> {
        let port = address.port() ^ (COOKIE >> 16) as u16;
        let ip = u32::from(*address.ip()) ^ COOKIE;
        let mut attribute = vec![0, 0x20, 0, 8, 0, IPV4];
        attribute.extend(port.to_be_bytes());
        attribute.extend(ip.to_be_bytes());
        packet(number, &[&attribute])
    }

    fn packet(number: &[u8], attributes: &[&[u8]]) -> Vec<u8> {
        let body = attributes.concat();
        let mut packet = request(number.try_into().unwrap()).to_vec();
        packet[..2].copy_from_slice(&BINDING_SUCCESS);
        packet[2..4].copy_from_slice(&(body.len() as u16).to_be_bytes());
        packet.extend(body);
        packet
    }

    #[test]
    fn it_reads_the_published_answers() {
        let v4 = Some("192.0.2.1:32853".parse().unwrap());
        assert_eq!(read_reply(&packet(&NUMBER, &[&V4]), &NUMBER), v4);
        assert_eq!(read_reply(&packet(&NUMBER, &[&SOFTWARE, &V4]), &NUMBER), v4);
    }

    #[test]
    fn it_refuses_everything_else() {
        let good = packet(&NUMBER, &[&SOFTWARE, &V4]);
        for cut in 0..good.len() {
            assert_eq!(read_reply(&good[..cut], &NUMBER), None, "cut at {cut}");
        }
        assert_eq!(read_reply(&good, &[7; 12]), None, "to another question");
        assert_eq!(read_reply(&request(&NUMBER), &NUMBER), None, "a question");
        for at in [0, 4] {
            let mut changed = good.clone();
            changed[at] ^= 1;
            assert_eq!(read_reply(&changed, &NUMBER), None, "byte {at}");
        }
        for body in [
            &[][..],
            &SOFTWARE,
            &V6,
            &[0x00, 0x20, 0xff, 0xff],
            &[0x00, 0x20, 0x00, 0x00],
            &[0x00, 0x20, 0x00, 0x04, 0, 1, 0, 0],
            &[0x80],
            &[&V4[..], &[0x80]].concat(),
            &[&V4[..], &[0x7f, 0xff, 0x00, 0x00]].concat(),
        ] {
            assert_eq!(read_reply(&packet(&NUMBER, &[body]), &NUMBER), None);
        }
    }

    async fn socket() -> (UdpSocket, SocketAddrV4) {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap().to_string();
        (socket, address.parse().unwrap())
    }

    #[tokio::test]
    async fn it_asks_again_and_believes_only_the_server() {
        let ((client, home), (server, place)) = (socket().await, socket().await);
        let (stranger, _) = socket().await;
        let answering = async {
            let mut question = [0; 64];
            server.recv_from(&mut question).await.unwrap(); // this one "gets lost"
            let (size, _) = server.recv_from(&mut question).await.unwrap();
            assert_eq!(size, HEADER_BYTES);
            let [wrong, right] = ["192.0.2.1:1111", "192.0.2.1:2222"]
                .map(|address| reply(&question[8..20], address.parse().unwrap()));
            stranger.send_to(&wrong, home).await.unwrap();
            server.send_to(b"noise", home).await.unwrap();
            server.send_to(&right, home).await.unwrap();
        };
        let asking = outside_address(&client, place, Duration::from_secs(5));
        let both = async { tokio::join!(asking, answering) };
        let done = timeout(Duration::from_secs(8), both).await;
        let (found, ()) = done.expect("it asked only once");
        assert_eq!(found, Some("192.0.2.1:2222".parse().unwrap()));
    }

    /// Neither a long answer nor one with something after its end is cut to fit,
    /// though what comes after is well formed.
    #[tokio::test]
    async fn an_answer_is_taken_whole_or_not_at_all() {
        let long = [&[0x80, 0x22, 0x20, 0x00][..], &[b'x'; 0x2000]].concat();
        let address = "192.0.2.1:2222".parse().unwrap();
        for (after, expected) in [(&[][..], Some(address)), (&[0x80, 0x22, 0, 0][..], None)] {
            let ((client, home), (server, place)) = (socket().await, socket().await);
            let answering = async {
                let mut question = [0; 64];
                server.recv_from(&mut question).await.unwrap();
                let number = &question[8..20];
                let known = &reply(number, address)[HEADER_BYTES..];
                let answer = [&packet(number, &[&long, known])[..], after].concat();
                server.send_to(&answer, home).await.unwrap();
            };
            let asking = outside_address(&client, place, Duration::from_millis(700));
            let (found, ()) = tokio::join!(asking, answering);
            assert_eq!(found, expected);
        }
    }

    #[tokio::test]
    async fn silence_ends_at_the_limit() {
        let ((client, _), (_silent, place)) = (socket().await, socket().await);
        let limit = Duration::from_millis(400);
        let start = Instant::now();
        assert_eq!(outside_address(&client, place, limit).await, None);
        assert!(start.elapsed() >= limit && start.elapsed() < Duration::from_secs(5));
    }
}
