//! Single-use, pairing-only rendezvous (ADR-0122). No Debug or persistent
//! address types. Missing fields never constitute readiness.
use serde::{Deserialize, Serialize};
use std::net::{SocketAddrV4, SocketAddrV6};
use zeroize::Zeroize;

pub const PATH: &str = "/v1/pairing/direct-probes";
pub const VERSION: u32 = 154;
pub const MAX_BYTES: usize = 1024;
pub const LIFETIME_MS: u16 = 3000;

pub fn supported(version: u32, support: &crate::TransportSupport) -> bool {
    version >= VERSION && support.contains(crate::TransportFeature::DirectProbes)
}

/// The initiator is ready to send from these reflected sockets. One
/// candidate per family across all interfaces, with no scope identifiers.
#[derive(Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct ProbeOffer {
    pub attempt: [u8; 16],
    pub ipv4: Option<SocketAddrV4>,
    pub ipv6: Option<SocketAddrV6>,
    pub ready: bool,
    /// Relative to local attempt creation. A reply cannot extend this.
    pub lifetime_ms: u16,
}

/// The responder starts on issuing this answer. The initiator starts on
/// receipt, subject to its own monotonic deadline.
#[derive(Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProbeAnswer {
    #[serde(default)]
    pub offer: ProbeOffer,
    #[serde(default)]
    pub secret: [u8; 32],
}

impl Drop for ProbeAnswer {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}
