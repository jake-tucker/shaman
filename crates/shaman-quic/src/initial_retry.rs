//! Fixed QUIC v1 Initial packet protection (RFC 9001 Section 5.2) and Retry
//! packet integrity (RFC 9001 Section 5.8), kept strictly separate from
//! negotiated TLS 1.3 cipher suites.

use bytes::BytesMut;
use noq_proto::{
    ConnectionId, PathId, Side,
    crypto::{self, CryptoError, HeaderKey, KeyPair, Keys, UnsupportedVersion},
};
use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use rustls::quic::{HeaderProtectionKey, PacketKey, Suite, Version};

/// QUIC version 1 wire identifier (RFC 9000 Section 15).
pub const QUIC_V1_VERSION: u32 = 0x0000_0001;

/// Fixed RFC 9001 Section 5.8 QUIC v1 Retry Integrity AEAD_AES_128_GCM key.
const RETRY_INTEGRITY_KEY_V1: [u8; 16] = [
    0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8, 0x4e,
];

/// Fixed RFC 9001 Section 5.8 QUIC v1 Retry Integrity AEAD_AES_128_GCM nonce.
const RETRY_INTEGRITY_NONCE_V1: [u8; 12] = [
    0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb,
];

/// Accepts QUIC v1 (`0x0000_0001`) alone, rejecting draft and unknown versions.
pub fn interpret_quic_v1(version: u32) -> Result<Version, UnsupportedVersion> {
    match version {
        QUIC_V1_VERSION => Ok(Version::V1),
        _ => Err(UnsupportedVersion),
    }
}

/// Returns the fixed RFC 9001 Section 5.2 `TLS13_AES_128_GCM_SHA256` QUIC v1
/// Initial protection suite from `ring`.
///
/// This suite is used exclusively for QUIC v1 Initial packet protection and is
/// never added to Shaman's negotiated TLS 1.3 `CryptoProvider::cipher_suites`.
pub fn quic_v1_initial_suite() -> Suite {
    rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256
        .tls13()
        .expect("ring TLS13_AES_128_GCM_SHA256 is a TLS 1.3 cipher suite")
        .quic_suite()
        .expect("ring TLS13_AES_128_GCM_SHA256 supports QUIC key derivation")
}

/// Derives QUIC v1 Initial header and packet keys for `dst_cid` and `side`
/// using the separately supplied fixed Initial suite.
pub(crate) fn derive_initial_keys(dst_cid: ConnectionId, side: Side, suite: &Suite) -> Keys {
    let rustls_side = match side {
        Side::Client => rustls::Side::Client,
        Side::Server => rustls::Side::Server,
    };
    let keys = suite.keys(&dst_cid, rustls_side, Version::V1);
    wrap_rustls_keys(keys)
}

/// Computes the 16-byte RFC 9001 Section 5.8 QUIC v1 Retry Integrity Tag over
/// the Retry Pseudo-Packet (`ODCID length || ODCID || packet`) using `ring`'s
/// `AES_128_GCM` independently of negotiated TLS cipher suites.
pub fn quic_v1_retry_tag(orig_dst_cid: &ConnectionId, packet: &[u8]) -> [u8; 16] {
    let pseudo_packet = build_retry_pseudo_packet(orig_dst_cid, packet);
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_128_GCM, &RETRY_INTEGRITY_KEY_V1)
            .expect("fixed RFC 9001 Retry integrity key is 16 bytes"),
    );
    let nonce = Nonce::assume_unique_for_key(RETRY_INTEGRITY_NONCE_V1);
    let tag = key
        .seal_in_place_separate_tag(nonce, Aad::from(&pseudo_packet), &mut [])
        .expect("empty Retry plaintext with 128-bit GCM key cannot exceed AEAD limit");
    let mut out = [0u8; 16];
    out.copy_from_slice(tag.as_ref());
    out
}

/// Verifies the 16-byte RFC 9001 Section 5.8 QUIC v1 Retry Integrity Tag on an
/// incoming Retry packet using `ring`'s `AES_128_GCM`.
pub fn verify_quic_v1_retry_tag(
    orig_dst_cid: &ConnectionId,
    header: &[u8],
    payload: &[u8],
) -> bool {
    if payload.len() < 16 {
        return false;
    }
    let (body, tag) = payload.split_at(payload.len() - 16);
    let mut pseudo_packet = Vec::with_capacity(1 + orig_dst_cid.len() + header.len() + body.len());
    pseudo_packet.push(orig_dst_cid.len() as u8);
    pseudo_packet.extend_from_slice(orig_dst_cid);
    pseudo_packet.extend_from_slice(header);
    pseudo_packet.extend_from_slice(body);

    let key = LessSafeKey::new(
        UnboundKey::new(&AES_128_GCM, &RETRY_INTEGRITY_KEY_V1)
            .expect("fixed RFC 9001 Retry integrity key is 16 bytes"),
    );
    let nonce = Nonce::assume_unique_for_key(RETRY_INTEGRITY_NONCE_V1);
    let mut tag_buf = [0u8; 16];
    tag_buf.copy_from_slice(tag);
    key.open_in_place(nonce, Aad::from(&pseudo_packet), &mut tag_buf)
        .is_ok()
}

fn build_retry_pseudo_packet(orig_dst_cid: &ConnectionId, packet: &[u8]) -> Vec<u8> {
    let mut pseudo_packet = Vec::with_capacity(1 + orig_dst_cid.len() + packet.len());
    pseudo_packet.push(orig_dst_cid.len() as u8);
    pseudo_packet.extend_from_slice(orig_dst_cid);
    pseudo_packet.extend_from_slice(packet);
    pseudo_packet
}

pub(crate) fn wrap_rustls_keys(keys: rustls::quic::Keys) -> Keys {
    Keys {
        header: KeyPair {
            local: Box::new(RustlsHeaderKey(keys.local.header)),
            remote: Box::new(RustlsHeaderKey(keys.remote.header)),
        },
        packet: KeyPair {
            local: Box::new(RustlsPacketKey(keys.local.packet)),
            remote: Box::new(RustlsPacketKey(keys.remote.packet)),
        },
    }
}

pub(crate) fn wrap_rustls_packet_keys(
    keys: rustls::quic::PacketKeySet,
) -> KeyPair<Box<dyn crypto::PacketKey>> {
    KeyPair {
        local: Box::new(RustlsPacketKey(keys.local)),
        remote: Box::new(RustlsPacketKey(keys.remote)),
    }
}

struct RustlsHeaderKey(Box<dyn HeaderProtectionKey>);

impl HeaderKey for RustlsHeaderKey {
    fn decrypt(&self, pn_offset: usize, packet: &mut [u8]) {
        let (header, sample) = packet.split_at_mut(pn_offset + 4);
        let (first, rest) = header.split_at_mut(1);
        let pn_end = Ord::min(pn_offset + 3, rest.len());
        self.0
            .decrypt_in_place(
                &sample[..self.sample_size()],
                &mut first[0],
                &mut rest[pn_offset - 1..pn_end],
            )
            .expect("QUIC header protection sample and packet number lengths are validated by noq-proto");
    }

    fn encrypt(&self, pn_offset: usize, packet: &mut [u8]) {
        let (header, sample) = packet.split_at_mut(pn_offset + 4);
        let (first, rest) = header.split_at_mut(1);
        let pn_end = Ord::min(pn_offset + 3, rest.len());
        self.0
            .encrypt_in_place(
                &sample[..self.sample_size()],
                &mut first[0],
                &mut rest[pn_offset - 1..pn_end],
            )
            .expect("QUIC header protection sample and packet number lengths are validated by noq-proto");
    }

    fn sample_size(&self) -> usize {
        self.0.sample_len()
    }
}

struct RustlsPacketKey(Box<dyn PacketKey>);

impl crypto::PacketKey for RustlsPacketKey {
    fn encrypt(&self, path_id: PathId, packet: u64, buf: &mut [u8], header_len: usize) {
        let (header, payload_tag) = buf.split_at_mut(header_len);
        let (payload, tag_storage) = payload_tag.split_at_mut(payload_tag.len() - self.tag_len());
        let tag = self
            .0
            .encrypt_in_place_for_path(path_id.as_u32(), packet, header, payload)
            .expect("QUIC packet payload fits within AEAD length bounds");
        tag_storage.copy_from_slice(tag.as_ref());
    }

    fn decrypt(
        &self,
        path_id: PathId,
        packet: u64,
        header: &[u8],
        payload: &mut BytesMut,
    ) -> Result<(), CryptoError> {
        let plain = self
            .0
            .decrypt_in_place_for_path(path_id.as_u32(), packet, header, payload.as_mut())
            .map_err(|_| CryptoError)?;
        let plain_len = plain.len();
        payload.truncate(plain_len);
        Ok(())
    }

    fn tag_len(&self) -> usize {
        self.0.tag_len()
    }

    fn confidentiality_limit(&self) -> u64 {
        self.0.confidentiality_limit()
    }

    fn integrity_limit(&self) -> u64 {
        self.0.integrity_limit()
    }
}
