//! Staged post-quantum mutual TLS 1.3 leaf profile, verifiers, typed
//! authenticated connections, and tokenless v2 enrolment primitives (ADR-0108,
//! ADR-0115, ADR-0117).
//!
//! Kept behind internal interfaces pending the coordinated cutover (#1146).

pub mod admission;
pub mod enrolment;
pub mod interactive;
pub mod leaf;
pub mod telemetry;
pub mod tls;

#[cfg(test)]
mod tests;

pub use admission::{
    AdmissionShed, AdmissionWayMetrics, ArrivalKind, BoundedArrivalInbox, CARRIED_ARRIVALS_QUEUED,
    CountingStream, DIALLED_ARRIVALS_QUEUED, EstablishedGuard, EstablishedPqConnection,
    HandshakeFailureKind, HandshakeSlot, MultiplexerShutdownHandle, PqServingMultiplexer,
    RELAY_TAKE_UPS_AT_ONCE, SERVING_HANDSHAKE_TIMEOUT, SERVING_HANDSHAKES_AT_ONCE,
    ServingAdmissionConfig, ServingAdmissionMetricsSnapshot, ServingArrival,
    ServingHandshakeAdmission, ServingHandshakeError,
};

pub use enrolment::{
    ENROLL_PATH, EnrollmentRequestV2, PqCarriedTarget, PqDialError, PqDirectTarget, PqHttpOutcome,
    PqRedemptionOutcome, PqRemoteStore, PqStoredRemote, dial_carried_pq_tls,
    dial_carried_pq_tls_with_context, dial_direct_pq_tls, dial_direct_pq_tls_with_context,
    dial_enroll_commit_carried, dial_enroll_commit_direct, dial_enroll_prepare_carried,
    dial_enroll_prepare_direct, dial_health_carried, dial_health_direct, dial_withdrawal_direct,
    redeem_invite_v2_carried, redeem_invite_v2_direct, send_fresh_carried_request,
    send_fresh_direct_request,
};
pub use leaf::{
    ID_ALG_UNSIGNED_OID_STR, ID_RDNA_UNSIGNED_OID_STR, LeafError, LeafRole,
    MAX_UNSIGNED_LEAF_DER_LEN, ParsedUnsignedLeaf, SHAMAN_IDENTITY_EXT_OID_BYTES,
    SHAMAN_IDENTITY_EXT_OID_STR, build_client_leaf, build_server_leaf, parse_unsigned_leaf,
};
pub use telemetry::{
    DistributedWorkloadReport, EndpointSigningReport, LatencySummary, OneMachineWorkloadReport,
    RelayVerificationReport,
};
pub use tls::{
    AuthenticatedPeerConnection, AuthenticatedServerConnection, ClientEligibility,
    ConnectionAuthError, PeerAuthFailure, PqClientTls, PqClientVerifier, PqPinnedServerVerifier,
    PqServerTls, certified_client_leaf, certified_server_leaf, pq_client_config,
    pq_client_config_with_resolver, pq_server_config, pq_server_config_with_resolver,
    pq_tls_accept_with_context, pq_tls_connect_with_context, pq_tls_finish_handshake_with_context,
};
