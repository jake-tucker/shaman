//! Passive Serving status and Paired remotes connectivity sections inside the
//! `Remote access` settings group (Spec #1168 Phase 1, ADRs 0119/0120/0124,
//! #1176).
//!
//! Opening either section is strictly passive: it reads only what the Server
//! has already pushed (`serving_listener`, `effective_settings`, `remotes`)
//! and never starts automatic diagnostic polling. An explicit **Check
//! connectivity** action runs a bounded, coalesced check per remote without
//! interfering with active sessions.

use std::collections::{HashMap, HashSet};

use rune::{El, LiveRegion, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::{
    connection::unreachable_reason_actionable_in_full,
    connectivity::{
        BrowsingDiscoveryState, CHECK_CONNECTIVITY_LABEL, COPY_REDACTED_HISTORY_LABEL,
        ExplicitCheckOutcome, ExplicitCheckStanding, PAUSED_ACCESS_REMEDY, PassiveRemoteDetails,
        PassiveServingSummary, PresentedWay, PresentedWayOrigin, PresentedWayStanding,
        WRONG_PIN_ATTEMPT_MESSAGE,
    },
    identity_copy::describe_saved_identity,
    status::StatusRole,
};
use shaman_protocol::{
    LiveConnectionRecord, LocalConnectivityHeartbeat, LocalConnectivitySnapshot,
    LocalDiscoverySnapshot, LocalDiscoveryStanding, RedactedHistoryEntry, Remote,
    RemoteConnectivitySnapshot, RemoteHealth, RemoteStatus, ServingForwardingWarning,
    TailscaleStatusStanding, UdpBindStatus, UnreachableReason, Way,
};

use crate::run::Ask;
use crate::run::own::{OwnRequest, PassiveStandingUpdate, ProviderFailure};
use crate::theme;
use crate::window::Window;

/// Element keys for the passive Serving status section.
pub(super) const RETRY_KEY: &str = "settings-serving-retry";
pub(super) const STOP_KEY: &str = "settings-serving-stop";
pub(crate) const SUMMARY_SECTION_KEY: &str = "settings-serving-summary";
pub(crate) const SUMMARY_HEADING_KEY: &str = "settings-serving-summary-heading";
pub(crate) const SUMMARY_TCP_KEY: &str = "settings-serving-summary-tcp";
pub(crate) const SUMMARY_UDP_KEY: &str = "settings-serving-summary-udp";
pub(crate) const SUMMARY_WARNINGS_KEY: &str = "settings-serving-summary-warnings";
pub(crate) const SUMMARY_DISCOVERY_KEY: &str = "settings-serving-summary-discovery";
pub(crate) const SUMMARY_HOSTNAMES_KEY: &str = "settings-serving-summary-hostnames";
pub(crate) const SUMMARY_DISCLOSURE_KEY: &str = "settings-serving-summary-disclosure";

pub(crate) const SUMMARY_HEADING: &str = "Serving status";
pub(crate) fn remote_row_key(name: &str) -> String {
    format!("settings-remote-{name}")
}

pub(crate) fn remote_part_key(name: &str, part: &str) -> String {
    format!("settings-remote-{name}-{part}")
}

#[derive(Clone, Debug, PartialEq)]
struct RemoteObservation {
    fingerprint: String,
    ways: Vec<Way>,
    base_status: RemoteStatus,
    health: Result<RemoteHealth, String>,
    wrong_pin: bool,
    outcome: ExplicitCheckOutcome,
    checked_at_clock: Option<f64>,
}

#[derive(Clone, Debug)]
struct ExpandedRemote {
    name: String,
    pin: String,
}

/// Only the issuing window holds this raster. An overflow is cached too.
#[derive(Clone, Debug)]
struct InviteRaster {
    serial: u64,
    pixels: Option<(f32, rune::Pixels)>,
}

/// Transient view state for the passive Serving status and Paired remotes
/// sections inside `Remote access` settings.
#[derive(Clone, Debug, Default)]
pub(crate) struct ServingView {
    invite_second: Option<u64>,
    dismissed_pairing: Option<(u64, String)>,
    pub(crate) editing_address: Option<String>,
    pub(crate) address_error: Option<String>,
    invite_qr: std::cell::RefCell<Option<InviteRaster>>,
    /// Remote whose passive details drawer is expanded.
    expanded_remote: Option<ExpandedRemote>,
    /// Latest Check connectivity result per remote, expired automatically
    /// whenever the remote's ways or status change.
    observations: HashMap<String, RemoteObservation>,
    /// Remote whose full fingerprint was copied most recently.
    copied_fingerprint: Option<String>,
    /// Remote whose redacted connectivity history was copied most recently.
    copied_history: Option<String>,
    /// Passive local UDP bind status reported by this machine's Server.
    udp_listener: UdpBindStatus,
    /// Passive advisory port-forwarding warnings reported by this machine's Server.
    forwarding_warnings: Vec<ServingForwardingWarning>,
    /// Passive per-remote connectivity snapshots (selected work path,
    /// overlapping connections, validated backup, attempts, check age,
    /// repeated fallback diagnostics, and bounded redacted history).
    connectivity: HashMap<String, RemoteConnectivitySnapshot>,
    /// Passive snapshot of accepted, current per-interface local discovery
    /// groups on this observer (`#1286`).
    local_discovery: LocalDiscoverySnapshot,
    /// Monotonic UI clock (`f64` seconds) when `local_discovery` was last
    /// received, used to advance displayed ages and expire stale entries while
    /// the network map stays open (`#1286`).
    discovery_received_at_clock: Option<f64>,
    /// Latest passive standing/discovery request ID applied so late out-of-order
    /// loopback replies are rejected cleanly (`#1286`).
    latest_standing_request_id: u64,
    /// Latest passive connectivity request ID applied, fenced independently of
    /// standing reads so explicit connectivity checks are never dropped (`#1286`).
    latest_connectivity_request_id: u64,
    /// Live per-connection observations (outbound and inbound, idle and
    /// draining) from the latest coherent loopback snapshot (`#1278`).
    live_connections: Vec<LiveConnectionRecord>,
    /// Bounded redacted history snapshots for incoming peers, keyed by
    /// `peer_id` (`#1281`).
    incoming_history: HashMap<String, Vec<RedactedHistoryEntry>>,
    /// Latest applied coherent loopback connectivity revision (`#1278`).
    local_connectivity_revision: u64,
    /// Server lifetime epoch of the latest applied loopback connectivity
    /// snapshot (`#1280`). Kept across stream loss so delayed older replies
    /// from the same Server are rejected while a restarted Server's fresh
    /// epoch is accepted.
    local_connectivity_epoch: u64,
    /// Monotonic UI clock when the latest coherent `LocalConnectivitySnapshot`
    /// landed, used strictly to advance displayed primary and backup evidence
    /// ages (never reset by delivery heartbeats; `#1280`).
    connectivity_received_at_clock: Option<f64>,
    /// Monotonic UI clock when the latest loopback stream progress (snapshot,
    /// update, or 10 s delivery heartbeat) landed, used for the 30 s stream
    /// staleness timer (`#1280`).
    connectivity_stream_progress_at_clock: Option<f64>,
    /// Whether live connection observations are currently marked temporarily
    /// stale due to a known discontinuity, revision gap, or 30 s stall without
    /// stream progress (`#1280`).
    connectivity_stream_stale: bool,
    /// Passive standing of local Tailscale status collection (`#1288`).
    tailscale_status: TailscaleStatusStanding,
    /// Age in milliseconds of the last accepted local Tailscale status sample
    /// (`#1288`).
    tailscale_sample_age_ms: Option<u64>,
    /// Configured freshness TTL in milliseconds for local Tailscale status
    /// samples reported by the Server (`#1288`).
    tailscale_sample_ttl_ms: Option<u64>,
    /// Whether passive loopback serving diagnostics have been read at least once
    /// during this connection.
    passive_diagnostics_loaded: bool,
    /// Optional local-network permission override for browsing discovery
    /// presentation (defaults to live browsing for non-revoked remotes).
    browsing_discovery: Option<BrowsingDiscoveryState>,
    /// Outgoing Remote whose connection-sharing expansion review panel is open,
    /// together with whether the owner has ticked the review confirmation.
    sharing_review: Option<(String, bool)>,
    /// Last refusal returned by `PUT /v1/pairing/remotes/{name}/network-sharing`.
    sharing_refusal: Option<(String, String)>,
    next_request_id: u64,
}

impl ServingView {
    #[cfg(test)]
    pub(crate) fn drawn_invite(&self) -> Option<String> {
        let cache = self.invite_qr.borrow();
        let (_, pixels) = cache.as_ref()?.pixels.as_ref()?;
        Some(crate::theme::tests::decode_invite(pixels))
    }

    pub(super) fn forget_invite_qr(&mut self) {
        self.invite_qr.get_mut().take();
    }

    pub(super) fn has_input(&self) -> bool {
        self.editing_address.is_some() || matches!(self.sharing_review, Some((_, true)))
    }
    pub(super) fn cancel_review(&mut self) {
        self.editing_address = None;
        self.address_error = None;
        self.sharing_review = None;
    }
    pub(super) fn back_in_remote(&mut self) -> Option<String> {
        if let Some((name, _)) = self.sharing_review.take() {
            return Some(remote_part_key(&name, "sharing-toggle"));
        }
        self.expanded_remote
            .take()
            .map(|remote| remote_part_key(&remote.name, "details-toggle"))
    }

    pub(super) fn close_remote_details(&mut self, name: &str) {
        if self
            .expanded_remote
            .as_ref()
            .is_some_and(|remote| remote.name == name)
        {
            self.expanded_remote = None;
        }
        if self
            .sharing_review
            .as_ref()
            .is_some_and(|(remote, _)| remote == name)
        {
            self.sharing_review = None;
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self {
            dismissed_pairing: self.dismissed_pairing.take(),
            next_request_id: self.next_request_id,
            connectivity: std::mem::take(&mut self.connectivity),
            local_discovery: std::mem::take(&mut self.local_discovery),
            discovery_received_at_clock: self.discovery_received_at_clock,
            latest_standing_request_id: self.latest_standing_request_id,
            latest_connectivity_request_id: self.latest_connectivity_request_id,
            live_connections: std::mem::take(&mut self.live_connections),
            incoming_history: std::mem::take(&mut self.incoming_history),
            local_connectivity_revision: self.local_connectivity_revision,
            local_connectivity_epoch: self.local_connectivity_epoch,
            connectivity_received_at_clock: self.connectivity_received_at_clock,
            connectivity_stream_progress_at_clock: self.connectivity_stream_progress_at_clock,
            connectivity_stream_stale: self.connectivity_stream_stale,
            tailscale_status: self.tailscale_status,
            tailscale_sample_age_ms: self.tailscale_sample_age_ms,
            tailscale_sample_ttl_ms: self.tailscale_sample_ttl_ms,
            passive_diagnostics_loaded: self.passive_diagnostics_loaded,
            ..Self::default()
        };
    }

    fn take_request_id(&mut self) -> u64 {
        self.next_request_id += 1;
        self.next_request_id
    }

    /// Resets cached passive loopback connectivity and local discovery snapshots
    /// (e.g. on server reconnect) so stale live claims are never carried across
    /// connections.
    pub(crate) fn reset_passive_connectivity(&mut self) {
        self.connectivity.clear();
        self.observations.clear();
        self.local_discovery = LocalDiscoverySnapshot::default();
        self.discovery_received_at_clock = None;
        self.latest_standing_request_id = 0;
        self.latest_connectivity_request_id = 0;
        self.live_connections.clear();
        self.incoming_history.clear();
        self.local_connectivity_revision = 0;
        self.local_connectivity_epoch = 0;
        self.connectivity_received_at_clock = None;
        self.connectivity_stream_progress_at_clock = None;
        self.connectivity_stream_stale = false;
        self.passive_diagnostics_loaded = false;
    }

    /// Withdraws live connection claims on loopback SSE discontinuity while
    /// preserving the monotonic `(local_connectivity_epoch, local_connectivity_revision)`
    /// floor so delayed older replies from before the drop are always rejected (`#1280`).
    pub(crate) fn withdraw_live_connectivity_preserving_floor(&mut self) {
        self.connectivity.clear();
        self.observations.clear();
        self.live_connections.clear();
        self.connectivity_received_at_clock = None;
        self.connectivity_stream_progress_at_clock = None;
        self.connectivity_stream_stale = true;
        self.passive_diagnostics_loaded = false;
    }

    /// Stamps the UI clock for the current live connectivity snapshot if not
    /// already stamped, and returns milliseconds elapsed since snapshot receipt
    /// (for advancing displayed primary response and backup validation ages).
    pub(crate) fn stamp_and_connectivity_elapsed_ms(&mut self, clock: f64) -> u64 {
        if self.live_connections.is_empty() {
            return 0;
        }
        let received = *self.connectivity_received_at_clock.get_or_insert(clock);
        let _ = self
            .connectivity_stream_progress_at_clock
            .get_or_insert(clock);
        ((clock - received).max(0.0) * 1000.0) as u64
    }

    /// Milliseconds elapsed since the latest live connectivity snapshot landed
    /// at `clock`.
    pub(crate) fn connectivity_elapsed_ms(&self, clock: Option<f64>) -> u64 {
        match (self.connectivity_received_at_clock, clock) {
            (Some(received), Some(now)) if now > received => ((now - received) * 1000.0) as u64,
            _ => 0,
        }
    }

    pub(crate) fn connectivity_stream_progress_at(&self) -> Option<f64> {
        self.connectivity_stream_progress_at_clock
    }

    /// Whether any outgoing remote currently has an explicit connectivity check
    /// in flight or completed (`#1283`), so the map's 1 s tick can advance
    /// check ages and transition fresh checks to stale at 30 s.
    pub(crate) fn has_explicit_checks(&self) -> bool {
        !self.observations.is_empty()
            || self
                .connectivity
                .values()
                .any(|c| c.last_check_age_ms.is_some())
    }

    /// Withdraws cached explicit check observations whenever the Server clears
    /// a previously recorded `last_check_age_ms` (`Some(_) -> None`, e.g. on
    /// wake, roam, or network invalidation; `#1283`). Preserves failed,
    /// timed-out, or wrong-pin observations whose post-check snapshot never had
    /// `last_check_age_ms: Some(_)`.
    fn reconcile_observations_with_connectivity(&mut self, previously_recorded: &HashSet<String>) {
        for (remote, snapshot) in &self.connectivity {
            if snapshot.last_check_age_ms.is_none() && previously_recorded.contains(remote) {
                self.observations.remove(remote);
            }
        }
    }

    fn remotes_with_server_check_age(&self) -> HashSet<String> {
        self.connectivity
            .iter()
            .filter(|(_, snap)| snap.last_check_age_ms.is_some())
            .map(|(remote, _)| remote.clone())
            .collect()
    }

    /// Computes typed explicit-check standings for every outgoing remote with
    /// an in-flight, completed, or server-recorded check (`#1283`).
    pub(crate) fn check_standings(
        &self,
        now_clock: Option<f64>,
        connectivity_elapsed_ms: u64,
        access: &shaman_client_model::access::AccessFlow,
    ) -> HashMap<String, ExplicitCheckStanding> {
        let mut standings = HashMap::new();
        for (name, snapshot) in &self.connectivity {
            if let Some(base_age_ms) = snapshot.last_check_age_ms {
                let age_ms = base_age_ms.saturating_add(connectivity_elapsed_ms);
                standings.insert(
                    name.clone(),
                    ExplicitCheckStanding::completed(ExplicitCheckOutcome::Recorded, age_ms),
                );
            }
        }
        for (name, obs) in &self.observations {
            let age_ms = match (obs.checked_at_clock, now_clock) {
                (Some(checked_at), Some(now)) if now > checked_at => {
                    ((now - checked_at) * 1000.0) as u64
                }
                _ => self
                    .connectivity
                    .get(name)
                    .and_then(|c| c.last_check_age_ms)
                    .map(|ms| ms.saturating_add(connectivity_elapsed_ms))
                    .unwrap_or(0),
            };
            standings.insert(
                name.clone(),
                ExplicitCheckStanding::completed(obs.outcome, age_ms),
            );
        }
        for name in access.checking() {
            standings.insert(name.to_owned(), ExplicitCheckStanding::Checking);
        }
        standings
    }

    pub(crate) fn stamp_connectivity_stream_progress(&mut self, clock: f64) {
        self.connectivity_stream_progress_at_clock = Some(clock);
    }

    pub(crate) fn connectivity_stream_stale(&self) -> bool {
        self.connectivity_stream_stale
    }

    pub(crate) fn tailscale_status(&self) -> TailscaleStatusStanding {
        self.tailscale_status
    }

    pub(crate) fn tailscale_sample_age_ms(&self) -> Option<u64> {
        self.tailscale_sample_age_ms
    }

    pub(crate) fn tailscale_sample_ttl_ms(&self) -> Option<u64> {
        self.tailscale_sample_ttl_ms
    }

    /// Read-only view of the latest passive loopback per-remote connectivity snapshots.
    pub(crate) fn passive_connectivity(&self) -> &HashMap<String, RemoteConnectivitySnapshot> {
        &self.connectivity
    }

    /// Read-only view of the latest passive loopback local discovery snapshot.
    pub(crate) fn passive_local_discovery(&self) -> &LocalDiscoverySnapshot {
        &self.local_discovery
    }

    /// Stamps the UI clock for the current `local_discovery` snapshot if not
    /// already stamped, and returns milliseconds elapsed since receipt.
    pub(crate) fn stamp_and_discovery_elapsed_ms(&mut self, clock: f64) -> u64 {
        let received = *self.discovery_received_at_clock.get_or_insert(clock);
        ((clock - received).max(0.0) * 1000.0) as u64
    }

    /// Milliseconds elapsed since `local_discovery` was received at `clock`.
    pub(crate) fn discovery_elapsed_ms(&self, clock: Option<f64>) -> u64 {
        match (clock, self.discovery_received_at_clock) {
            (Some(now), Some(received)) => ((now - received).max(0.0) * 1000.0) as u64,
            _ => 0,
        }
    }

    /// Read-only view of the latest coherent live per-connection records (`#1278`).
    pub(crate) fn live_connections(&self) -> &[LiveConnectionRecord] {
        &self.live_connections
    }

    /// Read-only view of bounded redacted history for incoming peers (`#1281`).
    pub(crate) fn incoming_history(&self) -> &HashMap<String, Vec<RedactedHistoryEntry>> {
        &self.incoming_history
    }
    /// Whether passive loopback serving diagnostics have been received at least once.
    pub(crate) fn passive_diagnostics_loaded(&self) -> bool {
        self.passive_diagnostics_loaded
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn set_local_discovery_for_test(&mut self, snapshot: LocalDiscoverySnapshot) {
        self.local_discovery = snapshot;
        self.discovery_received_at_clock = None;
        self.passive_diagnostics_loaded = true;
    }

    #[cfg(test)]
    pub(crate) fn set_browsing_discovery_for_test(&mut self, state: BrowsingDiscoveryState) {
        self.browsing_discovery = Some(state);
    }

    #[cfg(test)]
    pub(crate) fn set_udp_standing_for_test(
        &mut self,
        udp_listener: UdpBindStatus,
        forwarding_warnings: Vec<ServingForwardingWarning>,
    ) {
        self.udp_listener = udp_listener;
        self.forwarding_warnings = forwarding_warnings;
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn set_connectivity_for_test(&mut self, snapshot: RemoteConnectivitySnapshot) {
        self.connectivity.insert(snapshot.remote.clone(), snapshot);
        self.passive_diagnostics_loaded = true;
    }
}

impl Window {
    /// Passively reads local serving UDP bind status, forwarding warnings, and
    /// per-remote connectivity snapshots from this machine's loopback Server
    /// (zero peer/relay dials; ADR-0124, #1190).
    pub(crate) fn read_passive_serving_diagnostics(&mut self) {
        let request_id = self.settings.serving.take_request_id();
        self.reply(vec![Ask::Own(OwnRequest::ReadPassiveServingDiagnostics {
            request_id,
        })]);
    }

    /// Applies a passive loopback serving/connectivity snapshot answer,
    /// fencing standing/discovery updates independently from connectivity
    /// updates, rejecting older discovery browse generations, and immediately
    /// withdrawing stale local discovery associations on a failed refresh
    /// (`#1286`).
    pub(crate) fn land_passive_serving_diagnostics(
        &mut self,
        standing_request_id: Option<u64>,
        connectivity_request_id: Option<u64>,
        standing: PassiveStandingUpdate,
        connectivity: Vec<RemoteConnectivitySnapshot>,
    ) {
        let mut changed = false;

        let apply_standing = match standing_request_id {
            Some(id) if id < self.settings.serving.latest_standing_request_id => false,
            Some(id) => {
                self.settings.serving.latest_standing_request_id = id;
                true
            }
            None => true,
        };
        if apply_standing {
            match standing {
                PassiveStandingUpdate::Unchanged => {}
                PassiveStandingUpdate::Loaded(standing) => {
                    self.model.hear_invite_udp(standing.udp_listener.clone());
                    self.settings.serving.udp_listener = standing.udp_listener;
                    self.settings.serving.forwarding_warnings = standing.forwarding_warnings;
                    let incoming_gen = standing.local_discovery.browse_generation;
                    let current_gen = self.settings.serving.local_discovery.browse_generation;
                    if incoming_gen >= current_gen {
                        self.settings.serving.local_discovery = standing.local_discovery;
                        self.settings.serving.discovery_received_at_clock =
                            self.network_map.last_clock();
                    }
                    changed = true;
                }
                PassiveStandingUpdate::Failed => {
                    // Immediately withdraw stale local discovery associations on a
                    // failed passive refresh while keeping `browse_generation` so
                    // late older-generation replies stay rejected.
                    self.settings.serving.local_discovery.standing =
                        LocalDiscoveryStanding::Unavailable;
                    self.settings.serving.local_discovery.groups.clear();
                    self.settings.serving.discovery_received_at_clock =
                        self.network_map.last_clock();
                    changed = true;
                }
            }
        }

        let apply_connectivity = match connectivity_request_id {
            Some(id) if id < self.settings.serving.latest_connectivity_request_id => false,
            Some(id) => {
                self.settings.serving.latest_connectivity_request_id = id;
                true
            }
            None => true,
        };
        if apply_connectivity {
            let previously_recorded = self.settings.serving.remotes_with_server_check_age();
            self.settings.serving.connectivity.clear();
            for snapshot in connectivity {
                self.settings
                    .serving
                    .connectivity
                    .insert(snapshot.remote.clone(), snapshot);
            }
            self.settings
                .serving
                .reconcile_observations_with_connectivity(&previously_recorded);
            self.settings.serving.passive_diagnostics_loaded = true;
            changed = true;
        }

        if changed {
            self.reconcile_network_map();
        }
    }

    /// Applies one coherent revisioned local connectivity snapshot from
    /// authenticated loopback SSE, rejecting older revisions from the same
    /// Server epoch even after stream loss (`#1278`, `#1280`).
    pub(crate) fn land_local_connectivity_snapshot(&mut self, snapshot: LocalConnectivitySnapshot) {
        let restarted_server = self.settings.serving.local_connectivity_epoch != 0
            && snapshot.server_epoch != 0
            && snapshot.server_epoch != self.settings.serving.local_connectivity_epoch;
        if !restarted_server
            && snapshot.revision < self.settings.serving.local_connectivity_revision
        {
            return;
        }
        self.settings.serving.connectivity_stream_progress_at_clock = self.network_map.last_clock();
        self.settings.serving.connectivity_stream_stale = false;
        self.apply_connectivity_snapshot(snapshot);
    }

    /// Applies fresh live connection ages and backup readiness from
    /// `ReadPassiveServingDiagnostics` while the loopback SSE stream is healthy
    /// (same epoch and revision >= floor, or initial fallback before SSE lands).
    /// NEVER resets SSE stream progress (`connectivity_stream_progress_at_clock`)
    /// and NEVER clears SSE staleness (`#1280`).
    pub(crate) fn land_passive_local_snapshot_fallback(
        &mut self,
        snapshot: LocalConnectivitySnapshot,
    ) {
        if self.settings.serving.connectivity_stream_stale {
            return;
        }
        let different_epoch = self.settings.serving.local_connectivity_epoch != 0
            && snapshot.server_epoch != 0
            && snapshot.server_epoch != self.settings.serving.local_connectivity_epoch;
        if different_epoch || snapshot.revision < self.settings.serving.local_connectivity_revision
        {
            return;
        }
        self.apply_connectivity_snapshot(snapshot);
    }

    fn apply_connectivity_snapshot(&mut self, snapshot: LocalConnectivitySnapshot) {
        let clock = self.network_map.last_clock();
        if snapshot.server_epoch != 0 {
            self.settings.serving.local_connectivity_epoch = snapshot.server_epoch;
        }
        self.settings.serving.local_connectivity_revision = snapshot.revision;
        self.settings.serving.live_connections = snapshot.connections;
        self.settings.serving.tailscale_status = snapshot.tailscale_status;
        self.settings.serving.tailscale_sample_age_ms = snapshot.tailscale_sample_age_ms;
        self.settings.serving.tailscale_sample_ttl_ms = snapshot.tailscale_sample_ttl_ms;
        self.settings.serving.connectivity_received_at_clock = clock;
        let previously_recorded = self.settings.serving.remotes_with_server_check_age();
        self.settings.serving.connectivity.clear();
        for remote in snapshot.remotes {
            self.settings
                .serving
                .connectivity
                .insert(remote.remote.clone(), remote);
        }
        self.settings
            .serving
            .reconcile_observations_with_connectivity(&previously_recorded);
        self.settings.serving.incoming_history.clear();
        for peer in snapshot.incoming_history {
            self.settings
                .serving
                .incoming_history
                .insert(peer.peer_id, peer.history);
        }
        self.settings.serving.passive_diagnostics_loaded = true;
        self.network_map.sample_traffic_rates(
            self.settings.serving.local_connectivity_epoch,
            clock,
            &self.settings.serving.live_connections,
        );
        self.reconcile_network_map();
    }

    /// Applies one local delivery heartbeat from the loopback SSE stream
    /// (`#1280`). Confirms stream continuity ONLY — never refreshes primary
    /// response age or backup validation ages. Rejects old revisions and
    /// immediately triggers a stale resnapshot on a forward revision gap.
    pub(crate) fn land_local_connectivity_heartbeat(
        &mut self,
        heartbeat: LocalConnectivityHeartbeat,
    ) {
        let current = self.settings.serving.local_connectivity_revision;
        if heartbeat.revision < current {
            return;
        }
        if current > 0 && heartbeat.revision > current {
            // Forward revision gap: a snapshot update was missed. Mark stale
            // immediately and request a fresh coherent snapshot.
            self.land_local_connectivity_stream_lost();
            if self.network_map.any_open() {
                self.reply(vec![Ask::Own(OwnRequest::ResnapshotLocalConnectivity)]);
            }
            return;
        }
        // Revision matches: advance ONLY stream progress clock, leaving
        // `connectivity_received_at_clock` (and therefore primary/backup
        // response ages) untouched.
        if let Some(clock) = self.network_map.last_clock() {
            self.settings.serving.connectivity_stream_progress_at_clock = Some(clock);
        }
    }

    /// Withdraws live connection claims immediately when the loopback
    /// connectivity stream drops, detects a revision gap, or stalls past 30 s
    /// without progress; keeps saved pairings visible and preserves the
    /// monotonic revision floor for the current Server epoch so delayed older
    /// replies from before the drop are rejected (`#1278`, `#1280`).
    pub(crate) fn land_local_connectivity_stream_lost(&mut self) {
        self.network_map.clear_selected_connection_continuity();
        self.network_map.invalidate_traffic_rates();
        self.settings
            .serving
            .withdraw_live_connectivity_preserving_floor();
        self.reconcile_network_map();
    }

    pub(crate) fn connection_action(
        &mut self,
        action: super::SemanticCommandId,
        target: &str,
        tx: &mut Tx,
    ) {
        use super::SemanticCommandId as Id;
        match action {
            Id::ConnectCheckConnectivity => self.check_remote_connectivity(target),
            Id::ConnectToggleRemoteDetails => self.toggle_remote_details(target),
            Id::ServeCopyPeerRedactedHistory => {
                if self.model.peers().iter().any(|peer| peer.id == target) {
                    let history = self
                        .settings
                        .serving
                        .incoming_history()
                        .get(target)
                        .map_or(&[][..], Vec::as_slice);
                    self.services.clipboard.copy(
                        tx,
                        RemoteConnectivitySnapshot::format_redacted_history_copy(history),
                    );
                }
            }
            Id::ServeTogglePeerDetails => self.toggle_peer_details(target),
            Id::ConnectCopyRedactedHistory => self.copy_remote_redacted_history(target, tx),
            _ => {}
        }
    }

    pub(crate) fn interruption_action(
        &self,
        origin: &shaman_protocol::Outlook,
    ) -> shaman_client_model::relays::RecoveryAction {
        let health = origin
            .remote_name()
            .and_then(|name| self.settings.serving.observations.get(name))
            .and_then(|o| o.health.as_ref().ok());
        let reason = self
            .model
            .recovery_reason(origin)
            .or_else(|| health.and_then(|h| h.unreachable.as_ref()));
        self.model.recovery_action(
            origin,
            health.map(|h| h.status),
            health.is_some_and(|h| h.wrong_pin),
            reason,
        )
    }

    pub(crate) fn show_recovery_details(&mut self, name: &str, tx: &mut Tx) {
        if self.has_picker_open() {
            self.close_pickers_and_focus_composer();
        }
        if !self.settings.is_open() {
            self.run_command(super::SemanticCommandId::RemoteAccessOpen, tx);
        }
        if !self.settings.is_open() {
            return;
        }
        self.show_settings_group(
            shaman_protocol::settings::SettingGroup::RemoteAccess,
            false,
            tx,
        );
        let Some(remote) = self.model.remotes().named(name) else {
            return;
        };
        let pin = remote.fingerprint.clone();
        self.settings.peers.manage(pin.clone());
        self.settings.serving.expanded_remote = Some(ExpandedRemote {
            name: name.to_owned(),
            pin,
        });
        let key = remote_part_key(name, "details-toggle");
        tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, key.clone());
        tx.focus_when_shown(key, true);
    }

    /// Toggles the passive details panel for paired remote `name` without
    /// initiating any network probe.
    pub(crate) fn toggle_remote_details(&mut self, name: &str) {
        let expanded = &mut self.settings.serving.expanded_remote;
        if expanded.as_ref().is_some_and(|remote| remote.name == name) {
            *expanded = None;
        } else if let Some(remote) = self.model.remotes().named(name) {
            *expanded = Some(ExpandedRemote {
                name: name.to_owned(),
                pin: remote.fingerprint.clone(),
            });
        }
    }

    /// Starts an explicit, bounded, coalesced connectivity check for `name`.
    /// Duplicate clicks while a check is already in flight for `name` are
    /// coalesced into the active check.
    pub(crate) fn check_remote_connectivity(&mut self, name: &str) {
        if !self.model.access_reading().ready {
            return;
        }
        let Some(remote) = self.model.remotes().named(name).cloned() else {
            return;
        };
        let Some(request_id) = self.model.begin_connectivity_check(&remote) else {
            return;
        };
        self.settings.serving.observations.remove(name);
        self.reconcile_network_map();
        self.reply(vec![Ask::Own(OwnRequest::CheckRemoteConnectivity {
            request_id,
            remote: name.to_owned(),
        })]);
    }

    /// Applies the answer to [`OwnRequest::CheckRemoteConnectivity`].
    pub(crate) fn land_remote_connectivity_checked(
        &mut self,
        remote: String,
        result: Result<RemoteHealth, ProviderFailure>,
    ) {
        self.model.finish_connectivity_check(&remote);
        let Some(listed) = self.model.remotes().named(&remote) else {
            self.settings.serving.observations.remove(&remote);
            self.reconcile_network_map();
            return;
        };
        let fingerprint = listed.fingerprint.clone();
        let ways = listed.ways.clone();
        let base_status = listed.status;
        let wrong_pin = result.as_ref().is_ok_and(|health| health.wrong_pin);
        let outcome = match &result {
            Ok(health) => ExplicitCheckOutcome::from_health(health),
            Err(failure) => ExplicitCheckOutcome::from_failure_message(&failure.message),
        };
        let checked_at_clock = self.network_map.last_clock();
        self.settings.serving.observations.insert(
            remote,
            RemoteObservation {
                fingerprint,
                ways,
                base_status,
                health: result.map_err(|failure| failure.message),
                wrong_pin,
                outcome,
                checked_at_clock,
            },
        );
        self.reconcile_network_map();
    }

    /// Expires cached Check connectivity observations whenever a remote is
    /// removed, its fingerprint or ways change, or it transitions to
    /// `Available`/`Revoked`/incompatible. Preserves wrong-pin and unreachable
    /// remedy results across the `Remotes` `Unavailable` update triggered by
    /// Check connectivity itself (ADR-0124, #1176).
    pub(crate) fn reconcile_remote_checks(&mut self) {
        let listed = self.model.remotes().listed();
        let by_name: HashMap<&str, &Remote> = listed
            .iter()
            .map(|remote| (remote.name.as_str(), remote))
            .collect();
        self.settings
            .serving
            .connectivity
            .retain(|name, _| by_name.contains_key(name.as_str()));
        self.settings.serving.observations.retain(|name, obs| {
            let Some(remote) = by_name.get(name.as_str()) else {
                return false;
            };
            if remote.fingerprint != obs.fingerprint || remote.ways != obs.ways {
                if let Some(snapshot) = self.settings.serving.connectivity.get_mut(name) {
                    snapshot.last_check_age_ms = None;
                }
                return false;
            }
            let obs_is_unavailable = obs.wrong_pin
                || obs
                    .health
                    .as_ref()
                    .is_ok_and(|health| health.status == RemoteStatus::Unavailable)
                || obs.health.is_err();
            if remote.status == RemoteStatus::Unavailable && obs_is_unavailable {
                obs.base_status = RemoteStatus::Unavailable;
                return true;
            }
            remote.status == obs.base_status
        });
        if let Some(ExpandedRemote { name, pin }) = &mut self.settings.serving.expanded_remote
            && !by_name
                .get(name.as_str())
                .is_some_and(|remote| remote.fingerprint == *pin)
        {
            self.settings.serving.connectivity.remove(name);
            if let Some(renamed) = listed.iter().find(|r| r.fingerprint == *pin) {
                name.clone_from(&renamed.name);
            } else {
                self.settings.serving.expanded_remote = None;
            }
        }
        if let Some((review_remote, _)) = &self.settings.serving.sharing_review
            && !by_name
                .get(review_remote.as_str())
                .is_some_and(|remote| !remote.network_sharing.local_share)
        {
            self.settings.serving.sharing_review = None;
        }
        self.reconcile_fleet_sharing();
    }

    /// Opens or closes the connection-sharing expansion review panel for
    /// outgoing Remote `name`.
    pub(crate) fn open_remote_sharing_review(&mut self, name: &str, tx: &mut Tx) {
        if !self.model.access_reading().ready {
            return;
        }
        let view = &mut self.settings.serving;
        if view
            .sharing_review
            .as_ref()
            .is_some_and(|(remote, _)| remote == name)
        {
            view.sharing_review = None;
        } else {
            view.sharing_review = Some((name.to_owned(), false));
            tx.scroll_into_view_in(
                super::SETTINGS_LIST_KEY,
                remote_part_key(name, "sharing-review-enable"),
            );
        }
        view.sharing_refusal = None;
    }

    /// Toggles the confirmation checkbox inside the open connection-sharing
    /// review panel for outgoing Remote `name`.
    pub(crate) fn toggle_remote_sharing_review_confirm(&mut self, name: &str) {
        if let Some((remote, confirmed)) = self.settings.serving.sharing_review.as_mut()
            && remote == name
        {
            *confirmed = !*confirmed;
        }
    }

    /// Cancels any open connection-sharing review panel for an outgoing Remote.
    pub(crate) fn cancel_remote_sharing_review(&mut self) {
        self.settings.serving.sharing_review = None;
    }

    /// Sends `PUT /v1/pairing/remotes/{name}/network-sharing`. Withdrawing
    /// (`share == false`) takes effect locally immediately without review or
    /// dialling; enabling (`share == true`) is only sent after explicit
    /// confirmation.
    pub(crate) fn set_remote_network_sharing(&mut self, name: &str, share: bool) {
        if !self.model.access_reading().ready {
            return;
        }
        let request_id = self.settings.serving.take_request_id();
        self.settings.serving.sharing_review = None;
        self.settings.serving.sharing_refusal = None;
        self.reply(vec![Ask::Own(OwnRequest::SetRemoteNetworkSharing {
            request_id,
            remote: name.to_owned(),
            share,
        })]);
    }

    /// Applies the answer to [`OwnRequest::SetRemoteNetworkSharing`].
    pub(crate) fn land_remote_network_sharing_set(
        &mut self,
        request_id: u64,
        remote: String,
        result: Result<(), ProviderFailure>,
    ) {
        if self.settings.fleet_sharing.owns_request(request_id) {
            self.land_fleet_sharing_answer(request_id, result.map_err(|failure| failure.message));
            return;
        }
        self.settings.serving.sharing_refusal =
            result.err().map(|failure| (remote, failure.message));
    }

    /// Copies the complete 64-hex fingerprint of paired remote `name`.
    pub(crate) fn copy_remote_fingerprint(&mut self, name: &str, tx: &mut Tx) {
        let Some(remote) = self.model.remotes().named(name) else {
            return;
        };
        self.services.clipboard.copy(tx, remote.fingerprint.clone());
        self.settings.serving.copied_fingerprint = Some(name.to_owned());
    }

    /// Copies the bounded redacted connectivity history account for `name`
    /// (ADR-0124, #1190: excludes names, addresses, fingerprints, IDs, invites,
    /// discovery data, secrets, and credentials).
    pub(crate) fn copy_remote_redacted_history(&mut self, name: &str, tx: &mut Tx) {
        let copy = self
            .settings
            .serving
            .connectivity
            .get(name)
            .map(RemoteConnectivitySnapshot::effective_redacted_history_copy)
            .unwrap_or_else(|| RemoteConnectivitySnapshot::format_redacted_history_copy(&[]));
        self.services.clipboard.copy(tx, copy);
        self.settings.serving.copied_history = Some(name.to_owned());
    }
}

impl Window {
    pub(crate) fn open_serving(&mut self, command: Id, tx: &mut Tx) -> bool {
        if !self.settings.is_open()
            && !self.open_remote_access(
                shaman_client_model::access::AccessTarget::Machines,
                super::AccessOpener::Surface(self.model.key_surface()),
                tx,
            )
        {
            return false;
        }
        if self.settings.group != super::SettingGroup::RemoteAccess {
            self.show_settings_group(super::SettingGroup::RemoteAccess, false, tx);
        }
        if command != Id::ServeOpen
            && self.guard_access_switch(super::switch::Destination::Invite(command), tx)
        {
            return true;
        }
        let key = if self.model.settings().serving.enabled {
            if self.model.serving_needs_retry() {
                RETRY_KEY.to_owned()
            } else {
                let access = self.model.access_reading();
                if command != Id::ServeOpen
                    && !self.model.issuance().pending()
                    && access.ready
                    && access.running == Some(true)
                {
                    let delivery = if command == Id::ServeInvitePhone {
                        command
                    } else {
                        Id::ServeIssueInvite
                    };
                    self.serving_command(delivery, tx);
                }
                "invite-ways".to_owned()
            }
        } else {
            super::row_key("serving.enabled")
        };
        tx.focus_when_shown(key.clone(), true);
        tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, key);
        true
    }

    fn serving_command(
        &mut self,
        command: shaman_client_model::commands::SemanticCommandId,
        tx: &mut Tx,
    ) {
        if matches!(
            command,
            super::SemanticCommandId::ServeInvitePhone
                | super::SemanticCommandId::ServeIssueInvite
                | super::SemanticCommandId::ServeClose
        ) {
            if command != Id::ServeClose && self.model.invite_choices().is_some() {
                self.model.invite_way_command(command, None);
                return;
            }
            self.clear_invite_address();
            self.model.invite_way_command(command, None);
            if matches!(command, Id::ServeIssueInvite | Id::ServeInvitePhone) {
                let now = self.invite_now();
                self.model
                    .acknowledge_invite(now, self.model.live_serial(now));
            }
            tx.focus_when_shown("invite-ways", true);
        } else if command == super::SemanticCommandId::ServeRetry
            && self.model.serving_needs_retry()
        {
            self.defer_for_identity(&shaman_protocol::SettingMutation::ServingEnabled {
                value: Some(true),
            });
        } else if command == super::SemanticCommandId::ServeTurnOff
            && let Some(mutation) = self.model.stop_serving()
        {
            self.send_setting_mutation(
                "serving.enabled",
                mutation.clone(),
                super::PendingIntent::Pin(mutation),
            );
            tx.focus_when_shown(super::row_key("serving.enabled"), true);
        }
    }
}

/// Renders the passive **Serving status** section inside `Remote access`
/// settings showing actual TCP listener state, LAN discovery state, configured
/// hostnames, and all-peer disclosure (including paused peers). Never makes
/// UDP claims and never exposes discovery material.
pub(super) fn summary_section(window: &Window, _stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let listener = window.model.serving_listener();
    let serving = &window.model.settings().serving;
    let summary = PassiveServingSummary::with_udp(
        serving,
        listener,
        window.settings.serving.udp_listener.clone(),
        window.settings.serving.forwarding_warnings.clone(),
        window.model.serving_review().relays,
        Some(window.model.peers().len()),
        true,
    );

    let hostnames_text = if summary.configured_hostnames.is_empty() {
        "Configured hostnames: none".to_owned()
    } else {
        format!(
            "Configured hostnames: {}",
            summary.configured_hostnames.join(", ")
        )
    };

    let mut card = col()
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(6.0)
        .radius(kit.radius.lg)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(
            text(format!("TCP listener: {}", summary.tcp_listener.words()))
                .key(SUMMARY_TCP_KEY)
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .wrap(),
        );

    use shaman_client_model::{
        commands::SemanticCommandId,
        identity_step::{STOP_EFFECTS, TURN_OFF},
    };
    for (key, detail) in [
        ("state", window.model.serving_status()),
        ("ways", window.model.serving_ways()),
        ("stop-effects", STOP_EFFECTS.into()),
    ] {
        card = card.child(
            text(detail.clone())
                .key(format!("{SUMMARY_SECTION_KEY}-{key}"))
                .role("status")
                .label(detail)
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap(),
        );
    }
    if serving.enabled {
        card = card.child(
            Button::new(TURN_OFF)
                .variant(ButtonVariant::Outline)
                .disabled(
                    !window.model.access_reading().ready
                        || window.settings.pending.contains_key("serving.enabled"),
                )
                .on_press(|w: &mut Window, tx: &mut Tx| {
                    w.serving_command(SemanticCommandId::ServeTurnOff, tx)
                })
                .build(kit)
                .key(STOP_KEY)
                .tab_index(super::MAIN_TAB_INDEX)
                .label(TURN_OFF)
                .press_on_return(),
        );
        use shaman_client_model::invite_ways::{Notice, Row, Source};
        let review = window.model.invite_ways();
        let (label, command) = if review.is_some() {
            ("Cancel invite draft", SemanticCommandId::ServeClose)
        } else if window.model.live_serial(window.invite_now()).is_some() {
            ("Create replacement", SemanticCommandId::ServeIssueInvite)
        } else {
            ("Review invite ways", SemanticCommandId::ServeIssueInvite)
        };
        card = card.child(
            Button::new(label)
                .variant(
                    if review.is_none()
                        && window.model.invite_warning(window.invite_now())
                            == Some(shaman_client_model::invite_ways::ALL_UNAVAILABLE)
                    {
                        ButtonVariant::Contrast
                    } else {
                        ButtonVariant::Outline
                    },
                )
                .disabled(
                    window.model.issuance().pending()
                        || review.is_none()
                            && (!window.model.access_reading().ready
                                || window.model.access_reading().running != Some(true)),
                )
                .on_press(move |w: &mut Window, tx: &mut Tx| w.serving_command(command, tx))
                .build(kit)
                .key("invite-ways")
                .tab_index(super::MAIN_TAB_INDEX)
                .label(label)
                .press_on_return(),
        );
        if review.is_none() {
            card = card.child(
                Button::new("Invite a phone")
                    .variant(ButtonVariant::Outline)
                    .disabled(
                        window.model.issuance().pending()
                            || !window.model.access_reading().ready
                            || window.model.access_reading().running != Some(true),
                    )
                    .on_press(|w: &mut Window, tx: &mut Tx| {
                        w.open_serving(SemanticCommandId::ServeInvitePhone, tx);
                    })
                    .build(kit)
                    .key("invite-phone")
                    .tab_index(super::MAIN_TAB_INDEX)
                    .label("Invite a phone")
                    .press_on_return(),
            );
        }
        card = handoff(card, window, kit);
        if let Some(review) = review {
            for Row {
                source,
                selected: checked,
                name,
                recovery,
            } in review.rows
            {
                let key = match &source {
                    Source::Network => "invite-network".into(),
                    Source::Added(a) => format!("invite-added-{a}"),
                    Source::Wsl => "invite-wsl".into(),
                    Source::Relay(a) => format!("invite-relay-{a}"),
                };
                let clear = recovery.is_some();
                let network = source == Source::Network;
                if let Some(action) = recovery {
                    card = card.child(invite_recovery(
                        window,
                        kit,
                        format!("invite-recover-{key}"),
                        action,
                    ));
                    if !checked {
                        card = card.child(
                            text(name.clone())
                                .key(key)
                                .role("status")
                                .label(name)
                                .wrap(),
                        );
                        continue;
                    }
                }
                let label = format!(
                    "{} · {name}",
                    if clear {
                        "Clear"
                    } else if checked {
                        "Included"
                    } else {
                        "Omitted"
                    }
                );
                card = card.child(
                    Button::new(label.clone())
                        .variant(ButtonVariant::Outline)
                        .disabled(
                            !window.model.access_reading().ready
                                || window.model.issuance().pending(),
                        )
                        .on_press(move |w: &mut Window, _: &mut Tx| {
                            w.model.invite_way_command(
                                SemanticCommandId::ServeToggleAddress,
                                Some(source.clone()),
                            );
                        })
                        .build(kit)
                        .key(key)
                        .tab_index(super::MAIN_TAB_INDEX)
                        .label(label)
                        .press_on_return(),
                );
                if network && let Some(label) = review.network_details {
                    card = card.child(
                        Button::new(label)
                            .variant(ButtonVariant::Outline)
                            .on_press(|w: &mut Window, _: &mut Tx| {
                                w.model.invite_way_command(
                                    SemanticCommandId::ServeNetworkDetails,
                                    Some(Source::Network),
                                )
                            })
                            .build(kit)
                            .key("invite-network-details")
                            .tab_index(super::MAIN_TAB_INDEX)
                            .label(label)
                            .press_on_return(),
                    );
                }
            }
            for action in review.remedies {
                use shaman_client_model::invite_ways::Recovery;
                let key = match action {
                    Recovery::Listener => "invite-configure-listener",
                    Recovery::Hostname => "invite-configure-hostname",
                    _ => "invite-add-relay",
                };
                card = card.child(invite_recovery(window, kit, key.into(), action));
            }
            for Notice { key: i, text: note } in review.notices {
                card = card.child(
                    text(note.clone())
                        .key(format!("invite-way-note-{i}"))
                        .role("status")
                        .label(note)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                );
            }
            card = invite_addresses(card, window, kit);
            card = review_access(card, window, kit, review.request);
        }
    }
    if window.model.serving_needs_retry() {
        card = card.child(
            Button::new("Retry serving")
                .variant(ButtonVariant::Outline)
                .disabled(
                    !window.model.access_reading().ready
                        || window.settings.pending.contains_key("serving.enabled"),
                )
                .on_press(|w: &mut Window, tx: &mut Tx| {
                    w.serving_command(SemanticCommandId::ServeRetry, tx)
                })
                .build(kit)
                .key(RETRY_KEY)
                .tab_index(super::MAIN_TAB_INDEX)
                .label("Retry serving")
                .press_on_return(),
        );
    }
    for (key, detail) in window
        .model
        .access_reading()
        .outstanding(shaman_client_model::access::OfferRoute::Desktop)
    {
        card = card.child(
            text(detail)
                .key(format!("{SUMMARY_SECTION_KEY}-{key}"))
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap(),
        );
    }

    if summary.udp_listener != UdpBindStatus::Off {
        card = card.child(
            text(format!("UDP listener: {}", summary.udp_listener.words()))
                .key(SUMMARY_UDP_KEY)
                .font(kit.ty.small)
                .color(match summary.udp_listener {
                    UdpBindStatus::Failed { .. } => theme::role(kit, StatusRole::Warning),
                    _ => c.text_muted,
                })
                .wrap(),
        );
    }

    if !summary.forwarding_warnings.is_empty() {
        let warnings_text = summary
            .forwarding_warnings
            .iter()
            .map(ServingForwardingWarning::message)
            .collect::<Vec<_>>()
            .join("\n");
        card = card.child(
            text(warnings_text)
                .key(SUMMARY_WARNINGS_KEY)
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }

    card = card
        .child(
            text(format!("LAN discovery: {}", summary.discovery.words()))
                .key(SUMMARY_DISCOVERY_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .child(
            text(hostnames_text)
                .key(SUMMARY_HOSTNAMES_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );

    if let Some(disclosure) = summary.disclosure {
        card = card.child(
            text(disclosure)
                .key(SUMMARY_DISCLOSURE_KEY)
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }

    col()
        .key(SUMMARY_SECTION_KEY)
        .role("region")
        .label(SUMMARY_HEADING)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .pt(8.0)
        .pb(8.0)
        .gap(8.0)
        .child(
            text(SUMMARY_HEADING)
                .key(SUMMARY_HEADING_KEY)
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .px(8.0),
        )
        .child(card)
}

pub(super) fn remote_card(window: &Window, remote: &Remote, kit: &Kit) -> El {
    let c = &kit.c;
    let view = &window.settings.serving;
    let checking = window.model.access_reading().is_checking(&remote.name);
    let observation = view.observations.get(&remote.name);
    let discovery = view.browsing_discovery.unwrap_or_else(|| {
        if remote.status == RemoteStatus::Revoked {
            BrowsingDiscoveryState::Idle
        } else {
            BrowsingDiscoveryState::Browsing
        }
    });

    let (effective_status, unreachable_reason, probe_error, wrong_pin) = match observation {
        Some(obs) => match &obs.health {
            Ok(health) => (
                health.status,
                health.unreachable.clone(),
                None,
                obs.wrong_pin,
            ),
            Err(message) => (
                RemoteStatus::Unavailable,
                None,
                Some(message.clone()),
                obs.wrong_pin,
            ),
        },
        None => {
            let origin = shaman_protocol::Outlook::Remote(remote.name.clone());
            let reason = window.model.recovery_reason(&origin).cloned();
            let status = if reason.is_some() {
                RemoteStatus::Unavailable
            } else {
                remote.status
            };
            (status, reason, None, false)
        }
    };

    let (effective_status, unreachable_reason) =
        if shaman_client_model::relays::ends_transport_recovery(remote.status) {
            (remote.status, None)
        } else if effective_status == RemoteStatus::Unavailable {
            (
                effective_status,
                unreachable_reason.filter(|r| window.model.current_transport_reason(r).is_some()),
            )
        } else {
            (effective_status, None)
        };
    let mut effective_remote = remote.clone();
    effective_remote.status = effective_status;
    let presented_ways = remote
        .ways
        .iter()
        .map(|way| {
            let origin = match way {
                Way::Direct(_) => PresentedWayOrigin::AutomaticIp,
                Way::Hostname { .. } => PresentedWayOrigin::ConfiguredHostname,
                Way::Relay(_) => PresentedWayOrigin::Relay,
                Way::Wsl { .. } => PresentedWayOrigin::Wsl,
                Way::Unknown => PresentedWayOrigin::ManualIp,
            };
            let standing = if checking {
                PresentedWayStanding::Checking
            } else if let Way::Relay(address) = way {
                match unreachable_reason.as_ref() {
                    Some(UnreachableReason::RelayLoginNeeded { relay }) if relay == address => {
                        PresentedWayStanding::LoginNeeded
                    }
                    Some(UnreachableReason::RelayDifferentAccounts { relay, .. })
                        if relay == address =>
                    {
                        PresentedWayStanding::OtherAccount
                    }
                    _ => PresentedWayStanding::NotChecked,
                }
            } else if wrong_pin {
                PresentedWayStanding::WrongPin
            } else {
                PresentedWayStanding::NotChecked
            };
            PresentedWay {
                address: way.to_string(),
                origin,
                standing,
                remedy: None,
            }
        })
        .collect();

    let mut details = PassiveRemoteDetails::from_local(
        &effective_remote,
        discovery,
        presented_ways,
        unreachable_reason.as_ref(),
        checking,
    );
    if let Some(obs) = view.connectivity.get(&remote.name) {
        details = details.with_observation(obs);
    }

    let connection_label = if checking {
        "Checking…".to_owned()
    } else {
        details.connection.label().to_owned()
    };
    let access_label = details.access.label.as_str();
    let is_paused = details.access.paused;

    let name_for_check = remote.name.clone();
    let name_for_details = remote.name.clone();
    let name_for_map = remote.name.clone();
    let expanded = view
        .expanded_remote
        .as_ref()
        .is_some_and(|expanded| expanded.name == remote.name && expanded.pin == remote.fingerprint);

    let check_button = if checking {
        crate::controls::busy_button("Checking…", ControlSize::Small, kit)
            .key(remote_part_key(&remote.name, "check"))
    } else {
        Button::new(CHECK_CONNECTIVITY_LABEL)
            .disabled(!window.model.access_reading().ready)
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.connection_action(
                    super::SemanticCommandId::ConnectCheckConnectivity,
                    &name_for_check,
                    tx,
                );
            })
            .build(kit)
            .key(remote_part_key(&remote.name, "check"))
    };

    let details_button = Button::new(if expanded {
        "Hide details"
    } else {
        "Connection details"
    })
    .variant(ButtonVariant::Ghost)
    .control_size(ControlSize::Small)
    .on_press(move |window: &mut Window, tx: &mut Tx| {
        window.connection_action(
            super::SemanticCommandId::ConnectToggleRemoteDetails,
            &name_for_details,
            tx,
        );
    })
    .build(kit)
    .key(remote_part_key(&remote.name, "details-toggle"))
    .expanded(expanded)
    .label(format!("Connection details for {}", remote.name));

    let show_on_map_button = Button::new("Show on network map")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.open_network_map_for_remote(&name_for_map, tx);
        })
        .build(kit)
        .key(remote_part_key(&remote.name, "show-on-map"))
        .label(format!("Show {} on network map", remote.name));

    let header = row()
        .wrap()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(remote.name.clone())
                .key(remote_part_key(&remote.name, "name"))
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(show_on_map_button)
        .child(details_button)
        .child(check_button);

    let status_line = text(format!(
        "Connection: {connection_label} · Access: {access_label}"
    ))
    .key(remote_part_key(&remote.name, "status"))
    .role("status")
    .live_region(LiveRegion::Polite)
    .font(kit.ty.small)
    .color(if is_paused || wrong_pin {
        theme::role(kit, StatusRole::Warning)
    } else {
        c.text_muted
    })
    .wrap();

    let key = |part: &str| remote_part_key(&remote.name, part);
    let network_read_row = text(details.access.network_read_status)
        .key(key("network-read"))
        .font(kit.ty.small)
        .color(if is_paused {
            theme::role(kit, StatusRole::Warning)
        } else {
            c.text_muted
        });
    let sharing_row = super::sharing::sharing_row(
        window.model.access_reading().ready,
        super::sharing::SharingTarget::Remote,
        &remote.name,
        &remote.name,
        &details.access.sharing,
        &key,
        kit,
    );

    let mut card = col()
        .key(remote_row_key(&remote.name))
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(6.0)
        .radius(kit.radius.lg)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(header)
        .child(status_line)
        .child(network_read_row)
        .child(sharing_row);

    let sharing_refusal = window
        .settings
        .serving
        .sharing_refusal
        .as_ref()
        .filter(|(name, _)| name == &remote.name)
        .map(|(_, msg)| msg.as_str());
    let review_confirmed = window
        .settings
        .serving
        .sharing_review
        .as_ref()
        .filter(|(name, _)| name == &remote.name)
        .map(|(_, confirmed)| *confirmed);
    card = super::sharing::append_sharing_panels(
        card,
        window,
        super::sharing::SharingTarget::Remote,
        &remote.name,
        &remote.name,
        &details.access.sharing,
        sharing_refusal,
        review_confirmed,
        &key,
        kit,
    );

    if is_paused {
        card = card.child(
            text(PAUSED_ACCESS_REMEDY)
                .key(remote_part_key(&remote.name, "paused-remedy"))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }

    if wrong_pin {
        card = card.child(
            text(WRONG_PIN_ATTEMPT_MESSAGE)
                .key(remote_part_key(&remote.name, "wrong-pin"))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    } else if let Some(error) = probe_error {
        card = card.child(
            text(error)
                .key(remote_part_key(&remote.name, "probe-error"))
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }

    if let Some(reason) = &unreachable_reason
        && let Some(sentence) = unreachable_reason_actionable_in_full(reason)
    {
        card = card.child(
            text(sentence)
                .key(remote_part_key(&remote.name, "unreachable-detail"))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
        if let shaman_client_model::relays::RecoveryAction::Relay { address, remedy } =
            window.model.recovery_action(
                &shaman_protocol::Outlook::Remote(remote.name.clone()),
                Some(effective_status),
                wrong_pin,
                Some(reason),
            )
        {
            card = card.child(
                Button::new(remedy.label())
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(move |window: &mut Window, tx: &mut Tx| {
                        window.open_relay_remedy(tx, &address, remedy);
                    })
                    .build(kit)
                    .key(remote_part_key(&remote.name, "login-remedy")),
            );
        }
    }

    if expanded {
        card = card.child(remote_details_drawer(window, remote, &details, kit));
    }

    card
}

fn remote_details_drawer(
    window: &Window,
    remote: &Remote,
    details: &PassiveRemoteDetails,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let ways_text = if details.ways.is_empty() {
        "Ways: none saved".to_owned()
    } else {
        let items = details
            .ways
            .iter()
            .map(|way| format!("{} ({})", way.address, way.origin.label()))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Offered ways: {items}")
    };

    let mut drawer = col()
        .key(remote_part_key(&remote.name, "details"))
        .role("group")
        .label(format!("Connection details for {}", remote.name))
        .w_full()
        .min_w(0.0)
        .pt(8.0)
        .gap(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted);

    if let Some(selected_path) = details.selected_work_path {
        drawer = drawer.child(
            text(format!("Carrying selected work: {}", selected_path.label()))
                .key(remote_part_key(&remote.name, "selected-work"))
                .font(kit.ty.small_medium)
                .color(c.text_base)
                .wrap(),
        );
    }

    if !details.connections.is_empty() {
        let conns_text = details
            .connections
            .iter()
            .map(shaman_protocol::ActiveConnectionDetail::label)
            .collect::<Vec<_>>()
            .join(", ");
        drawer = drawer.child(
            text(format!("Active connections: {conns_text}"))
                .key(remote_part_key(&remote.name, "connections"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    if let Some(backup) = details.validated_backup_label() {
        drawer = drawer.child(
            text(format!("Validated backup: {backup}"))
                .key(remote_part_key(&remote.name, "backup"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    if !details.attempts.is_empty() {
        let attempts_text = details
            .attempts
            .iter()
            .map(|a| a.label.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        drawer = drawer.child(
            text(format!("Attempts: {attempts_text}"))
                .key(remote_part_key(&remote.name, "attempts"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    if let Some(check_age) = &details.last_check_age {
        drawer = drawer.child(
            text(check_age.clone())
                .key(remote_part_key(&remote.name, "check-age"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    for (index, line) in details.check_lines().enumerate() {
        drawer = drawer.child(
            text(line.clone())
                .key(remote_part_key(&remote.name, &format!("check-way-{index}")))
                .role("status")
                .label(line)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }
    if let Some(note) = &details.diagnostic_note {
        drawer = drawer.child(
            text(note.clone())
                .key(remote_part_key(&remote.name, "diagnostic"))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }

    drawer = drawer
        .child(
            text(format!("LAN discovery: {}", details.discovery.words()))
                .key(remote_part_key(&remote.name, "discovery"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .child(
            text(ways_text)
                .key(remote_part_key(&remote.name, "ways"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );

    if !details.history.is_empty() {
        let history_lines = details
            .history
            .iter()
            .take(5)
            .map(shaman_protocol::RedactedHistoryEntry::format_line)
            .collect::<Vec<_>>()
            .join("\n");
        drawer = drawer.child(
            text(format!("Recent history (redacted):\n{history_lines}"))
                .key(remote_part_key(&remote.name, "history"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    let history_copy_label =
        if window.settings.serving.copied_history.as_deref() == Some(remote.name.as_str()) {
            "Copied history"
        } else {
            COPY_REDACTED_HISTORY_LABEL
        };
    let name_for_history = remote.name.clone();
    drawer = drawer.child(
        Button::new(history_copy_label)
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.connection_action(
                    super::SemanticCommandId::ConnectCopyRedactedHistory,
                    &name_for_history,
                    tx,
                );
            })
            .build(kit)
            .key(remote_part_key(&remote.name, "copy-history")),
    );

    if let Some(remedy) = details.discovery.remedy() {
        drawer = drawer.child(
            text(remedy)
                .key(remote_part_key(&remote.name, "permission-remedy"))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }

    if let Some(saved) = remote.identity.as_ref().map(describe_saved_identity) {
        if let Some(alg) = saved.algorithm
            && !saved.unknown
        {
            drawer = drawer.child(
                text(format!("Algorithm: {alg}"))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            );
        }
        drawer = drawer.child(
            text(saved.storage_claim)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    let copy_label =
        if window.settings.serving.copied_fingerprint.as_deref() == Some(remote.name.as_str()) {
            "Copied"
        } else {
            "Copy fingerprint"
        };
    let name_for_copy = remote.name.clone();
    drawer.child(
        row()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .child(
                text(format!("Fingerprint: {}", remote.fingerprint))
                    .key(remote_part_key(&remote.name, "fingerprint"))
                    .font(kit.ty.mono)
                    .color(c.text_muted)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            )
            .child(
                Button::new(copy_label)
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(move |window: &mut Window, tx: &mut Tx| {
                        window.copy_remote_fingerprint(&name_for_copy, tx);
                    })
                    .build(kit)
                    .key(remote_part_key(&remote.name, "copy-fingerprint")),
            ),
    )
}

use shaman_client_model::{
    commands::SemanticCommandId as Id,
    invite_ways::{PRESETS, TERMS, lifetime},
    paired_peers::InviteCreationSharingReview,
};
use shaman_protocol::IssueInviteRequest;
use std::time::SystemTime;

#[derive(Clone)]
enum InviteAction {
    Expand,
    Share,
    Create(Box<IssueInviteRequest>),
    Cancel(u64),
    Review(Option<u64>),
    Manage(String),
    Dismiss(u64, String),
    Copy(u64),
    Reveal(u64),
    Qr(u64, bool),
}
impl InviteAction {
    fn command(&self) -> Id {
        match self {
            Self::Create(_) => Id::ServeConfirm,
            Self::Review(_) => Id::ServeRegenerateInvite,
            Self::Manage(_) => Id::PeersOpen,
            Self::Dismiss(..) => Id::ServeClose,
            Self::Cancel(_) => Id::ServeEndInvite,
            Self::Copy(_) => Id::ServeCopyInvite,
            Self::Reveal(_) => Id::ServeRevealInvite,
            Self::Qr(_, true) => Id::ServeShowQrCode,
            Self::Qr(_, false) => Id::ServeHideQrCode,
            _ => Id::ServeInviteGrant,
        }
    }
}
impl Window {
    pub(crate) fn invite_now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(self.session_clock.now().0)
    }
    pub(crate) fn poll_invite(&mut self, tx: &mut Tx) -> bool {
        self.reconcile_interactive();
        let exchange_changed = self.poll_exchange(tx);
        let now = self.invite_now();
        let second = if self.settings.open
            && self.settings.group == shaman_protocol::settings::SettingGroup::RemoteAccess
        {
            self.model
                .private_invite(now)
                .map(|invite| invite.expires_at)
                .or_else(|| {
                    self.model
                        .access_reading()
                        .invite
                        .live
                        .as_ref()
                        .map(|live| live.expires_at)
                })
                .filter(|expiry| *expiry > now)
                .map(|expiry| {
                    let remaining = expiry.duration_since(now).unwrap_or_default();
                    tx.wake_after(remaining.min(std::time::Duration::from_secs(1)));
                    remaining.as_secs()
                })
        } else {
            None
        };
        if second.is_none() && self.model.issuance().showing_qr {
            self.model.show_invite_qr(false, now);
        }
        if !self.model.issuance().showing_qr {
            self.settings.serving.forget_invite_qr();
        }
        let previous = std::mem::replace(&mut self.settings.serving.invite_second, second);
        exchange_changed || previous != second
    }
    pub(super) fn edit_invite_grant(
        &mut self,
        id: Id,
        edit: impl FnOnce(&mut shaman_client_model::invite_ways::Issuance),
    ) {
        if id == Id::ServeInviteGrant {
            self.model.edit_issuance(edit)
        }
    }
    fn issue_invite_action(&mut self, action: InviteAction, tx: &mut Tx) {
        let now = self.invite_now();
        if matches!(action, InviteAction::Review(_) | InviteAction::Cancel(_))
            && self.interactive.as_ref().is_some_and(|a| a.uncertain())
        {
            self.end_interactive();
            if matches!(action, InviteAction::Review(_)) && self.model.invite_choices().is_none() {
                self.serving_command(Id::ServeIssueInvite, tx);
                tx.focus_when_shown("invite-ways", true);
                return;
            }
        }
        let model = &mut self.model;
        match (action.command(), action) {
            (Id::ServeConfirm, InviteAction::Create(review)) => {
                if let Some((id, request)) = model.start_issuance(&review, now) {
                    self.reply(vec![Ask::Own(OwnRequest::IssueInvite(
                        id,
                        Box::new(request),
                    ))]);
                }
            }
            (Id::ServeEndInvite, InviteAction::Cancel(serial)) => {
                if model.live_serial(now) == Some(serial) {
                    self.review_invite_removal(serial, "invite-cancel", tx);
                }
            }
            (Id::ServeRegenerateInvite, InviteAction::Review(seen)) => {
                model.acknowledge_invite(now, seen);
                tx.focus_when_shown("invite-ways", true);
            }
            (Id::PeersOpen, InviteAction::Manage(pin)) => {
                self.focus_machine(Some(pin), true, tx);
            }
            (Id::ServeClose, InviteAction::Dismiss(serial, id)) => {
                self.settings.serving.dismissed_pairing = Some((serial, id));
                tx.focus_when_shown("invite-ways", true);
            }
            (Id::ServeCopyInvite, InviteAction::Copy(serial)) => {
                if let Some(i) = model.private_invite(now).filter(|i| i.serial == serial)
                    && let Some(ok) =
                        self.services
                            .clipboard
                            .copy_invite(tx, i.invite.0.clone(), serial)
                {
                    model.invite_copied(serial, ok);
                }
            }
            (Id::ServeShowQrCode | Id::ServeHideQrCode, InviteAction::Qr(serial, show)) => {
                if model
                    .private_invite(now)
                    .is_some_and(|i| i.serial == serial)
                {
                    model.show_invite_qr(show, now);
                }
            }
            (Id::ServeRevealInvite, InviteAction::Reveal(serial)) => {
                if model
                    .private_invite(now)
                    .is_some_and(|i| i.serial == serial)
                {
                    model.reveal_invite(!model.issuance().revealed);
                }
            }
            (id, InviteAction::Expand) => {
                self.edit_invite_grant(id, |draft| draft.expanded ^= true)
            }
            (id, InviteAction::Share) => self.edit_invite_grant(id, |draft| {
                draft.sharing = Some(!draft.sharing.unwrap_or(true))
            }),
            _ => {}
        }
    }
}
fn invite_button(
    kit: &Kit,
    key: impl Into<String>,
    label: impl Into<String>,
    action: InviteAction,
    disabled: bool,
) -> El {
    let label = label.into();
    Button::new(label.clone())
        .variant(ButtonVariant::Outline)
        .disabled(disabled)
        .on_press(move |w: &mut Window, tx: &mut Tx| w.issue_invite_action(action.clone(), tx))
        .build(kit)
        .key(key.into())
        .tab_index(super::MAIN_TAB_INDEX)
        .label(label)
        .press_on_return()
}
fn invite_note(key: impl Into<String>, note: impl Into<String>, kit: &Kit) -> El {
    let note = note.into();
    text(note.clone())
        .key(key.into())
        .role("status")
        .label(note)
        .font(kit.ty.small)
        .color(kit.c.text_base)
        .wrap()
}
fn review_access(
    mut card: El,
    window: &Window,
    kit: &Kit,
    request: Option<IssueInviteRequest>,
) -> El {
    let model = &window.model;
    let draft = model.issuance();
    let grant = draft.grant.grant();
    let sharing = InviteCreationSharingReview::of(
        grant.reads_network(),
        model.peers(),
        model.remotes().listed(),
    );
    let busy = draft.pending();
    let summary = shaman_client_model::invite_ways::grant_summary(&grant);
    card = card
        .child(invite_note("invite-terms", TERMS, kit))
        .child(invite_note("invite-presets", PRESETS, kit))
        .child(invite_note("invite-grant", summary, kit))
        .child(invite_button(
            kit,
            "invite-access",
            if draft.expanded {
                "Hide permissions"
            } else {
                "Edit permissions"
            },
            InviteAction::Expand,
            busy,
        ));
    if draft.expanded {
        card = card.child(super::peers::invite_controls(window, kit));
    }
    card = card
        .child(invite_note(
            "invite-disclosure",
            format!(
                "{} {}",
                sharing.disclosure,
                sharing.eligible_relationships_summary.unwrap_or_default()
            ),
            kit,
        ))
        .child(invite_button(
            kit,
            "invite-share",
            format!(
                "{} · {}",
                sharing.share_toggle_label,
                if draft.sharing.unwrap_or(true) {
                    "On"
                } else {
                    "Off"
                }
            ),
            InviteAction::Share,
            busy,
        ));
    let live = model.live_serial(window.invite_now());
    if live.is_some() {
        card = card.child(invite_note(
            "invite-replace-warning",
            "Replacing this invite stops every earlier copy from working. \
                 The current invite stays valid until replacement succeeds.",
            kit,
        ));
    }
    if let Some(request) = request {
        if request.reviewed_invite != Some(live.unwrap_or_default()) {
            return card
                .child(invite_note(
                    "invite-changed",
                    "The invite changed. Review the current state before continuing \
                     with your draft.",
                    kit,
                ))
                .child(invite_button(
                    kit,
                    "invite-refresh",
                    "Review changes",
                    InviteAction::Review(live),
                    busy,
                ));
        }
        card = card.child(invite_button(
            kit,
            "invite-create",
            if busy {
                "Creating invite…"
            } else if live.is_some() {
                "Replace invite"
            } else {
                "Create invite"
            },
            InviteAction::Create(Box::new(request)),
            busy,
        ));
    }
    card
}
fn handoff(mut card: El, window: &Window, kit: &Kit) -> El {
    let model = &window.model;
    let now = window.invite_now();
    let standing = &model.access_reading().invite;
    let standing_live = model.live_serial(now);
    if let Some(terms) = model.live_terms(now) {
        card = card.child(invite_note("invite-live-terms", terms, kit));
        if let Some(warning) = model.invite_warning(now) {
            card = card.child(invite_note("invite-warning", warning, kit));
        }
    }
    if let Some(invite) = model.private_invite(now) {
        card = card.child(invite_note("invite-time", lifetime(invite, now), kit));
        card = crate::interactive::controls(window, kit, card, Some(invite.serial));
        if let Some(a) = window
            .interactive
            .as_ref()
            .filter(|a| a.serial == Some(invite.serial))
        {
            if a.uncertain() {
                let serial = invite.serial;
                return card
                    .child(
                        Button::new("Create replacement")
                            .variant(ButtonVariant::Contrast)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                w.issue_invite_action(InviteAction::Review(Some(serial)), tx)
                            })
                            .build(kit)
                            .key("interactive-replace")
                            .tab_index(super::MAIN_TAB_INDEX)
                            .role("button")
                            .label("Create replacement")
                            .press_on_return(),
                    )
                    .child(invite_button(
                        kit,
                        "invite-cancel",
                        "Cancel invite…",
                        InviteAction::Cancel(serial),
                        false,
                    ))
                    .child(crate::interactive::keep_invite(kit, a.id));
            }
            if !a.sent() {
                return card;
            }
        }
        let shown = model.issuance().revealed;
        card = card
            .child(invite_button(
                kit,
                "invite-copy",
                "Copy invite",
                InviteAction::Copy(invite.serial),
                false,
            ))
            .child(invite_button(
                kit,
                "invite-reveal",
                if shown { "Hide invite" } else { "Show invite" },
                InviteAction::Reveal(invite.serial),
                false,
            ));
        let qr = model.issuance().showing_qr;
        card = card.child(invite_button(
            kit,
            "invite-toggle-qr",
            if qr { "Hide QR code" } else { "Show QR code" },
            InviteAction::Qr(invite.serial, !qr),
            false,
        ));
        if qr {
            let mut cache = window.settings.serving.invite_qr.borrow_mut();
            if cache.as_ref().is_some_and(|qr| qr.serial != invite.serial) {
                cache.take();
            }
            let qr = cache.get_or_insert_with(|| InviteRaster {
                serial: invite.serial,
                pixels: crate::theme::invite_pixels(&invite.invite.0),
            });
            card = match &qr.pixels {
                Some((side, pixels)) => card
                    .child(invite_note(
                        "invite-scan",
                        "Scan with Shaman on your phone. Scanning alone does not pair it. Confirm access on the phone.",
                        kit,
                    ))
                    .child(rune::el()
                        .key("invite-qr")
                        .role("image")
                        .label("One-use invite QR code")
                        .size(*side, *side)
                        .pixels(pixels)),
                None => card.child(invite_note(
                    "invite-overflow",
                    "This invite exceeds the QR code limit. Copy the complete invite or choose Invite a phone and review fewer ways before creating a replacement.",
                    kit,
                )),
            };
        }
        if shown {
            if !invite.direct.is_empty() {
                card = card.child(invite_note(
                    "invite-issued-details",
                    shaman_client_model::invite_ways::issued_details(invite),
                    kit,
                ));
            }
            card = card.child(
                text(invite.invite.0.clone())
                    .key("invite-secret")
                    .font(kit.ty.small)
                    .color(kit.c.text_base)
                    .role("text")
                    .label("Complete invite")
                    .selectable(true)
                    .wrap(),
            );
        }
    } else if standing_live.is_some() {
        if model.access_reading().interactive_busy {
            card = card.child(invite_note(
                "interactive-send-status",
                shaman_client_model::interactive::BUSY,
                kit,
            ));
        }
        if let Some(live) = &standing.live {
            card = card.child(invite_note(
                "invite-time",
                shaman_client_model::invite_ways::remaining(live.expires_at, now),
                kit,
            ));
        }
        card = card.child(invite_note(
            "invite-other",
            "Only the client that created the invite can show or copy it.",
            kit,
        ));
    }
    if let Some(serial) = standing_live {
        card = card.child(invite_button(
            kit,
            "invite-cancel",
            "Cancel invite…",
            InviteAction::Cancel(serial),
            !model.access_reading().ready,
        ));
    }
    let show_paired = standing.redeemed_by.as_ref().filter(|peer| {
        model
            .peers()
            .iter()
            .any(|p| p.id == peer.id && p.paired_at == peer.paired_at)
            && !window
                .settings
                .serving
                .dismissed_pairing
                .as_ref()
                .is_some_and(|(serial, id)| *serial == standing.serial && id == &peer.id)
    });
    if let Some(peer) = show_paired {
        let grant = peer.grant.grant().map(|g| g.summary()).unwrap_or_default();
        card = card.child(invite_note(
            "invite-paired",
            format!("Paired with {} · {} · {grant}", peer.name, peer.fingerprint),
            kit,
        ));
        card = card
            .child(invite_button(
                kit,
                "invite-manage",
                "Manage access",
                InviteAction::Manage(peer.fingerprint.clone()),
                false,
            ))
            .child(invite_button(
                kit,
                "invite-dismiss",
                "Dismiss",
                InviteAction::Dismiss(standing.serial, peer.id.clone()),
                false,
            ));
    }
    if let Some(note) = model.issuance().message.as_deref()
        && !(show_paired.is_some() && note == shaman_client_model::invite_ways::INVITE_USED)
    {
        card = card.child(invite_note("invite-result", note, kit));
    }
    card
}

pub(super) const ADDRESS: &str = "invite-address";
impl Window {
    fn focus_shared_hostname(&mut self, entry: &str, tx: &mut Tx) {
        let key = shaman_protocol::settings::keys::SERVING_HOSTNAMES;
        if let Some(index) = super::group_rows(self.settings.schema, self.settings.group)
            .iter()
            .position(|r| r.key == key)
        {
            if !self.settings.list_input(key).text.is_empty()
                && self.settings.list_input(key).text != entry
            {
                self.settings.serving.address_error =
                    Some("Finish the pending hostname in settings before sharing another.".into());
                return;
            }
            if self.settings.list_input(key).text.is_empty() {
                *self.settings.list_input_mut(key) = super::TextEdit::new(entry);
            }
            self.settings.serving.address_error = None;
            self.focus_text_list_input(index, key, true, tx);
        }
    }
    fn clear_invite_address(&mut self) {
        self.settings.list_inputs.remove(ADDRESS);
        self.settings.serving.editing_address = None;
        self.settings.serving.address_error = None;
    }
    // Only the field, focus and navigation live in the window. Both clients
    // review, replace and remove entries through the same invite choices.
    fn address_editor_command(
        &mut self,
        command: super::SemanticCommandId,
        entry: &str,
        tx: &mut Tx,
    ) {
        use super::SemanticCommandId as Id;
        if self.model.issuance().pending() {
            return;
        }
        match command {
            Id::ServeEditAddress | Id::ServeShareHostname => {
                let Some(choices) = self.model.invite_choices() else {
                    return;
                };
                match choices.extras.review(command, entry) {
                    Ok(prompt) if prompt.sharing => {
                        self.focus_shared_hostname(&prompt.buffer, tx);
                        return;
                    }
                    Ok(prompt) => {
                        self.settings.serving.editing_address = prompt.original;
                        self.settings.serving.address_error = None;
                        *self.settings.list_input_mut(ADDRESS) =
                            super::TextEdit::new(&prompt.buffer);
                    }
                    Err(error) => self.settings.serving.address_error = Some(error),
                }
            }
            Id::ServeToggleAddress => {
                self.model.invite_way_command(
                    command,
                    Some(shaman_client_model::invite_ways::Source::Added(
                        entry.into(),
                    )),
                );
                if self.settings.serving.editing_address.as_deref() == Some(entry) {
                    self.clear_invite_address();
                }
            }
            Id::ServeDirectExtraCancel => self.clear_invite_address(),
            Id::ServeDirectExtraConfirm => {
                let raw = &self.settings.list_input(ADDRESS).text;
                let original = self.settings.serving.editing_address.as_deref();
                match self
                    .model
                    .invite_extras_mut()
                    .and_then(|extras| extras.save_endpoint(original, raw))
                {
                    Ok(()) => self.clear_invite_address(),
                    Err(error) => self.settings.serving.address_error = Some(error),
                }
            }
            _ => unreachable!(),
        }
        tx.focus_when_shown(ADDRESS, true);
        tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, ADDRESS);
    }
}

fn invite_addresses(mut card: El, window: &Window, kit: &Kit) -> El {
    use super::SemanticCommandId as Id;
    let issuance = window.model.issuance();
    let editing = window.settings.serving.editing_address.is_some();
    let button = |key: String, label: String, id, entry: String| {
        Button::new(label.clone())
            .disabled(issuance.pending())
            .on_press(move |w: &mut Window, tx: &mut Tx| w.address_editor_command(id, &entry, tx))
            .build(kit)
            .key(key)
            .label(label)
            .tab_index(super::MAIN_TAB_INDEX)
            .press_on_return()
    };
    let note = |key: &str, value: &str| invite_note(key.to_owned(), value, kit);
    card = card.child(note(
        "invite-forwarding",
        shaman_client_model::invite_ways::FORWARDING,
    ));
    card = card
        .child(
            rune_kit::TextInput::new(window.settings.list_input(ADDRESS))
                .label("Address for this invite")
                .disabled(issuance.pending())
                .invalid(window.settings.serving.address_error.is_some())
                .placeholder("host.example:443 (udp 8443)")
                .width(None)
                .on_edit(|w: &mut Window| w.settings.list_input_mut(ADDRESS))
                .build(kit)
                .key(ADDRESS)
                .tab_index(super::MAIN_TAB_INDEX)
                .role("textbox")
                .label("Address for this invite"),
        )
        .child(button(
            "invite-address-save".into(),
            if editing {
                "Save address"
            } else {
                "Add address"
            }
            .into(),
            Id::ServeDirectExtraConfirm,
            String::new(),
        ));
    if editing {
        card = card.child(button(
            "invite-address-cancel".into(),
            "Cancel address edit".into(),
            Id::ServeDirectExtraCancel,
            String::new(),
        ));
    }
    if let Some(error) = &window.settings.serving.address_error {
        card = card.child(
            text(error.clone())
                .key("invite-address-error")
                .role("alert")
                .label(error.clone())
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }
    let extras = &window
        .model
        .invite_choices()
        .expect("open invitation")
        .extras;
    let names = extras
        .names
        .iter()
        .map(|n| (n.to_string(), n.resolve_effective(None), true));
    let ips = extras
        .manual
        .iter()
        .map(|ip| (ip.to_string(), Some(ip.ports), false));
    for (entry, ports, hostname) in names.chain(ips) {
        card = card.child(note(
            &format!("invite-details-{entry}"),
            &format!(
                "{entry} · {}",
                shaman_client_model::invite_ways::port_details(
                    window.model.serving_listener(),
                    window.model.invite_sources(),
                    ports
                )
            ),
        ));
        for (action, id) in [
            ("Edit", Id::ServeEditAddress),
            ("Remove", Id::ServeToggleAddress),
        ] {
            card = card.child(button(
                format!("invite-{}-{entry}", action.to_ascii_lowercase()),
                format!("{action} {entry}"),
                id,
                entry.clone(),
            ));
        }
        if hostname {
            let explanation = "Saving in hostname settings shares this name with all paired devices, including paused devices, while the listener is open. Review it there and choose Add to confirm.";
            card = card
                .child(note(&format!("invite-persist-{entry}"), explanation))
                .child(button(
                    format!("invite-share-{entry}"),
                    format!("Share {entry} with all paired devices"),
                    Id::ServeShareHostname,
                    entry,
                ));
        }
    }
    card
}

fn invite_recovery(
    window: &Window,
    kit: &Kit,
    key: String,
    action: shaman_client_model::invite_ways::Recovery,
) -> El {
    use shaman_client_model::{
        commands::SemanticCommandId as Id, invite_ways::Recovery, relays::RelayRemedy,
    };
    let label = action.label();
    let (command, target) = match action {
        Recovery::Listener => (Id::SettingsRowOpen, super::row_key("serving.listener")),
        Recovery::Hostname => (Id::SettingsRowOpen, super::row_key("serving.hostnames")),
        Recovery::Login(a) => (Id::ServeRelayLogin, a),
        Recovery::Serve(a) => (Id::ServeRelayServeThrough, format!("relay-serve-{a}")),
        Recovery::Restore(a) => (Id::ServeRelayAdd, a),
        Recovery::AddRelay => (Id::ServeRelayAdd, String::new()),
    };
    Button::new(label)
        .variant(ButtonVariant::Outline)
        .disabled(!window.model.access_reading().ready)
        .on_press(move |w: &mut Window, tx: &mut Tx| match command {
            Id::ServeRelayLogin => w.open_relay_remedy(tx, &target, RelayRemedy::Login),
            Id::ServeRelayAdd => w.open_relay_remedy(tx, &target, RelayRemedy::Add),
            Id::SettingsRowOpen | Id::ServeRelayServeThrough => {
                tx.focus_when_shown(target.clone(), true);
                tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, target.clone());
            }
            _ => unreachable!(),
        })
        .build(kit)
        .key(key)
        .tab_index(super::MAIN_TAB_INDEX)
        .label(label)
        .press_on_return()
}
