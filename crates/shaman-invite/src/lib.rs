//! Invite codecs and local preview. Transport and token generation live in shaman-pairing.
pub mod direct_hostname;
pub mod invite_v2;

/// Maximum characters in a peer name or suggested display name.
pub const MAX_PEER_NAME_CHARS: usize = 64;

#[cfg(feature = "qrcode")]
pub mod qr;
