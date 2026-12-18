//! Staged HTTP/3 pairing server and client integrating Shaman's mutual TLS 1.3
//! boundary, shared serving admission, bounded HTTP/3 bridge, and pairing wire
//! contracts (Spec #1168, #1185).
//!
//! Kept isolated from ordinary dials and shipping binaries until direct HTTP/3
//! integration (#1189).

mod client;
mod direct_adapter;
mod server;

use std::sync::Arc;

use crate::http3::{H3ConfigError, H3Limits};

pub use client::{
    H3CommitOutcome, H3EnrollmentError, H3HealthCheckOutcome, H3PairingAnswerBody, H3PairingClient,
    H3PairingClientConfig, H3PairingClientError, H3PairingConnectError, H3PairingConnection,
    H3PairingDialTarget, H3PrepareOutcome, H3TwoPhaseEnrollment, H3Unanswered,
    H3UpdatesOpenOutcome,
};
pub use direct_adapter::{DirectH3Carrier, DirectH3Dialer};
pub use server::{
    H3BoundPeerService, H3PairingBinder, H3PairingServer, H3PairingServerConfig,
    H3PairingServerHandle, H3PairingServerSnapshot, MapRequestBody,
};

pub(crate) fn resolve_transport_config(
    limits: &H3Limits,
    routes: Option<&crate::packet::PacketRoutes>,
    custom: Option<Arc<noq::TransportConfig>>,
) -> Result<Arc<noq::TransportConfig>, H3ConfigError> {
    limits.validate()?;
    if let Some(routes) = routes {
        let mut tc = routes.transport();
        limits.apply_to_transport_config(&mut tc)?;
        return Ok(Arc::new(tc));
    }
    match custom {
        Some(custom) => Ok(custom),
        None => {
            let mut tc = noq::TransportConfig::default();
            limits.apply_to_transport_config(&mut tc)?;
            Ok(Arc::new(tc))
        }
    }
}
