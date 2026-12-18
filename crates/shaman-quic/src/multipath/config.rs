//! Configuration, reservation defaults, and injectable timings for QUIC multipath
//! coordination (Spec #1168 shipping condition 4, #1186).

use std::{fmt, num::NonZeroU32, time::Duration};

use noq::{PathStatus, TransportConfig};

/// Minimum spare replacement path slot (path ID + matching peer connection ID) kept
/// in reserve beyond primary, standby, and an in-progress validation path.
pub const RESERVED_REPLACEMENT_PATHS: u32 = 1;

/// Default minimum concurrent multipath path budget:
/// 1 primary + 1 standby + 1 validation in progress + 1 reserved spare = 4.
pub const MIN_CONCURRENT_MULTIPATH_PATHS: u32 = 4;

/// Default suspect-path silence threshold before promoting a healthy replacement
/// (Spec #1168: "At 500 ms of suspect-path silence promote a healthy replacement as
/// soon as available").
pub const DEFAULT_SUSPECT_SILENCE_TIMEOUT: Duration = Duration::from_millis(500);

/// Default transport-level liveness probe interval when no recent ACK progress was
/// observed on the active path (independent of application/agent output).
pub const DEFAULT_PROBE_INTERVAL: Duration = Duration::from_secs(15);

/// Default deadline for validating a candidate path at both endpoints.
pub const DEFAULT_VALIDATION_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Default deadline for revalidating an existing demoted path via on-path
/// `PATH_CHALLENGE` / `PATH_RESPONSE` before switching back.
pub const DEFAULT_REVALIDATION_TIMEOUT: Duration = Duration::from_millis(1_000);

/// Default bounded capacity for coordinator command and event channels.
pub const DEFAULT_CHANNEL_CAPACITY: usize = 64;

/// Default upper bound on retained historical/managed route entries per connection.
pub const DEFAULT_MAX_MANAGED_ROUTES: usize = 64;

/// Validation error returned when constructing [`MultipathConfig`] or [`MultipathTimings`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultipathConfigError {
    pub reason: String,
}

impl fmt::Display for MultipathConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid multipath configuration: {}", self.reason)
    }
}

impl std::error::Error for MultipathConfigError {}

/// Injectable timing parameters for multipath silence detection, probing, and validation.
///
/// Production uses [`MultipathTimings::default()`] (500 ms suspect-path silence). Tests
/// inject millisecond-scale durations so suites never wait out production delays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultipathTimings {
    /// Duration of transport silence on an active path before promoting a healthy replacement.
    pub suspect_silence_timeout: Duration,
    /// Interval between transport-level `PING` probes on a quiet active path.
    pub probe_interval: Duration,
    /// Interval between coordinator liveness checks.
    pub poll_tick: Duration,
    /// Deadline for both endpoints to validate a newly opened candidate path.
    pub validation_timeout: Duration,
    /// Deadline for an on-path `PATH_CHALLENGE` / `PATH_RESPONSE` revalidation when switching back.
    pub revalidation_timeout: Duration,
    /// Optional per-path QUIC idle timeout applied to the `noq` transport config.
    pub path_idle_timeout: Option<Duration>,
    /// Optional per-path QUIC keepalive interval applied to the `noq` transport config.
    pub path_keep_alive_interval: Option<Duration>,
    /// Initial RTT hint for `noq::TransportConfig` (injectable for fast loopback tests).
    pub initial_rtt: Duration,
}

impl Default for MultipathTimings {
    fn default() -> Self {
        Self {
            suspect_silence_timeout: DEFAULT_SUSPECT_SILENCE_TIMEOUT,
            probe_interval: DEFAULT_PROBE_INTERVAL,
            poll_tick: Duration::from_millis(25),
            validation_timeout: DEFAULT_VALIDATION_TIMEOUT,
            revalidation_timeout: DEFAULT_REVALIDATION_TIMEOUT,
            path_idle_timeout: None,
            path_keep_alive_interval: None,
            initial_rtt: Duration::from_millis(60),
        }
    }
}

impl MultipathTimings {
    pub fn with_suspect_silence_timeout(mut self, timeout: Duration) -> Self {
        self.suspect_silence_timeout = timeout;
        self
    }

    pub fn with_probe_interval(mut self, interval: Duration) -> Self {
        self.probe_interval = interval;
        self
    }

    pub fn with_poll_tick(mut self, tick: Duration) -> Self {
        self.poll_tick = tick;
        self
    }

    pub fn with_validation_timeout(mut self, timeout: Duration) -> Self {
        self.validation_timeout = timeout;
        self
    }

    pub fn with_revalidation_timeout(mut self, timeout: Duration) -> Self {
        self.revalidation_timeout = timeout;
        self
    }

    pub fn with_path_idle_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.path_idle_timeout = timeout;
        self
    }

    pub fn with_path_keep_alive_interval(mut self, interval: Option<Duration>) -> Self {
        self.path_keep_alive_interval = interval;
        self
    }

    pub fn with_initial_rtt(mut self, rtt: Duration) -> Self {
        self.initial_rtt = rtt;
        self
    }

    pub fn validate(&self) -> Result<(), MultipathConfigError> {
        if self.suspect_silence_timeout.is_zero() {
            return Err(MultipathConfigError {
                reason: "suspect_silence_timeout must be non-zero".into(),
            });
        }
        if self.probe_interval.is_zero() {
            return Err(MultipathConfigError {
                reason: "probe_interval must be non-zero".into(),
            });
        }
        if self.poll_tick.is_zero() {
            return Err(MultipathConfigError {
                reason: "poll_tick must be non-zero".into(),
            });
        }
        if self.validation_timeout.is_zero() {
            return Err(MultipathConfigError {
                reason: "validation_timeout must be non-zero".into(),
            });
        }
        if self.revalidation_timeout.is_zero() {
            return Err(MultipathConfigError {
                reason: "revalidation_timeout must be non-zero".into(),
            });
        }
        if self.initial_rtt.is_zero() {
            return Err(MultipathConfigError {
                reason: "initial_rtt must be non-zero".into(),
            });
        }
        Ok(())
    }
}

/// Configuration for coordinated QUIC multipath management on client and server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultipathConfig {
    /// Maximum concurrent multipath paths advertised in `initial_max_path_id`.
    /// Defaults to [`MIN_CONCURRENT_MULTIPATH_PATHS`] (4: primary + standby + validation + 1 spare).
    pub max_concurrent_paths: NonZeroU32,
    /// Number of usable replacement path slots (path ID + peer CID) desired in reserve.
    pub reserved_spare_paths: u32,
    /// Injectable liveness, probe, and validation timings.
    pub timings: MultipathTimings,
    /// Bounded command and event channel capacity.
    pub channel_capacity: usize,
    /// Bounded number of route entries tracked by a coordinator.
    pub max_managed_routes: usize,
}

impl Default for MultipathConfig {
    fn default() -> Self {
        Self {
            max_concurrent_paths: NonZeroU32::new(MIN_CONCURRENT_MULTIPATH_PATHS)
                .expect("MIN_CONCURRENT_MULTIPATH_PATHS is non-zero"),
            reserved_spare_paths: RESERVED_REPLACEMENT_PATHS,
            timings: MultipathTimings::default(),
            channel_capacity: DEFAULT_CHANNEL_CAPACITY,
            max_managed_routes: DEFAULT_MAX_MANAGED_ROUTES,
        }
    }
}

impl MultipathConfig {
    /// Overrides the concurrent path budget (for example, `3` in negative-control tests
    /// comparing three occupied slots against the default fourth spare).
    pub fn with_max_concurrent_paths(mut self, count: NonZeroU32) -> Self {
        self.max_concurrent_paths = count;
        self
    }

    pub fn with_reserved_spare_paths(mut self, spare: u32) -> Self {
        self.reserved_spare_paths = spare;
        self
    }

    pub fn with_timings(mut self, timings: MultipathTimings) -> Self {
        self.timings = timings;
        self
    }

    pub fn with_channel_capacity(mut self, capacity: usize) -> Self {
        self.channel_capacity = capacity;
        self
    }

    pub fn with_max_managed_routes(mut self, max_routes: usize) -> Self {
        self.max_managed_routes = max_routes;
        self
    }

    pub fn validate(&self) -> Result<(), MultipathConfigError> {
        self.timings.validate()?;
        if self.reserved_spare_paths >= self.max_concurrent_paths.get() {
            return Err(MultipathConfigError {
                reason: "reserved_spare_paths must be less than max_concurrent_paths".into(),
            });
        }
        if self.channel_capacity == 0 {
            return Err(MultipathConfigError {
                reason: "channel_capacity must be non-zero".into(),
            });
        }
        if self.max_managed_routes < 4 {
            return Err(MultipathConfigError {
                reason: "max_managed_routes must be at least 4".into(),
            });
        }
        Ok(())
    }

    /// Applies multipath settings to a client [`TransportConfig`].
    pub fn apply_to_client_transport(&self, transport: &mut TransportConfig) {
        transport
            .max_concurrent_multipath_paths(self.max_concurrent_paths.get())
            .default_path_max_idle_timeout(self.timings.path_idle_timeout)
            .default_path_keep_alive_interval(self.timings.path_keep_alive_interval)
            .initial_rtt(self.timings.initial_rtt);
    }

    /// Applies multipath settings to a server [`TransportConfig`], initializing newly
    /// received client-opened paths to [`PathStatus::Backup`] so the server scheduler
    /// never transmits application data on an unpromoted standby path.
    pub fn apply_to_server_transport(&self, transport: &mut TransportConfig) {
        self.apply_to_client_transport(transport);
        transport.default_incoming_path_status(PathStatus::Backup);
    }

    /// Builds a client [`TransportConfig`] configured for Shaman multipath.
    pub fn build_client_transport(&self) -> TransportConfig {
        let mut transport = TransportConfig::default();
        self.apply_to_client_transport(&mut transport);
        transport
    }

    /// Builds a server [`TransportConfig`] configured for Shaman multipath.
    pub fn build_server_transport(&self) -> TransportConfig {
        let mut transport = TransportConfig::default();
        self.apply_to_server_transport(&mut transport);
        transport
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_reserves_fourth_spare_and_500ms_silence() {
        let cfg = MultipathConfig::default();
        cfg.validate().expect("default config must be valid");
        assert_eq!(cfg.max_concurrent_paths.get(), 4);
        assert_eq!(cfg.reserved_spare_paths, 1);
        assert_eq!(cfg.timings.probe_interval, Duration::from_secs(15));
        assert_eq!(cfg.timings.path_keep_alive_interval, None);
        assert_eq!(
            cfg.timings.suspect_silence_timeout,
            Duration::from_millis(500)
        );
    }

    #[test]
    fn rejects_zero_timings_and_bounds() {
        let bad_silence = MultipathConfig::default()
            .with_timings(MultipathTimings::default().with_suspect_silence_timeout(Duration::ZERO));
        assert!(bad_silence.validate().is_err());

        let bad_channel = MultipathConfig::default().with_channel_capacity(0);
        assert!(bad_channel.validate().is_err());

        let bad_routes = MultipathConfig::default().with_max_managed_routes(3);
        assert!(bad_routes.validate().is_err());

        let bad_spare = MultipathConfig::default()
            .with_max_concurrent_paths(NonZeroU32::new(3).unwrap())
            .with_reserved_spare_paths(3);
        assert!(bad_spare.validate().is_err());
    }
}
