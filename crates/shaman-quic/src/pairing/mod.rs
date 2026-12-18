//! Staged HTTP/3 pairing server and client integrating Shaman's mutual TLS 1.3
//! boundary, shared serving admission, bounded HTTP/3 bridge, and pairing wire
//! contracts (Spec #1168, #1185).
//!
//! Kept isolated from ordinary dials and shipping binaries until direct HTTP/3
//! integration (#1189).

mod client;
mod server;

pub use client::{
    H3CommitOutcome, H3EnrollmentError, H3HealthCheckOutcome, H3PairingAnswerBody, H3PairingClient,
    H3PairingClientConfig, H3PairingClientError, H3PairingConnectError, H3PairingConnection,
    H3PrepareOutcome, H3TwoPhaseEnrollment, H3Unanswered, H3UpdatesOpenOutcome,
};
pub use server::{
    H3BoundPeerService, H3PairingBinder, H3PairingServer, H3PairingServerConfig,
    H3PairingServerHandle, H3PairingServerSnapshot, MapRequestBody,
};
