//! Live relay control contract (ADR-0122).
use crate::v2;
pub use crate::{CanonicalIdentity, TranscriptError, Version};

/// Ordered return-path hints on packet joins. Relays that do not recognize
/// these ping IDs simply echo them. Neither ID grants UDP permission.
pub const PING_PREFER_FRAMED: u64 = 0x5348_414d_414e_0001;
pub const PING_ALLOW_UDP: u64 = 0x5348_414d_414e_0002;

pub const VERSION: Version = Version::Unstable(3);
pub const SPOKEN: &[Version] = &[VERSION];

/// The same four length-prefixed fields as ADR-0115, pinned to unstable-3.
pub fn proof_message(
    version: Version,
    relay: &str,
    nonce: &[u8],
    identity: &CanonicalIdentity,
) -> Result<Vec<u8>, TranscriptError> {
    if version != VERSION {
        return Err(TranscriptError::UnsupportedVersion(version));
    }
    if relay.len() > crate::MAX_MESSAGE_LEN {
        return Err(TranscriptError::NonCanonicalRelayAddress);
    }
    v2::transcript(version, relay, nonce, identity)
}

mod control;
mod formats;
mod handshake;
pub use crate::{Account, Bytes, Fingerprint, ListedLogin, Refusal, Side};
pub use control::*;
pub use formats::*;
pub use handshake::*;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;
use v2::fingerprint_hex;

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Hello {
        #[serde(deserialize_with = "versions")]
        versions: Vec<Version>,
        #[serde(rename = "key")]
        identity: Bytes,
        #[serde(default)]
        packets: bool,
    },
    Proof {
        signature: Bytes,
    },
    BeginLogin {
        hostname: String,
    },
    Forget,
    ListLogins,
    Wait,
    Join {
        #[serde(with = "fingerprint_hex")]
        server: Fingerprint,
    },
    Accept {
        join: Token<32>,
    },
    PacketWait,
    PacketJoin {
        #[serde(with = "fingerprint_hex")]
        server: Fingerprint,
    },
    PacketAccept {
        join: Token<32>,
    },
    PacketRecover {
        recovery: Recovery,
    },
    Offer {
        formats: Formats,
    },
    Withdraw {
        format: u8,
    },
    Rekey {
        serial: NonZeroU64,
    },
    PacketRelease,
    Ping {
        id: u64,
    },
    Pong {
        id: u64,
    },
    #[serde(other)]
    Unrecognized,
}

fn parse_canonical_version(text: &str) -> Option<Version> {
    let version: Version = text.parse().ok()?;
    (version.to_string() == text).then_some(version)
}

fn versions<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Version>, D::Error> {
    Ok(Vec::<String>::deserialize(d)?
        .iter()
        .filter_map(|text| parse_canonical_version(text))
        .collect())
}

fn canonical_version<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Version, D::Error> {
    parse_canonical_version(&String::deserialize(d)?)
        .ok_or_else(|| serde::de::Error::custom("invalid relay protocol"))
}

fn random_bytes<const N: usize>() -> Result<[u8; N], Refusal> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Refusal::Unavailable)?;
    Ok(bytes)
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayMessage {
    Challenge {
        #[serde(deserialize_with = "canonical_version")]
        version: Version,
        nonce: Bytes,
        relay: String,
    },
    Proven {
        #[serde(default)]
        login: Option<Account>,
        #[serde(default)]
        packets: bool,
    },
    LoginStarted {
        verification_uri: String,
        user_code: String,
        expires_in_seconds: u64,
    },
    LoginDone {
        account: Account,
    },
    Forgotten,
    Logins {
        #[serde(deserialize_with = "v2::recognized_logins")]
        logins: Vec<ListedLogin>,
        #[serde(default)]
        cut_short: bool,
    },
    Waiting,
    Reach {
        join: Token<32>,
    },
    Joined,
    PacketWaiting,
    PacketReach {
        join: Token<32>,
    },
    PacketJoined {
        recovery: Recovery,
    },
    PacketRecovered {
        recovery: Recovery,
    },
    PacketRefused {
        reason: PacketRefusal,
    },
    PacketClosed {
        reason: CloseReason,
    },
    Select {
        formats: Formats,
        selected: Option<u8>,
    },
    Withdraw {
        format: u8,
    },
    Credentials {
        grant: Credentials,
    },
    Ping {
        id: u64,
    },
    Pong {
        id: u64,
    },
    Refused {
        refusal: Refusal,
        message: String,
    },
    #[serde(other)]
    Unrecognized,
}

/// Fixed-width opaque bytes, encoded exactly like the legacy join handle.
/// Deliberately omit Debug on control messages carrying credentials.
#[derive(Clone, Copy, Eq)]
pub struct Token<const N: usize>(pub [u8; N]);

impl<const N: usize> PartialEq for Token<N> {
    fn eq(&self, other: &Self) -> bool {
        use subtle::ConstantTimeEq;
        self.0.ct_eq(&other.0).into()
    }
}

impl<const N: usize> Serialize for Token<N> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Bytes(self.0.to_vec()).serialize(s)
    }
}
impl<'de, const N: usize> Deserialize<'de> for Token<N> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Bytes::deserialize(d)?
            .0
            .try_into()
            .map(Self)
            .map_err(|_| serde::de::Error::custom("wrong token length"))
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Leg {
    Caller,
    Serving,
}

#[derive(Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
pub struct Recovery {
    pub association: Token<32>,
    pub leg: Leg,
    pub generation: NonZeroU64,
    pub credential: Token<32>,
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PacketRefusal {
    Disabled,
    NotWaiting,
    InvalidHandle,
    RecoveryDenied,
    Capacity,
    Denied,
    Unavailable,
    #[serde(other)]
    Unrecognized,
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    Released,
    Revoked,
    Expired,
    Shutdown,
    #[serde(other)]
    Unrecognized,
}

/// One bounded JSON text frame. Do not log the input or propagate a parser
/// diagnostic containing untrusted text or credentials.
pub trait Frame: Serialize + serde::de::DeserializeOwned {
    fn validate(&self) -> Result<(), Refusal>;

    fn decode(text: &str) -> Result<Self, Refusal> {
        if text.len() > crate::MAX_MESSAGE_LEN {
            return Err(Refusal::Unexpected);
        }
        let frame: Self = serde_json::from_str(text).map_err(|_| Refusal::Unexpected)?;
        frame.validate()?;
        Ok(frame)
    }

    fn encode(&self) -> Result<String, Refusal> {
        self.validate()?;
        let text = serde_json::to_string(self).map_err(|_| Refusal::Unexpected)?;
        if text.len() > crate::MAX_MESSAGE_LEN {
            return Err(Refusal::Unexpected);
        }
        Ok(text)
    }
}

impl Frame for ServerMessage {
    fn validate(&self) -> Result<(), Refusal> {
        match self {
            Self::Unrecognized => Err(Refusal::Unexpected),
            Self::Proof { signature }
                if signature.0.is_empty() || signature.0.len() > v2::MAX_SIGNATURE_LEN =>
            {
                Err(Refusal::WrongProof)
            }
            _ => Ok(()),
        }
    }
}

impl Frame for RelayMessage {
    fn validate(&self) -> Result<(), Refusal> {
        match self {
            Self::Unrecognized => Err(Refusal::Unexpected),
            Self::Challenge {
                version,
                nonce,
                relay,
            } if *version != VERSION
                || nonce.0.len() != crate::NONCE_LEN
                || crate::canonical_address(relay).as_ref() != Some(relay) =>
            {
                Err(Refusal::Unexpected)
            }
            Self::Credentials { grant } if !grant.valid() => Err(Refusal::Unexpected),
            _ => Ok(()),
        }
    }
}
