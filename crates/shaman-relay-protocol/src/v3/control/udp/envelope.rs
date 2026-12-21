//! Exact encoding and limits in unstable-3.md.
use super::*;
use ring::{aead, hmac};

pub const DATA: u8 = UDP_FORMAT << 4;
const HEADER: usize = 16;
const OVERHEAD: usize = HEADER + 16;
pub const FULL_UDP_LEN: usize = OVERHEAD + MAX_PACKET_LEN;

pub(super) fn header(wire: &[u8]) -> Option<([u8; 11], u32)> {
    match *wire.first()? {
        DATA if (OVERHEAD + 1..=OVERHEAD + MAX_PACKET_LEN).contains(&wire.len()) => (),
        echo::REQUEST..=echo::OBSERVATION | echo::REFLECT_REQUEST..=echo::REFLECT_OBSERVATION
            if wire.len() == OVERHEAD + echo::SIZE => {}
        echo::LARGE_REQUEST..=echo::LARGE_OBSERVATION if wire.len() == FULL_UDP_LEN => {}
        _ => return None,
    }
    let seq = u32::from_be_bytes(wire[12..HEADER].try_into().ok()?);
    if !(1..=PACKET_LIMIT).contains(&seq) {
        return None;
    }
    Some((wire[1..12].try_into().ok()?, seq))
}

pub(super) struct Binding<'a> {
    pub address: &'a str,
    pub identity: Fingerprint,
    pub owner: &'a Recovery,
}

fn derive(seed: Token<32>, parts: &[&[u8]]) -> Token<32> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, &seed.0);
    let mut mac = hmac::Context::with_key(&key);
    for part in parts {
        mac.update(part);
    }
    Token(mac.sign().as_ref().try_into().unwrap())
}

impl Binding<'_> {
    fn context(&self, grant: &Credentials, direction: u8) -> Vec<u8> {
        let mut bytes = VERSION.to_string().into_bytes();
        bytes.push(0);
        bytes.extend(self.address.as_bytes());
        bytes.push(0);
        bytes.extend(self.identity.as_bytes());
        bytes.extend(self.owner.association.0);
        bytes.push(match self.owner.leg {
            Leg::Caller => 0,
            Leg::Serving => 1,
        });
        bytes.extend(self.owner.generation.get().to_be_bytes());
        bytes.extend([grant.format, DATA, direction]);
        bytes.extend(grant.serial.get().to_be_bytes());
        bytes.extend(grant.expires_unix_seconds.get().to_be_bytes());
        bytes.extend(grant.host.as_bytes());
        bytes.push(0);
        bytes.extend(grant.port.get().to_be_bytes());
        bytes.extend(grant.route.0);
        bytes
    }

    // Stable account and opposite identity are relay-private. Bind them
    // before distributing the two seeds on the proven TLS socket.
    pub fn bind_seeds(&self, grant: &mut Credentials, account: i64, peer: Fingerprint) {
        let (caller, serving) = match self.owner.leg {
            Leg::Caller => (self.identity, peer),
            Leg::Serving => (peer, self.identity),
        };
        let bind = |seed, direction| {
            derive(
                seed,
                &[
                    b"shaman udp grant\0",
                    &account.to_be_bytes(),
                    caller.as_bytes(),
                    serving.as_bytes(),
                    &self.context(grant, direction),
                ],
            )
        };
        (grant.to_relay, grant.to_endpoint) = (bind(grant.to_relay, 0), bind(grant.to_endpoint, 1));
    }

    pub fn ciphers(&self, grant: &Credentials) -> [Cipher; 2] {
        let cipher = |seed, direction| {
            let key = derive(
                seed,
                &[b"shaman udp data\0", &self.context(grant, direction)],
            );
            let unbound =
                aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &key.0).expect("32 byte key");
            Cipher(aead::LessSafeKey::new(unbound))
        };
        [cipher(grant.to_relay, 0), cipher(grant.to_endpoint, 1)]
    }
}

pub(super) struct Cipher(aead::LessSafeKey);

fn nonce(seq: u32) -> aead::Nonce {
    let mut bytes = [0; 12];
    bytes[8..].copy_from_slice(&seq.to_be_bytes());
    aead::Nonce::assume_unique_for_key(bytes)
}

impl Cipher {
    pub fn seal(&self, kind: u8, route: [u8; 11], seq: u32, data: &[u8]) -> Vec<u8> {
        let mut wire = Vec::with_capacity(data.len() + OVERHEAD);
        wire.push(kind);
        wire.extend(route);
        wire.extend(seq.to_be_bytes());
        wire.extend(data);
        let (aad, payload) = wire.split_at_mut(HEADER);
        let tag = self
            .0
            .seal_in_place_separate_tag(nonce(seq), aead::Aad::from(aad), payload)
            .expect("bounded datagram");
        wire.extend(tag.as_ref());
        wire
    }

    pub fn open(&self, wire: &[u8], seq: u32) -> Option<Vec<u8>> {
        let (aad, ciphertext) = wire.split_at(HEADER);
        let mut data = ciphertext.to_vec();
        let len = self
            .0
            .open_in_place(nonce(seq), aead::Aad::from(aad), &mut data)
            .ok()?
            .len();
        data.truncate(len);
        Some(data)
    }
}
