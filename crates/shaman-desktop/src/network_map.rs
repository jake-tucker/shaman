//! Dedicated desktop network map view (`#1277`): shows this machine's pairings in Rune Kit's
//! `NodeGraph` and an equivalent searchable list, in place or in separate windows.
//!
//! Reads only existing local state from `ClientModel` (known Remotes, enrolled Peers, Landing's Origin, and any
//! already-recorded passive observations) without initiating discovery, prompts, probes, or dials.

pub(crate) mod model;
#[cfg(test)]
mod tests;
pub(crate) mod view;

use std::collections::{BTreeMap, HashMap};

use rune::{Cx, El, Icon, Key, KeyEvent, LiveRegion, SharedWindowSpec, Tx, col, el, row};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::keys::KeySurface;

use crate::theme;
use crate::window::Window;

use model::{MapSelection, NetworkMapSnapshot, NetworkMapWindow};

/// Element key for the Sidebar footer's network map toggle button.
pub(crate) const NETWORK_MAP_BUTTON_KEY: &str = "sidebar-network-map";

/// Network topology icon drawn in the Sidebar footer beside Issues (1pt stroke).
pub(crate) static NETWORK_MAP_ICON: Icon = Icon {
    name: "shaman-network-map",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="3.25" cy="4" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="12.75" cy="4" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="12.75" cy="12" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M6.4 6.7 4.4 5.1M9.6 6.7l2-1.6M9.6 9.3l2 1.6" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

/// Which network map instance a UI interaction targets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MapTarget {
    /// The in-place network map hosted in the main window's work area.
    InPlace,
    /// A detached secondary window keyed by its Rune `SharedWindowSpec` key.
    Detached(String),
}

/// Which top-level view was active before the in-place network map opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReturnView {
    Sessions,
    Settings,
    Issues,
    Metrics,
}

/// Where closing the in-place network map should return the user and keyboard focus.
#[derive(Clone, Debug)]
struct ReturnTarget {
    surface: Option<KeySurface>,
    view: ReturnView,
    pairing: Option<MapSelection>,
}

/// Host state held on `Window` for the in-place network map and any detached network map windows.
///
/// All open map windows share one `NetworkMapSnapshot` derived from `Window::model`'s existing
/// local state, while each window owns its own selection, presentation, search, filters,
/// Back/Forward history, viewport, and manual node positions.
pub(crate) struct NetworkMapHost {
    in_place: Option<NetworkMapWindow>,
    detached: BTreeMap<String, NetworkMapWindow>,
    next_window_id: u64,
    return_to: Option<ReturnTarget>,
    snapshot: NetworkMapSnapshot,
    /// Local user-entered group labels keyed by continuity-scoped `group_id`
    /// (`lan:<browse_generation>:<interface_index>`). Memory-only and pruned
    /// whenever a group disappears on expiry, denial, roam, or wake (`#1286`).
    local_group_labels: HashMap<String, String>,
    /// Last monotonic UI clock observed by `poll`, used to stamp received
    /// discovery snapshots and expire them deterministically.
    last_clock: Option<f64>,
    /// Monotonic UI clock when the last passive loopback refresh was requested
    /// while a network map window was open.
    last_passive_refresh_at: Option<f64>,
    /// Last displayed elapsed-seconds bucket for live discovery age ticks.
    last_discovery_tick_sec: Option<u64>,
    /// Last displayed elapsed-seconds bucket for live connection primary/backup
    /// evidence age ticks (`#1280`).
    last_connectivity_tick_sec: Option<u64>,
    /// Current remotely obtained topology & source coverage while any map
    /// window is open. Cleared immediately when the last map closes (`#1295`).
    remote_topology: shaman_protocol::RemoteNetworkTopologySnapshot,
    /// Monotonic revision of the last accepted remote topology snapshot (never
    /// reset on purge/close within the same Server epoch so delayed replies
    /// cannot resurrect withdrawn data).
    remote_topology_revision: u64,
    /// Per-Server-process epoch of the last accepted remote topology snapshot;
    /// a new non-zero epoch from a restarted Server resets the revision fence.
    remote_topology_epoch: u64,
    /// Shared per-connection local traffic rate sampler across visible map
    /// windows (`#1252`, `#1282`).
    traffic_sampler: shaman_protocol::TrafficRateSampler,
    /// Monotonic request ID fencing on-demand remote connection detail reveals
    /// (`#1298`) so late replies after leaving inspection, Back, replacement,
    /// withdrawal, or stream loss are dropped.
    next_remote_detail_request_id: u64,
}

impl Default for NetworkMapHost {
    fn default() -> Self {
        let empty_discovery = shaman_protocol::LocalDiscoverySnapshot::default();
        let empty_labels = HashMap::new();
        let empty_connectivity = HashMap::new();
        let empty_remote = shaman_protocol::RemoteNetworkTopologySnapshot::default();
        let empty_incoming_history = HashMap::new();
        let empty_sampler = shaman_protocol::TrafficRateSampler::default();
        let empty_checks = HashMap::new();
        Self {
            in_place: None,
            detached: BTreeMap::new(),
            next_window_id: 1,
            return_to: None,
            snapshot: NetworkMapSnapshot::from_parts(
                None,
                None,
                &[],
                &[],
                model::LocalNetworkEvidence {
                    passive_connectivity: &empty_connectivity,
                    incoming_history: &empty_incoming_history,
                    live_connections: &[],
                    passive_loaded: false,
                    standing: model::EvidenceStanding::Unavailable,
                    connectivity_elapsed_ms: 0,
                    connectivity_stream_stale: false,
                    local_discovery: &empty_discovery,
                    discovery_elapsed_ms: 0,
                    local_group_labels: &empty_labels,
                    remote_topology: &empty_remote,
                    traffic_sampler: &empty_sampler,
                    check_standings: &empty_checks,
                    tailscale_enabled: true,
                    tailscale_status: shaman_protocol::TailscaleStatusStanding::Unavailable,
                    tailscale_sample_age_ms: None,
                    tailscale_sample_ttl_ms: None,
                },
            ),
            local_group_labels: HashMap::new(),
            last_clock: None,
            last_passive_refresh_at: None,
            last_discovery_tick_sec: None,
            last_connectivity_tick_sec: None,
            remote_topology: empty_remote,
            remote_topology_revision: 0,
            remote_topology_epoch: 0,
            traffic_sampler: shaman_protocol::TrafficRateSampler::default(),
            next_remote_detail_request_id: 1,
        }
    }
}

impl NetworkMapHost {
    pub(crate) fn is_open_in_place(&self) -> bool {
        self.in_place.is_some()
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_recent_changes(&mut self, expanded: bool, selected_sequence: Option<u64>) {
        if let Some(map) = self.in_place.as_mut() {
            map.recent_changes_expanded = expanded;
            map.selected_history_sequence = selected_sequence;
        }
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_network_details_revealed(&mut self, revealed: bool) {
        if let Some(map) = self.in_place.as_mut() {
            if revealed {
                map.reveal_network_details(&self.snapshot);
            } else {
                map.hide_and_release_network_details();
            }
        }
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_remote_connection_detail(
        &mut self,
        detail: shaman_protocol::DisclosedConnectionDetail,
    ) {
        if let Some(map) = self.in_place.as_mut() {
            let selection = map.selection.clone();
            map.remote_detail_state =
                Some(Box::new(model::RemoteConnectionDetailState::Revealed {
                    selection,
                    detail: Box::new(detail),
                }));
        }
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_remote_connection_detail_unavailable(
        &mut self,
        status: shaman_protocol::RemoteConnectionDetailStatus,
    ) {
        if let Some(map) = self.in_place.as_mut() {
            let selection = map.selection.clone();
            map.remote_detail_state =
                Some(Box::new(model::RemoteConnectionDetailState::Unavailable {
                    selection,
                    status,
                }));
        }
    }

    pub(crate) fn any_open(&self) -> bool {
        self.in_place.is_some() || !self.detached.is_empty()
    }

    pub(crate) fn last_clock(&self) -> Option<f64> {
        self.last_clock
    }

    pub(crate) fn snapshot(&self) -> &NetworkMapSnapshot {
        &self.snapshot
    }

    pub(crate) fn window(&self, target: &MapTarget) -> Option<&NetworkMapWindow> {
        match target {
            MapTarget::InPlace => self.in_place.as_ref(),
            MapTarget::Detached(key) => self.detached.get(key),
        }
    }

    pub(crate) fn window_mut(&mut self, target: &MapTarget) -> Option<&mut NetworkMapWindow> {
        match target {
            MapTarget::InPlace => self.in_place.as_mut(),
            MapTarget::Detached(key) => self.detached.get_mut(key),
        }
    }

    #[cfg(test)]
    pub(crate) fn detached_keys(&self) -> Vec<String> {
        self.detached.keys().cloned().collect()
    }

    pub(crate) fn clear_selected_connection_continuity(&mut self) {
        if let Some(in_place) = &mut self.in_place {
            in_place.last_selected_connection = None;
            in_place.ended_connection = None;
        }
        for detached in self.detached.values_mut() {
            detached.last_selected_connection = None;
            detached.ended_connection = None;
        }
    }

    pub(crate) fn sample_traffic_rates(
        &mut self,
        server_epoch: u64,
        clock: Option<f64>,
        connections: &[shaman_protocol::LiveConnectionRecord],
    ) {
        let fallback_now_ms = clock
            .map(|c| (c.max(0.0) * 1000.0).round() as u64)
            .unwrap_or(0);
        self.traffic_sampler
            .sample_all(server_epoch, fallback_now_ms, connections);
    }

    pub(crate) fn invalidate_traffic_rates(&mut self) {
        self.traffic_sampler.invalidate_all();
    }

    fn close_detached(&mut self, key: &str) {
        self.detached.remove(key);
    }

    fn refresh_snapshot(
        &mut self,
        snapshot: NetworkMapSnapshot,
        handoff_emphasis_duration: std::time::Duration,
    ) {
        self.local_group_labels
            .retain(|group_id, _| snapshot.discovery_group(group_id).is_some());
        self.snapshot = snapshot;
        if let Some(in_place) = &mut self.in_place {
            in_place.handoff_emphasis_duration = handoff_emphasis_duration;
            in_place.reconcile(&self.snapshot);
        }
        for detached in self.detached.values_mut() {
            detached.handoff_emphasis_duration = handoff_emphasis_duration;
            detached.reconcile(&self.snapshot);
        }
    }
}

/// Applies a mutation to one network map window (`InPlace` or `Detached`) without disturbing
/// sibling windows when mutating a detached window.
pub(crate) fn mutate_target(
    window: &mut Window,
    target: &MapTarget,
    tx: &mut Tx,
    f: impl FnOnce(&mut NetworkMapWindow, &NetworkMapSnapshot, &mut Tx),
) {
    let snapshot = window.network_map.snapshot.clone();
    if let Some(map) = window.network_map.window_mut(target) {
        f(map, &snapshot, tx);
        if matches!(target, MapTarget::Detached(_)) {
            tx.local_only();
        }
    }
}

/// The network map toggle button in the Sidebar's footer, beside Issues.
pub(crate) fn sidebar_button(window: &Window, kit: &Kit) -> El {
    let open = window.network_map_open();
    let label = if open {
        "Close network map"
    } else {
        "Open network map"
    };
    IconButton::new(&NETWORK_MAP_ICON)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .expanded(open)
        .label(label)
        .on_press(|window: &mut Window, tx: &mut Tx| {
            if window.network_map_open() {
                window.close_network_map(tx);
            } else {
                window.open_network_map(tx);
            }
        })
        .build(kit)
        .key(NETWORK_MAP_BUTTON_KEY)
        .help(label)
        .preserve_focus_on_press(true)
}

/// Shared layout for a detached network map window (side-by-side inspector at >= 720pt, bottom
/// sheet in narrower windows). Used by headless tests.
#[cfg(test)]
pub(crate) fn detached_layout(window: &Window, target: &MapTarget, width: f32, kit: &Kit) -> El {
    detached_layout_with_motion(window, target, width, kit, false)
}

/// Shared layout for a detached network map window with explicit reduced-motion preference.
pub(crate) fn detached_layout_with_motion(
    window: &Window,
    target: &MapTarget,
    width: f32,
    kit: &Kit,
    reduced_motion: bool,
) -> El {
    let inspector_open = window
        .network_map
        .window(target)
        .is_some_and(|m| m.inspector_open);

    if inspector_open && width >= 720.0 {
        row()
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .child(
                col()
                    .grow(1.0)
                    .h_full()
                    .min_w(0.0)
                    .min_h(0.0)
                    .child(view::view_main(window, target, kit, reduced_motion)),
            )
            .child(
                col()
                    .w(320.0)
                    .h_full()
                    .min_h(0.0)
                    .border_sides([0.0, 0.0, 0.0, 1.0], kit.c.border_base)
                    .child(view::view_inspector(window, target, kit)),
            )
    } else if inspector_open {
        // Narrow window: stack inspector below main map as a bottom sheet.
        col()
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .child(col().w_full().grow(1.0).min_h(0.0).child(view::view_main(
                window,
                target,
                kit,
                reduced_motion,
            )))
            .child(
                col()
                    .w_full()
                    .h(260.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_base)
                    .child(view::view_inspector(window, target, kit)),
            )
    } else {
        view::view_main(window, target, kit, reduced_motion)
    }
}

/// Draws a detached network map window (`SharedWindowSpec<Window>`).
fn detached_view(window: &Window, cx: &mut Cx<Window>) -> El {
    let Some(key) = cx.window_key().map(str::to_owned) else {
        return el().w_full().h_full();
    };
    let form = theme::form(window.pinned(), || {
        window.services.appearance.system(cx.env())
    });
    let styles = theme::styles(window.theme, form);
    let kit = &styles.kit;
    let target = MapTarget::Detached(key);
    let width = cx.visible_viewport()[2];
    detached_layout_with_motion(window, &target, width, kit, cx.is_reduced_motion())
}

fn detached_on_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(key) = tx.window_key().map(str::to_owned) else {
        return false;
    };
    let target = MapTarget::Detached(key);
    if ev.key == Key::Escape {
        if window.dismiss_network_map_layer(&target, tx) {
            tx.local_only();
            return true;
        }
        tx.close_window();
        return true;
    }
    window.handle_network_map_key_for(&target, ev, tx)
}

fn detached_closed(window: &mut Window, tx: &mut Tx) {
    if let Some(key) = tx.window_key().map(str::to_owned) {
        window.network_map.close_detached(&key);
        window.sync_local_connectivity_subscription();
    }
}

fn detached_visibility(window: &mut Window, visible: bool, tx: &mut Tx) {
    if let Some(key) = tx.window_key().map(str::to_owned) {
        window.set_detached_network_map_visible(&key, visible);
    }
}

fn detached_focus(window: &mut Window, focused: bool, tx: &mut Tx) {
    if !focused && let Some(key) = tx.window_key().map(str::to_owned) {
        if let Some(detached) = window.network_map.detached.get_mut(&key) {
            detached.hide_and_release_network_details();
            detached.copied_diagnostics = false;
        }
        tx.local_only();
    }
}

/// Drives live discovery age ticks, local TTL expiry, and passive loopback
/// refreshes while any network map window (in-place or detached) is open
/// (`#1286`). Performs zero work when all map windows are closed.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let dt = window
        .network_map
        .last_clock
        .map(|prev| std::time::Duration::from_secs_f64((clock - prev).max(0.0)))
        .unwrap_or(std::time::Duration::ZERO);
    window.network_map.last_clock = Some(clock);
    let any_visible = (window.network_map.is_open_in_place() && tx.window_visible())
        || window.network_map.detached.values().any(|w| w.visible);
    if !any_visible {
        window.network_map.last_passive_refresh_at = None;
        window.network_map.last_discovery_tick_sec = None;
        window.network_map.last_connectivity_tick_sec = None;
        window.network_map.invalidate_traffic_rates();
        return false;
    }

    let mut changed = false;
    let mut next_wake: Option<std::time::Duration> = None;

    // 0. Count down and expire any brief handoff emphasis banners (#1284).
    if let Some(in_place) = window.network_map.in_place.as_mut() {
        let (expired, wake) = in_place.advance_handoff_emphasis(dt);
        if expired {
            changed = true;
        }
        if let Some(w) = wake {
            next_wake = Some(match next_wake {
                Some(existing) => existing.min(w),
                None => w,
            });
        }
    }
    for detached in window.network_map.detached.values_mut() {
        let (expired, wake) = detached.advance_handoff_emphasis(dt);
        if expired {
            changed = true;
        }
        if let Some(w) = wake {
            next_wake = Some(match next_wake {
                Some(existing) => existing.min(w),
                None => w,
            });
        }
    }

    // 1. Check 30 s local connectivity stream staleness (`#1280`): if no
    //    snapshot, update, or 10 s delivery heartbeat has arrived within
    //    `network_map_stream_stale`, mark live claims temporarily stale
    //    immediately and request a fresh resnapshot while keeping saved
    //    pairings visible.
    let stale_after = window.timings.network_map_stream_stale.as_secs_f64();
    if stale_after > 0.0 && !window.settings.serving.connectivity_stream_stale() {
        if window
            .settings
            .serving
            .connectivity_stream_progress_at()
            .is_none()
            && (!window.settings.serving.live_connections().is_empty()
                || window.settings.serving.passive_diagnostics_loaded())
        {
            window
                .settings
                .serving
                .stamp_connectivity_stream_progress(clock);
        }
        if let Some(last_progress) = window.settings.serving.connectivity_stream_progress_at() {
            let silence = (clock - last_progress).max(0.0);
            if silence >= stale_after {
                window.land_local_connectivity_stream_lost();
                window.reply(vec![crate::run::Ask::Own(
                    crate::run::own::OwnRequest::ResnapshotLocalConnectivity,
                )]);
                changed = true;
            } else {
                let remaining =
                    std::time::Duration::from_secs_f64((stale_after - silence).max(0.001));
                next_wake = Some(remaining);
            }
        }
    }

    // 2. Advance live primary response and independent backup validation ages
    //    once per second while live connections are displayed (`#1280`).
    //    Delivery heartbeats never reset these ages.
    let conn_elapsed_ms = window
        .settings
        .serving
        .stamp_and_connectivity_elapsed_ms(clock);
    if !window.settings.serving.live_connections().is_empty()
        || window.model.access_reading().checking().next().is_some()
        || window.settings.serving.has_explicit_checks()
    {
        let tick_ms = if !window.settings.serving.live_connections().is_empty() {
            conn_elapsed_ms
        } else {
            (clock.max(0.0) * 1000.0) as u64
        };
        let conn_sec = tick_ms / 1000;
        if window.network_map.last_connectivity_tick_sec != Some(conn_sec) {
            window.network_map.last_connectivity_tick_sec = Some(conn_sec);
            window.reconcile_network_map();
            changed = true;
        }
        let ms_to_next_sec = (1000 - (tick_ms % 1000)).max(1);
        let age_wake = std::time::Duration::from_millis(ms_to_next_sec);
        next_wake = Some(match next_wake {
            Some(existing) => existing.min(age_wake),
            None => age_wake,
        });
    } else {
        window.network_map.last_connectivity_tick_sec = None;
    }

    let elapsed_ms = window
        .settings
        .serving
        .stamp_and_discovery_elapsed_ms(clock);

    // 3. Expire any stale local discovery entries or inferred-group corroboration
    //    immediately and advance live displayed ages once per second while groups
    //    are visible.
    if !window.network_map.snapshot.discovery_groups.is_empty() {
        let elapsed_sec = elapsed_ms / 1000;
        let raw_discovery = window.settings.serving.passive_local_discovery();
        let has_expired = raw_discovery
            .groups
            .iter()
            .flat_map(|g| &g.associations)
            .any(|a| elapsed_ms >= a.expires_in_ms)
            || raw_discovery
                .inferred_groups
                .iter()
                .any(|inf| elapsed_ms >= inf.corroboration_expires_in_ms);
        if has_expired || window.network_map.last_discovery_tick_sec != Some(elapsed_sec) {
            window.network_map.last_discovery_tick_sec = Some(elapsed_sec);
            window.reconcile_network_map();
            changed = true;
        }
    } else {
        window.network_map.last_discovery_tick_sec = None;
    }

    // 4. Schedule passive loopback refreshes on the shared 1s sampler cadence
    //    while at least one map window is visible (never initiates peer dials,
    //    discovery, or OS permission prompts).
    let interval = window.timings.network_map_refresh.as_secs_f64();
    if interval > 0.0 {
        let last_refresh = *window
            .network_map
            .last_passive_refresh_at
            .get_or_insert(clock);
        let refresh_wake = if clock - last_refresh >= interval {
            window.network_map.last_passive_refresh_at = Some(clock);
            window.read_passive_serving_diagnostics();
            window.timings.network_map_refresh
        } else {
            let remaining = (interval - (clock - last_refresh)).max(0.001);
            std::time::Duration::from_secs_f64(remaining)
        };
        next_wake = Some(match next_wake {
            Some(existing) => existing.min(refresh_wake),
            None => refresh_wake,
        });
    }

    // Also wake on the earliest remaining TTL expiry (member announcement or
    // inferred-group corroboration) so short-lived entries or splits happen on
    // time even before the next refresh tick.
    let min_member_ttl = window
        .network_map
        .snapshot
        .discovery_groups
        .iter()
        .flat_map(|g| &g.members)
        .map(|m| m.expires_in_ms)
        .min();
    let min_corroboration_ttl = window
        .network_map
        .snapshot
        .discovery_groups
        .iter()
        .filter_map(|g| {
            g.inference
                .as_ref()
                .map(|inf| inf.corroboration_expires_in_ms)
        })
        .min();
    if let Some(min_ttl_ms) = match (min_member_ttl, min_corroboration_ttl) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    } {
        let ttl_wake = std::time::Duration::from_millis(min_ttl_ms.max(1));
        next_wake = Some(match next_wake {
            Some(existing) => existing.min(ttl_wake),
            None => ttl_wake,
        });
    }

    if let Some(delay) = next_wake {
        tx.wake_after(delay);
    }

    changed
}

impl Window {
    /// Whether the network map is currently open in place in the main window.
    pub(crate) fn network_map_open(&self) -> bool {
        self.network_map.is_open_in_place()
    }

    /// Rebuilds the shared passive network map snapshot from existing local state and reconciles
    /// all open network map windows (in-place and detached). Never triggers network work.
    pub(crate) fn reconcile_network_map(&mut self) {
        let elapsed_ms = self
            .settings
            .serving
            .discovery_elapsed_ms(self.network_map.last_clock);
        let connectivity_elapsed_ms = self
            .settings
            .serving
            .connectivity_elapsed_ms(self.network_map.last_clock);
        let check_standings = self.settings.serving.check_standings(
            self.network_map.last_clock,
            connectivity_elapsed_ms,
            self.model.access_reading(),
        );
        let snapshot = NetworkMapSnapshot::from_local(
            &self.model,
            model::LocalNetworkEvidence {
                passive_connectivity: self.settings.serving.passive_connectivity(),
                incoming_history: self.settings.serving.incoming_history(),
                live_connections: self.settings.serving.live_connections(),
                passive_loaded: self.settings.serving.passive_diagnostics_loaded(),
                standing: model::EvidenceStanding::Unavailable,
                connectivity_elapsed_ms,
                connectivity_stream_stale: self.settings.serving.connectivity_stream_stale(),
                local_discovery: self.settings.serving.passive_local_discovery(),
                discovery_elapsed_ms: elapsed_ms,
                local_group_labels: &self.network_map.local_group_labels,
                remote_topology: &self.network_map.remote_topology,
                traffic_sampler: &self.network_map.traffic_sampler,
                check_standings: &check_standings,
                tailscale_enabled: self.model.settings().network_map.tailscale,
                tailscale_status: self.settings.serving.tailscale_status(),
                tailscale_sample_age_ms: self.settings.serving.tailscale_sample_age_ms(),
                tailscale_sample_ttl_ms: self.settings.serving.tailscale_sample_ttl_ms(),
            },
        );
        self.network_map
            .refresh_snapshot(snapshot, self.timings.network_map_handoff_emphasis);
    }

    /// Lands a revisioned remote topology & source coverage snapshot from the
    /// loopback SSE stream, accepting a fresh Server epoch after restart while
    /// rejecting delayed/superseded replies within the same epoch and ignoring
    /// updates when no map window is open (`#1295`).
    pub(crate) fn land_remote_topology_snapshot(
        &mut self,
        snapshot: shaman_protocol::RemoteNetworkTopologySnapshot,
    ) {
        if !self.network_map.any_open() {
            return;
        }
        let new_epoch = snapshot.server_epoch != 0
            && snapshot.server_epoch != self.network_map.remote_topology_epoch;
        if !new_epoch && snapshot.revision <= self.network_map.remote_topology_revision {
            return;
        }
        if snapshot.server_epoch != 0 {
            self.network_map.remote_topology_epoch = snapshot.server_epoch;
        }
        self.network_map.remote_topology_revision = snapshot.revision;
        self.network_map.remote_topology = snapshot;
        self.reconcile_network_map();
    }

    /// Clears remote topology state and resets the Server epoch/revision fence
    /// when attaching to a newly connected/restarted local Server (`#1295`).
    pub(crate) fn reset_remote_topology_epoch(&mut self) {
        self.network_map.remote_topology_epoch = 0;
        self.network_map.remote_topology_revision = 0;
        self.network_map.remote_topology =
            shaman_protocol::RemoteNetworkTopologySnapshot::default();
        self.reconcile_network_map();
    }

    /// Immediately purges all remotely obtained topology state when the
    /// loopback remote topology stream drops or errors, keeping the revision
    /// fence monotonic so delayed replies cannot resurrect withdrawn data
    /// (`#1295`).
    pub(crate) fn land_remote_topology_stream_lost(&mut self) {
        self.network_map.remote_topology =
            shaman_protocol::RemoteNetworkTopologySnapshot::default();
        self.reconcile_network_map();
    }

    /// Sets or clears a local user label for one current local discovery group without prompting
    /// for OS permission or initiating network traffic (`#1286`).
    pub(crate) fn set_network_map_group_label(&mut self, group_id: String, label: String) {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            self.network_map.local_group_labels.remove(&group_id);
        } else {
            self.network_map
                .local_group_labels
                .insert(group_id, trimmed.to_owned());
        }
        self.reconcile_network_map();
    }

    /// Clears a local user label for one local discovery group so it falls back to the automatic
    /// Wi-Fi name, interface description, or safe fallback label (`#1286`).
    pub(crate) fn clear_network_map_group_label(&mut self, group_id: &str) {
        self.network_map.local_group_labels.remove(group_id);
        self.reconcile_network_map();
    }

    /// Reads a fresh passive local loopback serving/connectivity snapshot whenever a network map
    /// opens and ensures the shared loopback connectivity stream is active (zero peer/relay dials,
    /// discovery, or prompts).
    fn request_passive_connectivity_snapshot(&mut self) {
        self.network_map.last_passive_refresh_at = self.network_map.last_clock;
        self.read_passive_serving_diagnostics();
        self.reply(vec![crate::run::Ask::Own(
            crate::run::own::OwnRequest::SubscribeLocalConnectivity,
        )]);
    }

    pub(crate) fn set_detached_network_map_visible(&mut self, key: &str, visible: bool) {
        if let Some(detached) = self.network_map.detached.get_mut(key) {
            detached.visible = visible;
            if !visible {
                detached.hide_and_release_network_details();
                detached.copied_diagnostics = false;
            }
        }
        if !visible
            && !self.network_map.is_open_in_place()
            && !self.network_map.detached.values().any(|w| w.visible)
        {
            self.network_map.last_passive_refresh_at = None;
            self.network_map.invalidate_traffic_rates();
        }
    }

    /// Hides and releases any revealed technical network details on the
    /// in-place network map when the window loses focus (`#1253`, `#1283`).
    pub(crate) fn hide_in_place_network_map_revealed_details(&mut self) {
        if let Some(in_place) = self.network_map.in_place.as_mut() {
            in_place.hide_and_release_network_details();
            in_place.copied_diagnostics = false;
        }
    }

    /// Copies a redacted diagnostic summary for the currently inspected pairing
    /// or connection in `target` using the strict `#1252` / `#1283` / `#1298`
    /// allowlist, even when technical network details are currently revealed.
    pub(crate) fn copy_network_map_diagnostics(&mut self, target: &MapTarget, tx: &mut Tx) {
        let text = self.network_map.window(target).and_then(|map| {
            self.network_map.snapshot.redacted_diagnostics_for(
                &map.selection,
                map.ended_connection.as_deref(),
                map.revealed_remote_detail(),
            )
        });
        if let Some(text) = text {
            self.services.clipboard.copy(tx, text);
            if let Some(map) = self.network_map.window_mut(target) {
                map.copied_diagnostics = true;
            }
            if matches!(target, MapTarget::Detached(_)) {
                tx.local_only();
            }
        }
    }

    /// Toggles on-demand technical network details in `target`. For local
    /// selections this materializes or drops permitted local details; for an
    /// inspected reported remote connection (`#1298`) this requests identifying
    /// details strictly on explicit reveal via the local Server's scoped
    /// temporary reference, or hides and releases them immediately.
    pub(crate) fn toggle_network_map_details(&mut self, target: &MapTarget, tx: &mut Tx) {
        let snapshot = self.network_map.snapshot.clone();
        let next_request_id = self.network_map.next_remote_detail_request_id;
        let mut consumed_request_id = false;
        let remote_request = {
            let Some(map) = self.network_map.window_mut(target) else {
                return;
            };
            if let MapSelection::ReportedConnection {
                reporter_fingerprint,
                direction,
                peer_fingerprint,
                connection_id,
            } = map.selection.clone()
            {
                if map.network_details_revealed() {
                    map.hide_and_release_network_details();
                    None
                } else {
                    let live = snapshot
                        .reported_connection(
                            &reporter_fingerprint,
                            direction,
                            &peer_fingerprint,
                            &connection_id,
                        )
                        .is_some_and(|(rel, _)| !rel.stale);
                    if !live {
                        map.remote_detail_state =
                            Some(Box::new(model::RemoteConnectionDetailState::Unavailable {
                                selection: map.selection.clone(),
                                status:
                                    shaman_protocol::RemoteConnectionDetailStatus::ReferenceExpired,
                            }));
                        None
                    } else {
                        consumed_request_id = true;
                        map.remote_detail_state =
                            Some(Box::new(model::RemoteConnectionDetailState::Loading {
                                request_id: next_request_id,
                                selection: map.selection.clone(),
                            }));
                        Some((
                            next_request_id,
                            shaman_protocol::RemoteConnectionDetailRequest {
                                reporter_fingerprint,
                                direction,
                                peer_fingerprint,
                                connection_id,
                            },
                        ))
                    }
                }
            } else {
                map.toggle_network_details(&snapshot);
                None
            }
        };
        if consumed_request_id {
            self.network_map.next_remote_detail_request_id = self
                .network_map
                .next_remote_detail_request_id
                .saturating_add(1);
        }
        if matches!(target, MapTarget::Detached(_)) {
            tx.local_only();
        }
        if let Some((request_id, request)) = remote_request {
            self.reply(vec![crate::run::Ask::Own(
                crate::run::own::OwnRequest::FetchRemoteConnectionDetails {
                    request_id,
                    request,
                },
            )]);
        }
    }

    /// Applies an on-demand remote connection detail answer (`#1298`),
    /// discarding late replies if the window closed, selection moved, Back was
    /// pressed, details were hidden, or the connection was replaced/withdrawn
    /// or went stale while the request was in flight.
    pub(crate) fn land_remote_connection_details(
        &mut self,
        request_id: u64,
        response: shaman_protocol::RemoteConnectionDetailResponse,
    ) {
        let snapshot = self.network_map.snapshot.clone();
        let apply = |map: &mut NetworkMapWindow| {
            let expected_selection = match map.remote_detail_state.as_deref() {
                Some(model::RemoteConnectionDetailState::Loading {
                    request_id: active_id,
                    selection,
                }) if *active_id == request_id => selection.clone(),
                _ => return,
            };
            if !map.inspector_open || map.selection != expected_selection {
                map.remote_detail_state = None;
                return;
            }
            let MapSelection::ReportedConnection {
                reporter_fingerprint,
                direction,
                peer_fingerprint,
                connection_id,
            } = &expected_selection
            else {
                map.remote_detail_state = None;
                return;
            };
            let Some((rel, live_conn)) = snapshot.reported_connection(
                reporter_fingerprint,
                *direction,
                peer_fingerprint,
                connection_id,
            ) else {
                map.remote_detail_state = None;
                return;
            };
            if rel.stale {
                map.remote_detail_state = None;
                return;
            }
            if response.status == shaman_protocol::RemoteConnectionDetailStatus::Loaded
                && let Some(detail) = response.detail.as_ref()
                && detail.reporter_fingerprint == *reporter_fingerprint
                && detail.direction == *direction
                && detail.peer_fingerprint == *peer_fingerprint
                && detail.connection_id == *connection_id
                && model::revealed_detail_matches_connection(detail, live_conn)
            {
                map.remote_detail_state =
                    Some(Box::new(model::RemoteConnectionDetailState::Revealed {
                        selection: expected_selection,
                        detail: Box::new(detail.clone()),
                    }));
            } else {
                let status =
                    if response.status == shaman_protocol::RemoteConnectionDetailStatus::Loaded {
                        shaman_protocol::RemoteConnectionDetailStatus::Unavailable
                    } else {
                        response.status
                    };
                map.remote_detail_state =
                    Some(Box::new(model::RemoteConnectionDetailState::Unavailable {
                        selection: expected_selection,
                        status,
                    }));
            }
        };
        if let Some(in_place) = self.network_map.in_place.as_mut() {
            apply(in_place);
        }
        for detached in self.network_map.detached.values_mut() {
            apply(detached);
        }
    }

    fn sync_local_connectivity_subscription(&mut self) {
        if !self.network_map.any_open() {
            // Clear all remotely obtained topology, coverage, and selection
            // state immediately when the last network map closes (`#1295`),
            // while keeping `remote_topology_revision` monotonic to reject
            // delayed replies.
            self.network_map.remote_topology =
                shaman_protocol::RemoteNetworkTopologySnapshot::default();
            self.reconcile_network_map();
            self.reply(vec![crate::run::Ask::Own(
                crate::run::own::OwnRequest::UnsubscribeLocalConnectivity,
            )]);
        }
    }

    /// Whether a text input inside `target` (search or inline group rename) currently holds
    /// keyboard focus.
    pub(crate) fn network_map_text_input_focused(&self, target: &MapTarget) -> bool {
        self.network_map.window(target).is_some_and(|m| {
            m.search.focused
                || m.group_rename
                    .as_ref()
                    .is_some_and(|draft| draft.input.focused)
        })
    }

    /// Opens the network map in place, preserving the Landing's Origin, open Session, and return focus. Reads existing
    /// local state without starting discovery, prompts, probes, or dials.
    pub(crate) fn open_network_map(&mut self, tx: &mut Tx) {
        self.open_network_map_with(MapSelection::ThisMachine, false, tx);
    }

    /// Opens the network map from paired remote settings, selecting that machine and its outgoing
    /// pairing direction (`This machine -> remote_name`).
    pub(crate) fn open_network_map_for_remote(&mut self, remote_name: &str, tx: &mut Tx) {
        let selection = self
            .model
            .remotes()
            .named(remote_name)
            .map(|remote| MapSelection::Outgoing {
                fingerprint: remote.fingerprint.clone(),
                alias: remote.name.clone(),
            })
            .unwrap_or(MapSelection::ThisMachine);
        self.open_network_map_with(selection, true, tx);
    }

    /// Opens the network map from paired peer settings, selecting that machine and its incoming
    /// pairing direction (`peer -> This machine`).
    pub(crate) fn open_network_map_for_peer(&mut self, peer_id: &str, tx: &mut Tx) {
        let selection = self
            .model
            .peers()
            .iter()
            .find(|peer| peer.id == peer_id)
            .map(|peer| MapSelection::Incoming {
                fingerprint: peer.fingerprint.clone(),
                peer_id: peer.id.clone(),
            })
            .unwrap_or(MapSelection::ThisMachine);
        self.open_network_map_with(selection, true, tx);
    }

    /// Return to the original control, even if the map selection changed.
    /// Never follow a reused alias to a different machine.
    fn restore_pairing(&mut self, pairing: MapSelection, tx: &mut Tx) {
        use crate::settings::{SETTINGS_LIST_KEY, peers, serving};
        self.show_settings_group(
            shaman_protocol::settings::SettingGroup::RemoteAccess,
            false,
            tx,
        );
        let (pin, control) = match pairing {
            MapSelection::Outgoing { fingerprint, alias } => {
                let remote = self
                    .model
                    .remotes()
                    .listed()
                    .iter()
                    .filter(|r| r.fingerprint == fingerprint)
                    .min_by_key(|r| r.name != alias);
                (
                    fingerprint,
                    remote.map(|r| serving::remote_part_key(&r.name, "show-on-map")),
                )
            }
            MapSelection::Incoming {
                fingerprint,
                peer_id,
            } => {
                let peer = self
                    .model
                    .peers()
                    .iter()
                    .find(|p| p.id == peer_id && p.fingerprint == fingerprint);
                (
                    fingerprint,
                    peer.map(|p| peers::part_key(&p.id, "show-on-map")),
                )
            }
            _ => return,
        };
        let key = if let Some(control) = control {
            self.settings.peers.manage(pin);
            control
        } else if self.model.machines().iter().any(|m| m.fingerprint == pin) {
            peers::part_key(&pin, "manage")
        } else {
            peers::SECTION_KEY.to_owned()
        };
        tx.scroll_into_view_in(SETTINGS_LIST_KEY, key.clone());
        tx.focus_when_shown(key, false);
    }

    pub(crate) fn open_network_map_with(
        &mut self,
        selection: MapSelection,
        from_settings: bool,
        tx: &mut Tx,
    ) {
        if self.settings.is_open()
            && self.guard_access_switch(
                crate::settings::switch::Destination::Map(selection.clone()),
                tx,
            )
        {
            return;
        }
        let previous_view = if from_settings || self.settings.is_open() {
            ReturnView::Settings
        } else if self.issues_open() {
            ReturnView::Issues
        } else if self.metrics.is_open() {
            ReturnView::Metrics
        } else {
            ReturnView::Sessions
        };
        if self.network_map.return_to.is_none() {
            self.network_map.return_to = Some(ReturnTarget {
                surface: Some(self.model.key_surface()),
                view: previous_view,
                pairing: from_settings.then(|| selection.clone()),
            });
        }
        if self.settings.is_open() {
            self.close_settings(tx);
        }
        if self.issues_open() {
            self.close_issues_quietly();
        }
        if self.metrics.is_open() {
            self.close_metrics_quietly();
        }
        self.panes.lend_aside_whatever_the_room();
        let was_open = self.network_map.any_open();
        if !was_open {
            self.request_passive_connectivity_snapshot();
        }
        self.reconcile_network_map();
        let snapshot = self.network_map.snapshot.clone();
        self.network_map.in_place = Some(NetworkMapWindow::new(&snapshot, selection));
        tx.focus(view::MAP_GRAPH_KEY, false);
    }

    /// Closes the in-place network map without moving focus, when another view takes its place.
    pub(crate) fn close_network_map_quietly(&mut self) {
        self.network_map.in_place = None;
        self.network_map.return_to = None;
        self.sync_local_connectivity_subscription();
    }

    /// Closes the in-place network map and restores the previous view and keyboard focus while preserving the Landing's
    /// Origin and Session.
    pub(crate) fn close_network_map(&mut self, tx: &mut Tx) {
        if self.network_map.in_place.take().is_none() {
            return;
        }
        self.sync_local_connectivity_subscription();
        let return_to = self.network_map.return_to.take();
        if let Some(target) = return_to {
            match target.view {
                ReturnView::Settings => {
                    self.open_settings(tx);
                    if let Some(pairing) = target.pairing {
                        self.restore_pairing(pairing, tx);
                    }
                    return;
                }
                ReturnView::Issues => {
                    self.open_issues(tx);
                    return;
                }
                ReturnView::Metrics => {
                    self.open_metrics();
                    return;
                }
                ReturnView::Sessions => {
                    if let Some(surface) = target.surface {
                        self.restore_focus_to(surface, tx);
                        return;
                    }
                }
            }
        }
        self.focus_main_foot(tx);
    }

    /// Opens a separate network map window with independent navigation, selection, and viewport
    /// while sharing the same passive local snapshot.
    pub(crate) fn open_network_map_window(
        &mut self,
        source: &MapTarget,
        tx: &mut Tx,
    ) -> Option<String> {
        let was_open = self.network_map.any_open();
        if !was_open {
            self.request_passive_connectivity_snapshot();
        }
        self.reconcile_network_map();
        let snapshot = self.network_map.snapshot.clone();
        let id = self.network_map.next_window_id;
        self.network_map.next_window_id += 1;
        let key = format!("network-map-{id}");
        let view = self
            .network_map
            .window(source)
            .map(|existing| existing.clone_for_new_window(&snapshot))
            .unwrap_or_else(|| NetworkMapWindow::new(&snapshot, MapSelection::ThisMachine));
        self.network_map.detached.insert(key.clone(), view);

        let spec =
            SharedWindowSpec::new(key.clone(), "Network map", (1120.0, 740.0), detached_view)
                .min_size((640.0, 480.0))
                .on_key(detached_on_key)
                .on_focus(detached_focus)
                .on_visibility(detached_visibility);
        let spec = SharedWindowSpec::on_close(spec, detached_closed);
        let handle = tx.open_shared_window(spec);
        if handle.is_closed() || handle.failure().is_some() {
            self.network_map.detached.remove(&key);
            self.sync_local_connectivity_subscription();
            return None;
        }
        Some(key)
    }

    pub(crate) fn network_map_step_back(&mut self, target: &MapTarget, tx: &mut Tx) {
        mutate_target(self, target, tx, |m, snap, tx| {
            m.go_back(snap, tx);
        });
    }

    pub(crate) fn network_map_step_forward(&mut self, target: &MapTarget, tx: &mut Tx) {
        mutate_target(self, target, tx, |m, snap, tx| {
            m.go_forward(snap, tx);
        });
    }

    /// Dismisses the innermost active layer inside a network map window on
    /// Escape (inline group rename -> revealed network details -> search focus),
    /// returning `true` if a layer was dismissed or `false` if Escape should
    /// close the map view/window (`#1253`, `#1284`).
    fn dismiss_network_map_layer(&mut self, target: &MapTarget, tx: &mut Tx) -> bool {
        let Some(map) = self.network_map.window_mut(target) else {
            return false;
        };
        if map.group_rename.take().is_some() {
            let focus_key = match map.presentation {
                model::MapPresentation::Graph => view::MAP_GRAPH_KEY,
                model::MapPresentation::List => view::MAP_LIST_KEY,
            };
            tx.focus(focus_key, false);
            return true;
        }
        if map.network_details_revealed() {
            map.hide_and_release_network_details();
            return true;
        }
        if map.search.focused {
            map.search.focused = false;
            let focus_key = match map.presentation {
                model::MapPresentation::Graph => view::MAP_GRAPH_KEY,
                model::MapPresentation::List => view::MAP_LIST_KEY,
            };
            tx.focus(focus_key, false);
            return true;
        }
        false
    }

    /// Handles keyboard input for the in-place network map.
    pub(crate) fn handle_network_map_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.network_map_open() {
            return false;
        }
        if ev.key == Key::Escape {
            if self.dismiss_network_map_layer(&MapTarget::InPlace, tx) {
                return true;
            }
            self.close_network_map(tx);
            return true;
        }
        self.handle_network_map_key_for(&MapTarget::InPlace, ev, tx)
    }

    /// Executes a network-map semantic command on `target`.
    pub(crate) fn run_network_map_command(
        &mut self,
        target: &MapTarget,
        command: SemanticCommandId,
        tx: &mut Tx,
    ) -> bool {
        match command {
            SemanticCommandId::NetworkMapBack => {
                self.network_map_step_back(target, tx);
                true
            }
            SemanticCommandId::NetworkMapForward => {
                self.network_map_step_forward(target, tx);
                true
            }
            SemanticCommandId::NetworkMapSearch => {
                tx.focus(view::MAP_SEARCH_KEY, false);
                true
            }
            SemanticCommandId::NetworkMapZoomIn => {
                mutate_target(self, target, tx, |m, snap, tx| {
                    m.zoom_in(snap, tx);
                });
                true
            }
            SemanticCommandId::NetworkMapZoomOut => {
                mutate_target(self, target, tx, |m, snap, tx| {
                    m.zoom_out(snap, tx);
                });
                true
            }
            SemanticCommandId::NetworkMapFitAll => {
                mutate_target(self, target, tx, |m, snap, tx| {
                    m.fit_all(snap, tx);
                });
                true
            }
            SemanticCommandId::NetworkMapResetLayout => {
                mutate_target(self, target, tx, |m, snap, tx| {
                    m.reset_layout(snap, tx);
                });
                true
            }
            SemanticCommandId::NetworkMapCentre => {
                mutate_target(self, target, tx, |m, snap, tx| {
                    m.centre_on_this_machine(snap, tx);
                });
                true
            }
            SemanticCommandId::NetworkMapFocusSelection => {
                mutate_target(self, target, tx, |m, snap, tx| {
                    m.focus_selection(snap, tx);
                });
                true
            }
            SemanticCommandId::NetworkMapShowGraph => {
                mutate_target(self, target, tx, |m, snap, tx| {
                    m.set_presentation(model::MapPresentation::Graph, snap);
                    tx.focus(view::MAP_GRAPH_KEY, false);
                });
                true
            }
            SemanticCommandId::NetworkMapShowList => {
                mutate_target(self, target, tx, |m, snap, tx| {
                    m.set_presentation(model::MapPresentation::List, snap);
                    tx.focus(view::MAP_LIST_KEY, false);
                });
                true
            }
            _ => false,
        }
    }

    fn handle_network_map_key_for(
        &mut self,
        target: &MapTarget,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        if self.network_map_text_input_focused(target) {
            return false;
        }
        if let Some(command) = crate::chords::network_map_command(self.platform, ev) {
            return self.run_network_map_command(target, command, tx);
        }

        // Spatial arrow-key navigation and Enter to inspect use bare keys via chords::matches.
        if crate::chords::matches(
            self.platform,
            ev,
            crate::chords::bare_chord(shaman_client_model::chord::Key::Left),
        ) {
            mutate_target(self, target, tx, |m, snap, tx| {
                if let Some(spoken) = m.navigate_direction(-1.0, 0.0, snap) {
                    tx.announce(spoken, LiveRegion::Polite);
                }
            });
            return true;
        }
        if crate::chords::matches(
            self.platform,
            ev,
            crate::chords::bare_chord(shaman_client_model::chord::Key::Right),
        ) {
            mutate_target(self, target, tx, |m, snap, tx| {
                if let Some(spoken) = m.navigate_direction(1.0, 0.0, snap) {
                    tx.announce(spoken, LiveRegion::Polite);
                }
            });
            return true;
        }
        if crate::chords::matches(
            self.platform,
            ev,
            crate::chords::bare_chord(shaman_client_model::chord::Key::Up),
        ) {
            mutate_target(self, target, tx, |m, snap, tx| {
                if let Some(spoken) = m.navigate_direction(0.0, -1.0, snap) {
                    tx.announce(spoken, LiveRegion::Polite);
                }
            });
            return true;
        }
        if crate::chords::matches(
            self.platform,
            ev,
            crate::chords::bare_chord(shaman_client_model::chord::Key::Down),
        ) {
            mutate_target(self, target, tx, |m, snap, tx| {
                if let Some(spoken) = m.navigate_direction(0.0, 1.0, snap) {
                    tx.announce(spoken, LiveRegion::Polite);
                }
            });
            return true;
        }
        if crate::chords::matches(
            self.platform,
            ev,
            crate::chords::bare_chord(shaman_client_model::chord::Key::Enter),
        ) {
            mutate_target(self, target, tx, |m, _, tx| {
                m.set_inspector_open(true);
                tx.focus(view::MAP_INSPECTOR_KEY, false);
            });
            return true;
        }
        false
    }

    /// Poses an open in-place network map for debug scenes and headless tests.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_network_map(
        &mut self,
        selection: MapSelection,
        presentation: model::MapPresentation,
    ) {
        self.reconcile_network_map();
        let snapshot = self.network_map.snapshot.clone();
        let mut view = NetworkMapWindow::new(&snapshot, selection);
        view.set_presentation(presentation, &snapshot);
        self.network_map.in_place = Some(view);
    }
}
