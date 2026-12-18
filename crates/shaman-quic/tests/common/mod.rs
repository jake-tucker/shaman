//! Shared synthetic test fixtures for `shaman-quic` integration tests.

use std::net::SocketAddr;

use shaman_identity::CanonicalIdentity;
use shaman_pairing::{invite_v2::InviteToken, pq::tls::ClientEligibility};

#[allow(dead_code)]
#[derive(Debug)]
pub struct AllowAll;

impl ClientEligibility for AllowAll {
    fn is_eligible(
        &self,
        _identity: &CanonicalIdentity,
        _enrollment_token: Option<&InviteToken>,
    ) -> bool {
        true
    }
}

pub fn loopback_v4() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}
