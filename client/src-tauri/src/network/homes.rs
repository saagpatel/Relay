//! What two homes tell each other so that they can connect directly: the one
//! address and port at which each is seen from outside, sealed for the other.

use std::net::{Ipv4Addr, SocketAddrV4};

use base64::prelude::*;

use crate::crypto::aes_gcm::{ChunkDecryptor, ChunkEncryptor};
use crate::crypto::session_keys::{Role, SessionKeys};
use crate::error::AppResult;

/// Associated data for the address that `role` sends.
fn address_aad(role: Role) -> Vec<u8> {
    [&b"relay/3.0.0 outside address "[..], role.label()].concat()
}

/// The address as text for a signaling message.
pub fn seal(address: SocketAddrV4, keys: &SessionKeys, role: Role) -> AppResult<String> {
    let mut plain = address.ip().octets().to_vec();
    plain.extend(address.port().to_be_bytes());
    let sealer = ChunkEncryptor::new(&keys.send, 0)?;
    let (sealed, nonce) = sealer.encrypt_one(&plain, &address_aad(role))?;
    Ok(BASE64_STANDARD.encode([&nonce[..], &sealed].concat()))
}

/// The other side's address, or None if the text is not one from the person
/// with the code. `role` is this side's. It can be any address at all, also one
/// inside a home: whoever uses it has to check it first.
pub fn unseal(text: &str, keys: &SessionKeys, role: Role) -> Option<SocketAddrV4> {
    let packed = BASE64_STANDARD.decode(text).ok()?;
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

    fn keys(shared: u8, role: Role) -> SessionKeys {
        SessionKeys::derive(&[shared; 32], role).unwrap()
    }

    #[test]
    fn only_the_other_side_can_open_an_address() {
        let (sender, receiver) = (Role::Sender, Role::Receiver);
        let address = "203.0.113.9:40001".parse().unwrap();
        let sealed = seal(address, &keys(1, sender), sender).unwrap();
        assert_eq!(unseal(&sealed, &keys(1, receiver), receiver), Some(address));
        // another code, and our own address sent back to us
        assert_eq!(unseal(&sealed, &keys(2, receiver), receiver), None);
        assert_eq!(unseal(&sealed, &keys(1, sender), sender), None);
    }

    #[test]
    fn anything_else_is_no_address() {
        let (sender, receiver) = (Role::Sender, Role::Receiver);
        let ours = keys(1, receiver);
        let address = "203.0.113.9:40001".parse().unwrap();
        let sealed = seal(address, &keys(1, sender), sender).unwrap();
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
            let sealer = ChunkEncryptor::new(&keys(1, sender).send, 0).unwrap();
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
