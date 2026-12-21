//! Coordinated QUIC multipath path management, replacement-path reservation,
//! route ownership & relay generation tracking, and policy-cut enforcement
//! (ADR-0121, ADR-0122, Spec #1168 shipping condition 4, #1186).

mod client;
mod config;
mod model;
mod server;
mod shared;

pub use client::{
    ClientMultipathCoordinator, ClientMultipathDriver, ClientMultipathHandle, NetworkResume,
};
pub use config::{
    DEFAULT_CHANNEL_CAPACITY, DEFAULT_MAX_MANAGED_ROUTES, DEFAULT_PROBE_INTERVAL,
    DEFAULT_REVALIDATION_TIMEOUT, DEFAULT_SUSPECT_SILENCE_TIMEOUT, DEFAULT_VALIDATION_TIMEOUT,
    MIN_CONCURRENT_MULTIPATH_PATHS, MultipathConfig, MultipathConfigError, MultipathTimings,
    RESERVED_REPLACEMENT_PATHS,
};
pub use model::{
    FreshRecoveryNeed, FreshRecoveryReason, ManagedRouteSnapshot, MultipathError, MultipathEvent,
    MultipathSnapshot, ObservedMultipathPaths, PathRole, PolicyCut, PolicyCutOutcome,
    PromotionReason, RetireReason, RouteDescriptor, RouteId, RouteOwner, RoutePolicy,
    RoutePreference, StaleRelayGeneration,
};
pub use server::{
    ServerMultipathCoordinator, ServerMultipathDriver, ServerMultipathHandle, ServerRouteRegistry,
};
