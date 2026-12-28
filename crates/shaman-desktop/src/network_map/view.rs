//! Rune views for the desktop network map: toolbar, Rune Kit `NodeGraph`, equivalent searchable
//! list, and right inspector (used both in-place and in detached `SharedWindowSpec` windows).

use rune::{Cursor, El, LiveRegion, ScrollSpec, TextStyle, Tx, col, el, row, text, text_input};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Kit, NodeGraph, NodeGraphChange, PortTone, SegmentedControl,
};
use shaman_client_model::connectivity::{
    CHECK_CONNECTIVITY_LABEL, COPIED_DIAGNOSTICS_LABEL, COPY_DIAGNOSTICS_LABEL,
    HIDE_NETWORK_DETAILS_LABEL, OfferedWayCategory, SHOW_NETWORK_DETAILS_LABEL,
};
use shaman_client_model::network_topology::{
    DISCOVERED_MACHINE_BADGE, DISCOVERED_NO_ACCESS_NOTE, LOCAL_PRECEDENCE_NOTE,
    PARTIAL_COVERAGE_NOTE, REMOTE_EMPTY_HISTORY_NOTE, REMOTE_HISTORY_GAP_NOTE,
    REMOTE_LATENCY_LOCAL_ONLY_NOTE, REMOTE_STALE_NOTE, REPORTS_AGREE_LABEL, REPORTS_DIFFER_LABEL,
    ReconciledConnection, ReconciliationAgreement, UNMATCHED_ACCOUNTS_NOTE, coverage_entry_label,
    coverage_status_role, coverage_summary_label, disclosed_connectivity_label,
    disclosed_detail_latency_label, disclosed_direction_label, disclosed_latency_label,
    remote_detail_status_note, reported_by_label, reports_differ_summary,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::{
    ConnectionDirection, DisclosedDiagnosticReason, DisclosedDirection, DisclosedHistoryEvent,
    DisclosedRelayLegCarrier, LiveConnectionRecord, LocalDiscoveryInterfaceKind,
    LocalDiscoveryPlatformSupport, LocalDiscoveryStanding, ReporterCoverage, format_elapsed_age,
};

use super::model::{
    AttributedRelationship, DiscoveredMachineNode, DiscoveryGroupNode, DiscoveryLabelSource,
    EvidenceStanding, IncomingPairing, MIN_ZOOM_SCALE, MachineDiscoveryAssociation, MachineNode,
    MapFilter, MapPresentation, MapSelection, NetworkMapSnapshot, NetworkMapWindow,
    OutgoingPairing, RemoteConnectionDetailState, SourceFilter, THIS_MACHINE_NODE_ID,
    TransportFilter, connection_edge_label, short_fingerprint, spoken_backup_label,
    spoken_connection_label, spoken_incoming_label, spoken_machine_label, spoken_outgoing_label,
};
use super::{MapTarget, mutate_target};
use crate::theme;
use crate::window::Window;

pub(crate) const MAP_ROOT_KEY: &str = "network-map-root";
pub(crate) const MAP_TITLE_KEY: &str = "network-map-title";
pub(crate) const MAP_BACK_KEY: &str = "network-map-back";
pub(crate) const MAP_FORWARD_KEY: &str = "network-map-forward";
pub(crate) const MAP_MODE_KEY: &str = "network-map-mode";
pub(crate) const MAP_SEARCH_KEY: &str = "network-map-search";
pub(crate) const MAP_CLEAR_FILTERS_KEY: &str = "network-map-clear-filters";
pub(crate) const MAP_FILTER_DIRECT_KEY: &str = "network-map-filter-direct";
pub(crate) const MAP_FILTER_RELAYED_KEY: &str = "network-map-filter-relayed";
pub(crate) const MAP_FILTER_BACKUP_READY_KEY: &str = "network-map-filter-backup-ready";
pub(crate) const MAP_THIS_MACHINE_ONLY_KEY: &str = "network-map-this-machine-only";
pub(crate) const MAP_ACTIVE_FILTERS_KEY: &str = "network-map-active-filters";
pub(crate) const MAP_SELECTION_HIDDEN_KEY: &str = "network-map-selection-hidden";
pub(crate) const MAP_HANDOFF_EMPHASIS_KEY: &str = "network-map-handoff-emphasis";
pub(crate) const MAP_ZOOM_OUT_KEY: &str = "network-map-zoom-out";
pub(crate) const MAP_ZOOM_IN_KEY: &str = "network-map-zoom-in";
pub(crate) const MAP_ZOOM_LABEL_KEY: &str = "network-map-zoom-level";
pub(crate) const MAP_CENTRE_KEY: &str = "network-map-centre";
pub(crate) const MAP_FOCUS_KEY: &str = "network-map-focus-selection";
pub(crate) const MAP_FIT_KEY: &str = "network-map-fit-all";
pub(crate) const MAP_RESET_KEY: &str = "network-map-reset-layout";
pub(crate) const MAP_LEGEND_KEY: &str = "network-map-legend";
pub(crate) const MAP_ANNOUNCEMENT_KEY: &str = "network-map-announcement";
pub(crate) const MAP_NEW_WINDOW_KEY: &str = "network-map-open-window";
pub(crate) const MAP_CLOSE_KEY: &str = "network-map-close";
pub(crate) const MAP_GRAPH_KEY: &str = "network-map-graph";
pub(crate) const MAP_LIST_KEY: &str = "network-map-list";
pub(crate) const MAP_EMPTY_KEY: &str = "network-map-empty";
pub(crate) const MAP_EVIDENCE_BANNER_KEY: &str = "network-map-evidence-banner";
pub(crate) const MAP_NOTICE_KEY: &str = "network-map-notice";
pub(crate) const MAP_INSPECTOR_KEY: &str = "network-map-inspector";
pub(crate) const MAP_INSPECTOR_TITLE_KEY: &str = "network-map-inspector-title";
pub(crate) const MAP_INSPECTOR_TOGGLE_KEY: &str = "network-map-inspector-toggle";
pub(crate) const MAP_MANAGE_SHARING_KEY: &str = "network-map-manage-sharing";
pub(crate) const MAP_DISCOVERY_GROUPS_KEY: &str = "network-map-discovery-groups";
pub(crate) const MAP_DISCOVERY_DENIED_KEY: &str = "network-map-discovery-denied";
pub(crate) const MAP_LIST_DISCOVERY_KEY: &str = "network-map-list-discovery-groups";
pub(crate) const MAP_GROUP_RENAME_BTN_KEY: &str = "network-map-group-rename";
pub(crate) const MAP_GROUP_RENAME_INPUT_KEY: &str = "network-map-group-rename-input";
pub(crate) const MAP_GROUP_RENAME_SAVE_KEY: &str = "network-map-group-rename-save";
pub(crate) const MAP_GROUP_RENAME_CANCEL_KEY: &str = "network-map-group-rename-cancel";
pub(crate) const MAP_GROUP_RENAME_RESET_KEY: &str = "network-map-group-rename-reset";
pub(crate) const MAP_COVERAGE_BANNER_KEY: &str = "network-map-coverage-banner";
pub(crate) const MAP_LIST_COVERAGE_KEY: &str = "network-map-list-coverage";
pub(crate) const MAP_LIST_DISCOVERED_KEY: &str = "network-map-list-discovered";
pub(crate) const MAP_LIST_REPORTED_KEY: &str = "network-map-list-reported";
pub(crate) const MAP_RECENT_CHANGES_TOGGLE_KEY: &str = "network-map-recent-changes-toggle";
pub(crate) const MAP_RECENT_CHANGES_LIST_KEY: &str = "network-map-recent-changes-list";
pub(crate) const MAP_HISTORY_DETAIL_KEY: &str = "network-map-history-detail";
pub(crate) const MAP_ENDED_INSPECT_REPLACEMENT_KEY: &str = "network-map-ended-inspect-replacement";
pub(crate) const MAP_OFFERED_WAYS_KEY: &str = "network-map-offered-ways";
pub(crate) const MAP_ATTEMPTS_KEY: &str = "network-map-attempts";
pub(crate) const MAP_REMOTE_DETAILS_KEY: &str = "network-map-remote-details";
pub(crate) const MAP_REMOTE_DETAILS_STATUS_KEY: &str = "network-map-remote-details-status";
pub(crate) const MAP_EXPLICIT_CHECK_KEY: &str = "network-map-explicit-check";
pub(crate) const MAP_CHECK_CONNECTIVITY_KEY: &str = "network-map-check-connectivity";
pub(crate) const MAP_RECOVERY_KEY: &str = "network-map-recovery";
pub(crate) const MAP_EVIDENCE_LIMITATIONS_KEY: &str = "network-map-evidence-limitations";
pub(crate) const MAP_NETWORK_DETAILS_TOGGLE_KEY: &str = "network-map-network-details-toggle";
pub(crate) const MAP_NETWORK_DETAILS_PANEL_KEY: &str = "network-map-network-details-panel";
pub(crate) const MAP_COPY_DIAGNOSTICS_KEY: &str = "network-map-copy-diagnostics";

pub(crate) fn inspector_history_event_key(sequence: u64) -> String {
    format!("network-map-history-event-{sequence}")
}

pub(crate) fn inspector_history_replacement_key(connection_id: &str) -> String {
    format!("network-map-history-replacement-{connection_id}")
}

pub(crate) const DISCOVERY_UNCERTAINTY_SHORT: &str =
    "Local discovery only · does not establish physical LAN membership or active route";
pub(crate) const DISCOVERY_UNCERTAINTY_DETAIL: &str = "Per-interface discovery only. Does not establish physical LAN membership, reachability, or which path carries work.";
pub(crate) const DISCOVERY_INFERRED_UNCERTAINTY_DETAIL: &str = "Inferred visual grouping only. Does not establish physical LAN membership, reachability, or which path carries work. Splits automatically on contradiction, expiry, or missing support.";
const DISCOVERY_DENIED_NOTICE: &str = "Local discovery unavailable · turned off or permission denied. Working connections are unaffected.";

fn matching_discovery_groups<'a>(
    snapshot: &'a NetworkMapSnapshot,
    query: &str,
) -> Vec<&'a DiscoveryGroupNode> {
    snapshot
        .discovery_groups
        .iter()
        .filter(|g| g.matches_query(query))
        .collect()
}

fn inspector_machine_discovery_associations(
    fingerprint: &str,
    associations: &[MachineDiscoveryAssociation],
    target: &MapTarget,
    kit: &Kit,
) -> Vec<El> {
    let any_inferred = associations.iter().any(|a| a.is_inferred);
    let mut rows: Vec<El> = associations
        .iter()
        .map(|assoc| {
            let gid = assoc.group_id.clone();
            let t = target.clone();
            let inferred_tag = if assoc.is_inferred {
                " · inferred"
            } else {
                ""
            };
            Button::new(format!(
                "{}{} · {}",
                assoc.group_label,
                inferred_tag,
                format_elapsed_age(assoc.age_ms)
            ))
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(move |w: &mut Window, tx: &mut Tx| {
                let sel = MapSelection::DiscoveryGroup {
                    group_id: gid.clone(),
                };
                mutate_target(w, &t, tx, |m, snap, _| {
                    m.select(sel, snap);
                });
            })
            .build(kit)
            .key(inspector_machine_group_key(fingerprint, &assoc.group_id))
        })
        .collect();
    rows.push(muted_note(
        if any_inferred {
            DISCOVERY_INFERRED_UNCERTAINTY_DETAIL
        } else {
            DISCOVERY_UNCERTAINTY_DETAIL
        },
        kit,
    ));
    rows
}

pub(crate) const MAP_STALE_NOTICE_KEY: &str = "network-map-stale-notice";
pub(crate) const MAP_CONNECTION_PRIMARY_AGE_KEY: &str = "network-map-connection-primary-age";
pub(crate) const MAP_CONNECTION_PRIMARY_LATENCY_KEY: &str =
    "network-map-connection-primary-latency";
pub(crate) const MAP_CONNECTION_PERF_TOGGLE_KEY: &str = "network-map-connection-perf-toggle";
pub(crate) const MAP_CONNECTION_TRAFFIC_KEY: &str = "network-map-connection-traffic";
pub(crate) const MAP_CONNECTION_LOSS_KEY: &str = "network-map-connection-loss";
pub(crate) const MAP_CONNECTION_TAILSCALE_KEY: &str = "network-map-connection-tailscale";
pub(crate) const MAP_CONNECTION_TAILSCALE_ROUTE_KEY: &str =
    "network-map-connection-tailscale-route";
pub(crate) const MAP_CONNECTION_TAILSCALE_PEER_STATUS_KEY: &str =
    "network-map-connection-tailscale-peer-status";
pub(crate) const MAP_CONNECTION_TAILSCALE_DETAIL_KEY: &str =
    "network-map-connection-tailscale-detail";
pub(crate) const MAP_CONNECTION_TAILSCALE_PEER_DETAIL_KEY: &str =
    "network-map-connection-tailscale-peer-detail";

pub(crate) fn connection_backup_key(path_id: &str) -> String {
    format!("network-map-connection-backup-{path_id}")
}

pub(crate) fn connection_backup_latency_key(path_id: &str) -> String {
    format!("network-map-connection-backup-latency-{path_id}")
}

pub(crate) fn graph_group_key(group_id: &str) -> String {
    format!("network-map-graph-group-{group_id}")
}

pub(crate) fn list_group_key(group_id: &str) -> String {
    format!("network-map-list-group-{group_id}")
}

pub(crate) fn inspector_group_member_key(group_id: &str, fingerprint: &str) -> String {
    format!("network-map-inspect-group-member-{group_id}-{fingerprint}")
}

pub(crate) fn inspector_machine_group_key(fingerprint: &str, group_id: &str) -> String {
    format!("network-map-inspect-machine-group-{fingerprint}-{group_id}")
}

pub(crate) fn filter_key(filter: MapFilter) -> String {
    format!("network-map-filter-{}", filter.key_suffix())
}

pub(crate) fn list_machine_key(fingerprint: &str) -> String {
    format!("network-map-list-machine-{fingerprint}")
}

pub(crate) fn list_outgoing_key(fingerprint: &str, alias: &str) -> String {
    format!("network-map-list-out-{fingerprint}-{alias}")
}

pub(crate) fn list_incoming_key(fingerprint: &str, peer_id: &str) -> String {
    format!("network-map-list-in-{fingerprint}-{peer_id}")
}

pub(crate) fn inspector_outgoing_key(fingerprint: &str, alias: &str) -> String {
    format!("network-map-inspect-out-{fingerprint}-{alias}")
}

pub(crate) fn inspector_incoming_key(fingerprint: &str, peer_id: &str) -> String {
    format!("network-map-inspect-in-{fingerprint}-{peer_id}")
}

pub(crate) fn list_connection_key(connection_id: &str) -> String {
    format!("network-map-list-conn-{connection_id}")
}

pub(crate) fn list_backup_key(connection_id: &str, path_id: &str) -> String {
    format!("network-map-list-backup-{connection_id}-{path_id}")
}

pub(crate) fn group_filter_key(group_id: &str) -> String {
    format!("network-map-filter-group-{group_id}")
}

pub(crate) fn reporter_filter_key(reporter_fingerprint: &str) -> String {
    format!("network-map-filter-reporter-{reporter_fingerprint}")
}

pub(crate) fn inspector_connection_key(connection_id: &str) -> String {
    format!("network-map-inspect-conn-{connection_id}")
}

pub(crate) fn list_discovered_machine_key(fingerprint: &str) -> String {
    format!("network-map-list-discovered-{fingerprint}")
}

pub(crate) fn list_reported_relationship_key(
    reporter_fp: &str,
    direction: DisclosedDirection,
    peer_fp: &str,
) -> String {
    format!(
        "network-map-list-remote-{reporter_fp}-{}-{peer_fp}",
        AttributedRelationship::direction_tag(direction)
    )
}

pub(crate) fn inspector_reported_relationship_key(
    reporter_fp: &str,
    direction: DisclosedDirection,
    peer_fp: &str,
) -> String {
    format!(
        "network-map-inspect-remote-{reporter_fp}-{}-{peer_fp}",
        AttributedRelationship::direction_tag(direction)
    )
}

/// Draws the main pane of the network map (toolbar + graph or equivalent searchable list).
pub(crate) fn view_main(
    window: &Window,
    target: &MapTarget,
    kit: &Kit,
    reduced_motion: bool,
) -> El {
    let snapshot = window.network_map.snapshot();
    let Some(map) = window.network_map.window(target) else {
        return el().w_full().h_full();
    };
    let c = &kit.c;

    let mut root = col()
        .key(MAP_ROOT_KEY)
        .role("region")
        .label("Network map")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(c.bg_base)
        .child(toolbar(snapshot, map, target, kit));

    if let Some(announcement) = &map.announcement {
        root = root.child(
            row()
                .key(MAP_ANNOUNCEMENT_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .w_full()
                .px(16.0)
                .py(4.0)
                .fill(c.bg_base)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
                .child(
                    text(announcement.clone())
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                ),
        );
    }

    if let Some(emph) = &map.handoff_emphasis {
        let mut banner = row()
            .key(MAP_HANDOFF_EMPHASIS_KEY)
            .role("status")
            .w_full()
            .px(16.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .fill(c.layer_02)
            .border_sides([0.0, 0.0, 2.0, 0.0], c.info.fg)
            .child(
                text(format!(
                    "Handoff active: connection {} now on {}",
                    emph.connection_id, emph.path_label
                ))
                .font(kit.ty.small_medium)
                .color(c.text_base)
                .wrap(),
            );
        banner = if reduced_motion {
            banner.transition(rune::Transition::none())
        } else {
            banner
                .transition(rune::Transition::scale(0.95).combined(rune::Transition::opacity()))
                .enter_in_instant()
        };
        root = root.child(banner);
    }

    if map.selection_hidden_by_filters(snapshot) {
        let clear_target = target.clone();
        root = root.child(
            row()
                .key(MAP_SELECTION_HIDDEN_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .w_full()
                .px(16.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .fill(c.layer_01)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                .child(
                    text("Selected item is hidden by the current search or filters.")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Button::new("Show selected")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                            mutate_target(w, &clear_target, tx, |m, snap, tx| {
                                m.clear_filters(snap);
                                let focus_key = match m.presentation {
                                    MapPresentation::Graph => MAP_GRAPH_KEY,
                                    MapPresentation::List => MAP_LIST_KEY,
                                };
                                tx.focus(focus_key, false);
                            });
                        })
                        .build(kit)
                        .key("network-map-selection-hidden-clear"),
                ),
        );
    }

    if snapshot.evidence != EvidenceStanding::Complete {
        root = root.child(evidence_banner(snapshot.evidence, kit));
    }

    if snapshot.connectivity_stream_stale {
        root = root.child(stale_stream_banner(kit));
    }

    if !snapshot.coverage.is_empty() {
        root = root.child(coverage_banner(&snapshot.coverage, kit));
    }

    if let Some(notice) = &map.notice {
        let dismiss_target = target.clone();
        root = root.child(
            row()
                .key(MAP_NOTICE_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .w_full()
                .px(16.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .fill(c.layer_01)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                .child(
                    text(notice.clone())
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Button::new("Dismiss")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                            mutate_target(w, &dismiss_target, tx, |m, _, _| {
                                m.notice = None;
                            });
                        })
                        .build(kit)
                        .key("network-map-notice-dismiss"),
                ),
        );
    }

    let body = match map.presentation {
        MapPresentation::Graph => graph_surface(snapshot, map, target, kit, reduced_motion),
        MapPresentation::List => list_surface(snapshot, map, target, kit),
    };

    root.child(col().w_full().grow(1.0).min_w(0.0).min_h(0.0).child(body))
}

fn toolbar(
    snapshot: &NetworkMapSnapshot,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let c = &kit.c;

    let back_target = target.clone();
    let back_btn = Button::new("Back")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .disabled(!map.can_go_back())
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            mutate_target(w, &back_target, tx, |m, snap, tx| {
                m.go_back(snap, tx);
            });
        })
        .build(kit)
        .key(MAP_BACK_KEY)
        .label("Back");

    let fwd_target = target.clone();
    let fwd_btn = Button::new("Forward")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .disabled(!map.can_go_forward())
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            mutate_target(w, &fwd_target, tx, |m, snap, tx| {
                m.go_forward(snap, tx);
            });
        })
        .build(kit)
        .key(MAP_FORWARD_KEY)
        .label("Forward");

    let mode_target = target.clone();
    let mode_index = match map.presentation {
        MapPresentation::Graph => 0,
        MapPresentation::List => 1,
    };
    let mode_toggle = SegmentedControl::new(&["Graph", "List"], Some(mode_index))
        .label("Network map view")
        .fit()
        .on_pick(move |w: &mut Window, idx: usize, tx: &mut Tx| {
            let next = if idx == 0 {
                MapPresentation::Graph
            } else {
                MapPresentation::List
            };
            mutate_target(w, &mode_target, tx, |m, snap, tx| {
                m.set_presentation(next, snap);
                let focus_key = match next {
                    MapPresentation::Graph => MAP_GRAPH_KEY,
                    MapPresentation::List => MAP_LIST_KEY,
                };
                tx.focus(focus_key, false);
            });
        })
        .build(kit)
        .key(MAP_MODE_KEY);

    let new_win_target = target.clone();
    let new_win_btn = Button::new("Open in new window")
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            w.open_network_map_window(&new_win_target, tx);
        })
        .build(kit)
        .key(MAP_NEW_WINDOW_KEY);

    let mut top_row = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(snapshot.evidence.label())
                .key(MAP_TITLE_KEY)
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .nowrap(),
        )
        .child(back_btn)
        .child(fwd_btn)
        .child(mode_toggle)
        .child(row().grow(1.0))
        .child(new_win_btn);

    if matches!(target, MapTarget::Detached(_)) {
        let toggle_target = target.clone();
        let inspector_label = if map.inspector_open {
            "Hide inspector"
        } else {
            "Show inspector"
        };
        top_row = top_row.child(
            Button::new(inspector_label)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    mutate_target(w, &toggle_target, tx, |m, _, _| {
                        m.set_inspector_open(!m.inspector_open);
                    });
                })
                .build(kit)
                .key(MAP_INSPECTOR_TOGGLE_KEY),
        );
    } else {
        top_row = top_row.child(
            Button::new("Close")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window, tx: &mut Tx| {
                    w.close_network_map(tx);
                })
                .build(kit)
                .key(MAP_CLOSE_KEY),
        );
    }

    let search_edit_target = target.clone();
    let search_change_target = target.clone();
    let search_field = text_input(&map.search, kit.ty.small)
        .key(MAP_SEARCH_KEY)
        .label("Search machines")
        .placeholder("Search machines", c.text_faint)
        .color(c.text_base)
        .w(200.0)
        .h(26.0)
        .px(8.0)
        .radius(kit.radius.md)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .on_edit(move |w: &mut Window| {
            &mut w
                .network_map
                .window_mut(&search_edit_target)
                .expect("network map target exists during search edit")
                .search
        })
        .on_input_change(move |w: &mut Window, tx: &mut Tx| {
            mutate_target(w, &search_change_target, tx, |m, snap, _| {
                m.rebuild_graph(snap);
            });
        });

    let mut filter_row = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .wrap()
        .child(search_field);

    for filter in MapFilter::ALL {
        let active = map.filter == filter;
        let f_target = target.clone();
        filter_row = filter_row.child(
            Button::new(filter.label())
                .variant(if active {
                    ButtonVariant::Outline
                } else {
                    ButtonVariant::Ghost
                })
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    mutate_target(w, &f_target, tx, |m, snap, _| {
                        m.set_filter(filter, snap);
                    });
                })
                .build(kit)
                .key(filter_key(filter)),
        );
    }

    let direct_target = target.clone();
    let relayed_target = target.clone();
    let backup_target = target.clone();
    filter_row = filter_row
        .child(
            Button::new("Direct")
                .variant(if map.transport_filter == TransportFilter::Direct {
                    ButtonVariant::Outline
                } else {
                    ButtonVariant::Ghost
                })
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    mutate_target(w, &direct_target, tx, |m, snap, _| {
                        m.toggle_transport_filter(TransportFilter::Direct, snap);
                    });
                })
                .build(kit)
                .key(MAP_FILTER_DIRECT_KEY),
        )
        .child(
            Button::new("Relayed")
                .variant(if map.transport_filter == TransportFilter::Relayed {
                    ButtonVariant::Outline
                } else {
                    ButtonVariant::Ghost
                })
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    mutate_target(w, &relayed_target, tx, |m, snap, _| {
                        m.toggle_transport_filter(TransportFilter::Relayed, snap);
                    });
                })
                .build(kit)
                .key(MAP_FILTER_RELAYED_KEY),
        )
        .child(
            Button::new("Backup ready")
                .variant(if map.backup_ready_only {
                    ButtonVariant::Outline
                } else {
                    ButtonVariant::Ghost
                })
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    mutate_target(w, &backup_target, tx, |m, snap, _| {
                        m.toggle_backup_ready_only(snap);
                    });
                })
                .build(kit)
                .key(MAP_FILTER_BACKUP_READY_KEY),
        );

    let has_remote_sources = !snapshot.coverage.is_empty()
        || !snapshot.discovered_machines.is_empty()
        || !snapshot.reported_relationships.is_empty();
    if has_remote_sources || map.source_filter != SourceFilter::All {
        let local_only_target = target.clone();
        filter_row = filter_row.child(
            Button::new("This machine only")
                .variant(if map.source_filter == SourceFilter::ThisMachineOnly {
                    ButtonVariant::Outline
                } else {
                    ButtonVariant::Ghost
                })
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    mutate_target(w, &local_only_target, tx, |m, snap, _| {
                        m.toggle_this_machine_only(snap);
                    });
                })
                .build(kit)
                .key(MAP_THIS_MACHINE_ONLY_KEY),
        );
        for entry in &snapshot.coverage {
            let active = matches!(
                &map.source_filter,
                SourceFilter::Reporter(fp) if fp == &entry.reporter_fingerprint
            );
            let fp = entry.reporter_fingerprint.clone();
            let rep_target = target.clone();
            filter_row = filter_row.child(
                Button::new(format!("Via {}", entry.reporter_name))
                    .variant(if active {
                        ButtonVariant::Outline
                    } else {
                        ButtonVariant::Ghost
                    })
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        let fp = fp.clone();
                        mutate_target(w, &rep_target, tx, |m, snap, _| {
                            m.toggle_reporter_filter(fp, snap);
                        });
                    })
                    .build(kit)
                    .key(reporter_filter_key(&entry.reporter_fingerprint)),
            );
        }
    }

    let mut bar = col()
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(10.0)
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(top_row)
        .child(filter_row);

    if map.has_active_filters() {
        let clear_target = target.clone();
        let mut active_row = row().w_full().min_w(0.0).gap(8.0).center_y();
        if let Some(summary) = map.active_filter_summary(snapshot) {
            active_row = active_row.child(
                text(summary)
                    .key(MAP_ACTIVE_FILTERS_KEY)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            );
        }
        active_row = active_row.child(
            Button::new("Clear filters")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    mutate_target(w, &clear_target, tx, |m, snap, _| {
                        m.clear_filters(snap);
                    });
                })
                .build(kit)
                .key(MAP_CLEAR_FILTERS_KEY),
        );
        bar = bar.child(active_row);
    }

    if map.presentation == MapPresentation::Graph {
        let zoom_out_target = target.clone();
        let zoom_in_target = target.clone();
        let centre_target = target.clone();
        let focus_target = target.clone();
        let fit_target = target.clone();
        let reset_target = target.clone();
        let viewport_row = row()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .wrap()
            .child(
                Button::new("-")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        mutate_target(w, &zoom_out_target, tx, |m, snap, tx| {
                            m.zoom_out(snap, tx);
                        });
                    })
                    .build(kit)
                    .key(MAP_ZOOM_OUT_KEY)
                    .label("Zoom out"),
            )
            .child(
                text(format!("{}%", map.zoom_percent()))
                    .key(MAP_ZOOM_LABEL_KEY)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .nowrap(),
            )
            .child(
                Button::new("+")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        mutate_target(w, &zoom_in_target, tx, |m, snap, tx| {
                            m.zoom_in(snap, tx);
                        });
                    })
                    .build(kit)
                    .key(MAP_ZOOM_IN_KEY)
                    .label("Zoom in"),
            )
            .child(
                Button::new("Centre on this machine")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        mutate_target(w, &centre_target, tx, |m, snap, tx| {
                            m.centre_on_this_machine(snap, tx);
                        });
                    })
                    .build(kit)
                    .key(MAP_CENTRE_KEY),
            )
            .child(
                Button::new("Focus selection")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        mutate_target(w, &focus_target, tx, |m, snap, tx| {
                            m.focus_selection(snap, tx);
                        });
                    })
                    .build(kit)
                    .key(MAP_FOCUS_KEY),
            )
            .child(
                Button::new("Fit all")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        mutate_target(w, &fit_target, tx, |m, snap, tx| {
                            m.fit_all(snap, tx);
                        });
                    })
                    .build(kit)
                    .key(MAP_FIT_KEY),
            )
            .child(
                Button::new("Reset layout")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        mutate_target(w, &reset_target, tx, |m, snap, tx| {
                            m.reset_layout(snap, tx);
                        });
                    })
                    .build(kit)
                    .key(MAP_RESET_KEY),
            );
        bar = bar.child(viewport_row);
    }

    bar
}

fn evidence_banner(evidence: EvidenceStanding, kit: &Kit) -> El {
    let c = &kit.c;
    let message = match evidence {
        EvidenceStanding::Unavailable => {
            "Local pairing evidence is not available yet. Opening the network map does not start discovery or probe remotes."
        }
        EvidenceStanding::Partial {
            remotes_heard: true,
            peers_heard: false,
        } => {
            "Incoming peer evidence is currently unavailable. Outgoing pairings are shown from local records."
        }
        EvidenceStanding::Partial {
            remotes_heard: false,
            peers_heard: true,
        } => {
            "Outgoing remote evidence is currently unavailable. Incoming peers are shown from local records."
        }
        EvidenceStanding::Complete | EvidenceStanding::Partial { .. } => "",
    };
    row()
        .key(MAP_EVIDENCE_BANNER_KEY)
        .role("status")
        .live_region(LiveRegion::Polite)
        .w_full()
        .px(16.0)
        .py(8.0)
        .fill(c.layer_01)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text(message)
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        )
}

fn coverage_banner(coverage: &[ReporterCoverage], kit: &Kit) -> El {
    let c = &kit.c;
    let summary = coverage_summary_label(coverage);
    let mut details = row().w_full().min_w(0.0).gap(10.0).center_y();
    details = details.child(
        text(summary.clone())
            .font(kit.ty.small_medium)
            .color(c.text_base)
            .nowrap(),
    );
    for entry in coverage {
        let state_words = coverage_entry_label(entry);
        let role = coverage_status_role(entry.state);
        details = details.child(
            text(format!("{} · {state_words}", entry.reporter_name))
                .font(kit.ty.small)
                .color(theme::role(kit, role))
                .nowrap(),
        );
    }
    col()
        .key(MAP_COVERAGE_BANNER_KEY)
        .role("status")
        .live_region(LiveRegion::Polite)
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(4.0)
        .fill(c.layer_01)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(details)
        .child(
            text(PARTIAL_COVERAGE_NOTE)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
}

fn graph_surface(
    snapshot: &NetworkMapSnapshot,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
    _reduced_motion: bool,
) -> El {
    let graph_kit = theme::network_map_kit(kit);
    let selected_fp = map.selection.fingerprint().map(str::to_owned);
    let selected_group_id = map.selection.group_id().map(str::to_owned);
    let selected_group_members: std::collections::HashSet<String> = selected_group_id
        .as_deref()
        .and_then(|gid| snapshot.discovery_group(gid))
        .map(|g| g.members.iter().map(|m| m.fingerprint.clone()).collect())
        .unwrap_or_default();
    let this_selected = matches!(map.selection, MapSelection::ThisMachine);
    let selected_remote_name = snapshot.this_machine.selected_remote.clone();
    let machines_summary: std::collections::HashMap<
        String,
        (PortTone, bool, usize, Option<String>),
    > = snapshot
        .machines
        .iter()
        .map(|m| {
            let discovery_badge = if m.discovery_associations.is_empty() {
                None
            } else {
                let labels: Vec<&str> = m
                    .discovery_associations
                    .iter()
                    .map(|a| a.group_label.as_str())
                    .collect();
                let age = m
                    .freshest_discovery_age_ms()
                    .map(format_elapsed_age)
                    .unwrap_or_else(|| "just now".to_owned());
                Some(format!("Discovered: {} · {age}", labels.join(", ")))
            };
            (
                m.fingerprint.clone(),
                (
                    m.tone(),
                    m.is_selected_remote,
                    m.aliases.len(),
                    discovery_badge,
                ),
            )
        })
        .collect();

    let lens_target = target.clone();
    let change_target = target.clone();
    let layout_target = target.clone();

    let graph_el =
        NodeGraph::new(move |w: &mut Window| {
            &mut w
                .network_map
                .window_mut(&lens_target)
                .expect("network map target exists during NodeGraph interaction")
                .graph
        })
        .key(MAP_GRAPH_KEY)
        .label("Network map graph")
        .min_scale(MIN_ZOOM_SCALE)
        .padding(28.0)
        .node_view(move |node, _, k| {
            let id = node.id.as_str();
            let is_this = id == THIS_MACHINE_NODE_ID;
            let is_selected = if is_this {
                this_selected
            } else {
                selected_fp.as_deref() == Some(id)
            };
            let (tone, is_landing_remote, alias_count, discovery_badge) = if is_this {
                (PortTone::Info, false, 0, None)
            } else {
                machines_summary
                    .get(id)
                    .cloned()
                    .unwrap_or((PortTone::Neutral, false, 0, None))
            };
            let in_selected_group = !is_this && selected_group_members.contains(id);
            let ink = tone_ink(k, tone);
            let border_color = if is_selected {
                ink
            } else if in_selected_group {
                k.c.info.fg
            } else {
                ink.alpha(0.6)
            };
            let mut card = col()
                .items_center()
                .justify_center()
                .gap(3.0)
                .px(10.0)
                .py(6.0)
                .radius(k.radius.lg)
                .fill(k.c.layer_01)
                .border(
                    if is_selected || in_selected_group {
                        2.5
                    } else {
                        1.0
                    },
                    border_color,
                )
                .child(
                    text(node.title.clone())
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base)
                        .nowrap(),
                )
                .child(
                    text(node.subtitle.clone().unwrap_or_default())
                        .font(k.ty.small)
                        .color(ink)
                        .nowrap(),
                );
            if let Some(badge) = discovery_badge {
                card = card.child(
                    text(badge)
                        .font(TextStyle {
                            size: 10.0,
                            line_height: 13.0,
                            ..k.ty.small_medium
                        })
                        .color(k.c.info.fg)
                        .nowrap(),
                );
            } else if is_landing_remote {
                card = card.child(
                    text("Selected remote")
                        .font(TextStyle {
                            size: 10.0,
                            line_height: 13.0,
                            ..k.ty.small_medium
                        })
                        .color(k.c.info.fg)
                        .nowrap(),
                );
            } else if is_this && let Some(remote) = &selected_remote_name {
                card = card.child(
                    text(format!("New sessions begin on {remote}"))
                        .font(TextStyle {
                            size: 10.0,
                            line_height: 13.0,
                            ..k.ty.small
                        })
                        .color(k.c.text_muted)
                        .nowrap(),
                );
            } else if alias_count > 1 {
                card = card.child(
                    text(format!("{alias_count} aliases"))
                        .font(TextStyle {
                            size: 10.0,
                            line_height: 13.0,
                            ..k.ty.small
                        })
                        .color(k.c.text_muted)
                        .nowrap(),
                );
            }
            card
        })
        .on_change(
            move |w: &mut Window, change: NodeGraphChange, tx: &mut Tx| {
                mutate_target(w, &change_target, tx, |m, snap, _| match change {
                    NodeGraphChange::SelectionChanged { nodes, edges } => {
                        if let Some(sel) = edges.last().and_then(|e| {
                            NetworkMapWindow::selection_from_edge_id(e.as_str(), snap)
                        }) {
                            m.select(sel, snap);
                        } else if let Some(sel) = nodes.last().and_then(|n| {
                            NetworkMapWindow::selection_from_node_id(n.as_str(), snap)
                        }) {
                            m.select(sel, snap);
                        }
                    }
                    NodeGraphChange::MoveNodes { moves, .. } => {
                        for mv in moves {
                            m.record_node_position(mv.id.as_str(), mv.to);
                        }
                    }
                    _ => {}
                });
            },
        )
        .build(&map.graph, map.viewport, &graph_kit)
        .on_layout(move |w: &mut Window, [_, _, width, height]| {
            if let Some(m) = w.network_map.window_mut(&layout_target)
                && width > 0.0
                && height > 0.0
            {
                m.viewport = [width, height];
            }
        });

    let mut container = col().w_full().h_full().min_w(0.0).min_h(0.0);

    if let Some(strip) = discovery_groups_strip(snapshot, map, target, kit) {
        container = container.child(strip);
    }

    container = container.child(graph_el);

    // Non-colour line-style legend so every path state is legible without colour (#1284).
    let legend_text =
        "Line styles: solid = active · dashed curve = validated backup · dotted step = idle";
    container = container.child(
        row()
            .key(MAP_LEGEND_KEY)
            .role("note")
            .label(legend_text)
            .w_full()
            .px(16.0)
            .py(6.0)
            .fill(kit.c.layer_01)
            .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted)
            .child(
                text(legend_text)
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .wrap(),
            ),
    );

    if snapshot.is_empty() && snapshot.evidence == EvidenceStanding::Complete {
        container = container.child(empty_pairings_strip(kit));
    }

    container
}

fn discovery_groups_strip(
    snapshot: &NetworkMapSnapshot,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> Option<El> {
    let c = &kit.c;
    if snapshot.discovery_standing == LocalDiscoveryStanding::DeniedOrDisabled {
        return Some(
            row()
                .key(MAP_DISCOVERY_DENIED_KEY)
                .role("status")
                .w_full()
                .px(16.0)
                .py(8.0)
                .fill(c.layer_01)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                .child(
                    text(DISCOVERY_DENIED_NOTICE)
                        .font(kit.ty.small)
                        .color(theme::role(kit, StatusRole::Warning))
                        .wrap(),
                ),
        );
    }

    let matching_groups = matching_discovery_groups(snapshot, &map.search.text);
    if matching_groups.is_empty() {
        return None;
    }

    let mut chips = row().w_full().min_w(0.0).gap(8.0).center_y().wrap();
    for group in matching_groups {
        let selected = map.selection.group_id() == Some(group.id.as_str());
        let gid = group.id.clone();
        let g_target = target.clone();
        let age = format_elapsed_age(group.freshest_age_ms);
        let relay_suffix = if group.has_relay_member() {
            " · relay active"
        } else {
            ""
        };
        let label = if group.is_inferred() {
            format!(
                "{} · Inferred ({}) · {} · {age}{relay_suffix}",
                group.display_label,
                group.redacted_interface_summary(),
                group.member_count_label()
            )
        } else {
            format!(
                "{} · {} · {age}{relay_suffix}",
                group.display_label,
                group.member_count_label()
            )
        };
        let filtered_here = map.group_filter.as_deref() == Some(group.id.as_str());
        let filter_gid = group.id.clone();
        let filter_target = target.clone();
        chips = chips.child(
            row()
                .gap(4.0)
                .center_y()
                .child(
                    row()
                        .key(graph_group_key(&group.id))
                        .role("button")
                        .label(format!("Local discovery group {label}"))
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .px(10.0)
                        .py(5.0)
                        .radius(kit.radius.md)
                        .fill(if selected { c.layer_03 } else { c.bg_base })
                        .border(
                            if selected { 1.5 } else { 1.0 },
                            if selected {
                                c.border_focus
                            } else {
                                c.border_base
                            },
                        )
                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                            let sel = MapSelection::DiscoveryGroup {
                                group_id: gid.clone(),
                            };
                            mutate_target(w, &g_target, tx, |m, snap, _| {
                                m.select(sel, snap);
                            });
                        })
                        .child(
                            text(label)
                                .font(kit.ty.small_medium)
                                .color(c.text_base)
                                .nowrap(),
                        ),
                )
                .child(
                    Button::new(if filtered_here { "Filtered" } else { "Filter" })
                        .variant(if filtered_here {
                            ButtonVariant::Outline
                        } else {
                            ButtonVariant::Ghost
                        })
                        .control_size(ControlSize::Small)
                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                            let next = if filtered_here {
                                None
                            } else {
                                Some(filter_gid.clone())
                            };
                            mutate_target(w, &filter_target, tx, |m, snap, _| {
                                m.set_group_filter(next, snap);
                            });
                        })
                        .build(kit)
                        .key(group_filter_key(&group.id))
                        .label(format!("Filter by group {}", group.display_label)),
                ),
        );
    }

    Some(
        col()
            .key(MAP_DISCOVERY_GROUPS_KEY)
            .role("region")
            .label("Local discovery groups")
            .w_full()
            .min_w(0.0)
            .px(16.0)
            .py(8.0)
            .gap(6.0)
            .fill(c.layer_01)
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        text("Local discovery")
                            .font(kit.ty.small_medium)
                            .color(c.text_base)
                            .nowrap(),
                    )
                    .child(
                        text(DISCOVERY_UNCERTAINTY_SHORT)
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .wrap(),
                    ),
            )
            .child(chips),
    )
}

fn empty_pairings_strip(kit: &Kit) -> El {
    let c = &kit.c;
    row()
        .key(MAP_EMPTY_KEY)
        .role("status")
        .w_full()
        .px(16.0)
        .py(10.0)
        .fill(c.layer_01)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            text("No pairings yet. Pair another machine or phone to see its connections here.")
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
}

fn list_surface(
    snapshot: &NetworkMapSnapshot,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut list = col()
        .key(MAP_LIST_KEY)
        .role("list")
        .label("Network map list")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(10.0)
        .scroll(ScrollSpec::default());

    // Always show "This machine" first so the observation point is explicit.
    let this_selected = matches!(map.selection, MapSelection::ThisMachine);
    let this_target = target.clone();
    list = list.child(
        row()
            .key("network-map-list-this-machine")
            .role("button")
            .label("This machine")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .w_full()
            .min_w(0.0)
            .padding(12.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.lg)
            .fill(if this_selected {
                c.layer_02
            } else {
                c.layer_01
            })
            .border(
                if this_selected { 2.0 } else { 1.0 },
                if this_selected {
                    c.border_focus
                } else {
                    c.border_base
                },
            )
            .on_press(move |w: &mut Window, tx: &mut Tx| {
                mutate_target(w, &this_target, tx, |m, snap, _| {
                    m.select(MapSelection::ThisMachine, snap);
                });
            })
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text("This machine")
                            .font(kit.ty.ui_medium)
                            .color(c.text_base),
                    )
                    .child(
                        text(
                            snapshot
                                .this_machine
                                .fingerprint
                                .as_deref()
                                .map(short_fingerprint)
                                .unwrap_or_else(|| "Observation point".to_owned()),
                        )
                        .font(kit.ty.small)
                        .color(c.text_muted),
                    ),
            ),
    );

    if snapshot.discovery_standing == LocalDiscoveryStanding::DeniedOrDisabled {
        list = list.child(
            col()
                .key(MAP_DISCOVERY_DENIED_KEY)
                .role("status")
                .w_full()
                .padding(12.0)
                .radius(kit.radius.lg)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text(DISCOVERY_DENIED_NOTICE)
                        .font(kit.ty.small)
                        .color(theme::role(kit, StatusRole::Warning))
                        .wrap(),
                ),
        );
    } else {
        let matching_groups = matching_discovery_groups(snapshot, &map.search.text);
        if !matching_groups.is_empty() {
            let mut groups_section = col()
                .key(MAP_LIST_DISCOVERY_KEY)
                .role("region")
                .label("Local discovery groups")
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(
                    text(format!("Local discovery · {DISCOVERY_UNCERTAINTY_SHORT}"))
                        .font(kit.ty.small_medium)
                        .color(c.text_muted)
                        .wrap(),
                );
            for group in matching_groups {
                groups_section =
                    groups_section.child(list_discovery_group_card(group, map, target, kit));
            }
            list = list.child(groups_section);
        }
    }

    if snapshot.is_empty() {
        let empty_words = if snapshot.evidence.is_unavailable() {
            "Local pairing evidence is currently unavailable."
        } else {
            "No pairings yet. Pair another machine or phone to see its connections here."
        };
        return list.child(
            col()
                .key(MAP_EMPTY_KEY)
                .w_full()
                .padding(16.0)
                .radius(kit.radius.lg)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text(empty_words)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                ),
        );
    }

    let visible: Vec<&MachineNode> = snapshot
        .machines
        .iter()
        .filter(|m| map.machine_visible(m, snapshot))
        .collect();

    let visible_discovered: Vec<&DiscoveredMachineNode> = snapshot
        .discovered_machines
        .iter()
        .filter(|m| map.discovered_machine_visible(m))
        .collect();

    if !snapshot.coverage.is_empty() {
        let mut coverage_section = col()
            .key(MAP_LIST_COVERAGE_KEY)
            .w_full()
            .min_w(0.0)
            .padding(12.0)
            .gap(6.0)
            .radius(kit.radius.lg)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .child(
                text(format!(
                    "Source coverage · {}",
                    coverage_summary_label(&snapshot.coverage)
                ))
                .font(kit.ty.small_medium)
                .color(c.text_base),
            );
        for entry in &snapshot.coverage {
            let state_words = coverage_entry_label(entry);
            let role = coverage_status_role(entry.state);
            coverage_section = coverage_section.child(
                text(format!("{} · {state_words}", entry.reporter_name))
                    .font(kit.ty.small)
                    .color(theme::role(kit, role))
                    .wrap(),
            );
        }
        coverage_section = coverage_section.child(
            text(PARTIAL_COVERAGE_NOTE)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
        list = list.child(coverage_section);
    }

    if visible.is_empty() && visible_discovered.is_empty() {
        return list.child(
            col()
                .key("network-map-list-no-matches")
                .w_full()
                .padding(16.0)
                .radius(kit.radius.lg)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text("No machines match the current search or filter.")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                ),
        );
    }

    for machine in visible {
        list = list.child(list_machine_card(machine, snapshot, map, target, kit));
    }

    let visible_reported: Vec<&AttributedRelationship> = snapshot
        .reported_relationships
        .iter()
        .filter(|r| !r.stale && !r.connections.is_empty() && map.reported_relationship_visible(r))
        .collect();
    let mut reported_rows: Vec<El> = Vec::new();
    let mut unmatched_notes_shown: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    for rel in visible_reported {
        let dir_words =
            disclosed_direction_label(rel.direction, &rel.reporter_name, &rel.peer_name);
        if let Some((canon_src, canon_dst)) = NetworkMapSnapshot::canonical_directed_endpoints(
            &rel.reporter_fingerprint,
            rel.direction,
            &rel.peer_fingerprint,
        ) && snapshot
            .reconciled_pairing(canon_src, canon_dst)
            .is_some_and(|p| p.exact_connection_count.is_none())
            && unmatched_notes_shown.insert((canon_src.to_owned(), canon_dst.to_owned()))
        {
            reported_rows.push(
                text(format!("{dir_words} · {UNMATCHED_ACCOUNTS_NOTE}"))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            );
        }
        for conn in &rel.connections {
            if snapshot.is_reported_connection_absorbed(
                &rel.reporter_fingerprint,
                rel.direction,
                &rel.peer_fingerprint,
                &conn.connection_id,
            ) {
                continue;
            }
            let reconciled = snapshot.reconciled_match_for_reported_connection(
                &rel.reporter_fingerprint,
                rel.direction,
                &rel.peer_fingerprint,
                &conn.connection_id,
            );
            let conn_selected = matches!(
                &map.selection,
                MapSelection::ReportedConnection {
                    reporter_fingerprint,
                    direction,
                    peer_fingerprint,
                    connection_id,
                } if reporter_fingerprint == &rel.reporter_fingerprint
                    && *direction == rel.direction
                    && peer_fingerprint == &rel.peer_fingerprint
                    && connection_id == &conn.connection_id
            );
            let r_fp = rel.reporter_fingerprint.clone();
            let r_dir = rel.direction;
            let p_fp = rel.peer_fingerprint.clone();
            let c_id = conn.connection_id.clone();
            let r_target = target.clone();
            let (headline, detail_lines, tone) = match reconciled {
                Some(ReconciledConnection::Matched {
                    primary_account,
                    secondary_account,
                    agreement: ReconciliationAgreement::ReportsDiffer,
                    ..
                }) => (
                    format!(
                        "{dir_words} · {}",
                        reports_differ_summary(primary_account, secondary_account)
                    ),
                    vec![
                        format!(
                            "{}: {}",
                            primary_account.attribution_label(),
                            primary_account.observation_summary()
                        ),
                        format!(
                            "{}: {}",
                            secondary_account.attribution_label(),
                            secondary_account.observation_summary()
                        ),
                    ],
                    PortTone::Warning,
                ),
                Some(ReconciledConnection::Matched {
                    primary_account,
                    secondary_account,
                    agreement: ReconciliationAgreement::Agreed,
                    ..
                }) => (
                    format!(
                        "{dir_words} · {} · {REPORTS_AGREE_LABEL} ({}, {})",
                        conn.primary_label(),
                        primary_account.attribution_label(),
                        secondary_account.attribution_label()
                    ),
                    Vec::new(),
                    PortTone::Success,
                ),
                _ => (
                    format!(
                        "{dir_words} · {} · {} · {}",
                        conn.primary_label(),
                        conn.backup_summary_label(),
                        reported_by_label(&rel.reporter_name)
                    ),
                    Vec::new(),
                    rel.tone(),
                ),
            };
            let mut item = col()
                .key(format!(
                    "network-map-list-remote-conn-{}-{}",
                    rel.edge_id(),
                    conn.connection_id
                ))
                .role("button")
                .label(headline.clone())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .gap(4.0)
                .radius(kit.radius.md)
                .fill(if conn_selected { c.layer_03 } else { c.bg_base })
                .border(
                    1.0,
                    if conn_selected {
                        c.border_focus
                    } else {
                        c.border_base
                    },
                )
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    let sel = MapSelection::ReportedConnection {
                        reporter_fingerprint: r_fp.clone(),
                        direction: r_dir,
                        peer_fingerprint: p_fp.clone(),
                        connection_id: c_id.clone(),
                    };
                    mutate_target(w, &r_target, tx, |m, snap, _| {
                        m.select(sel, snap);
                    });
                })
                .child(
                    text(headline)
                        .font(kit.ty.small_medium)
                        .color(tone_ink(kit, tone))
                        .wrap(),
                );
            for detail in detail_lines {
                item = item.child(text(detail).font(kit.ty.small).color(c.text_muted).wrap());
            }
            reported_rows.push(item);
        }
    }
    if !reported_rows.is_empty() {
        let mut reported_section = col()
            .key(MAP_LIST_REPORTED_KEY)
            .w_full()
            .min_w(0.0)
            .padding(12.0)
            .gap(6.0)
            .radius(kit.radius.lg)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .child(
                text("Reported connections")
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            );
        for item in reported_rows {
            reported_section = reported_section.child(item);
        }
        list = list.child(reported_section);
    }

    if !visible_discovered.is_empty() {
        let mut discovered_section = col()
            .key(MAP_LIST_DISCOVERED_KEY)
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .child(
                text("Discovered through other machines")
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            );
        for discovered in visible_discovered {
            discovered_section = discovered_section
                .child(list_discovered_machine_card(discovered, map, target, kit));
        }
        list = list.child(discovered_section);
    }

    list
}

fn list_discovered_machine_card(
    discovered: &DiscoveredMachineNode,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let selected = matches!(
        &map.selection,
        MapSelection::DiscoveredMachine { fingerprint } if fingerprint == &discovered.fingerprint
    );
    let fp = discovered.fingerprint.clone();
    let d_target = target.clone();
    let header = row()
        .key(list_discovered_machine_key(&discovered.fingerprint))
        .role("button")
        .label(format!(
            "{} · {}",
            discovered.primary_name,
            discovered.subtitle()
        ))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            let sel = MapSelection::DiscoveredMachine {
                fingerprint: fp.clone(),
            };
            mutate_target(w, &d_target, tx, |m, snap, _| {
                m.select(sel, snap);
            });
        })
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(discovered.primary_name.clone())
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "{} · {}",
                        short_fingerprint(&discovered.fingerprint),
                        discovered.subtitle()
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                ),
        )
        .child(
            text(DISCOVERED_MACHINE_BADGE)
                .font(kit.ty.small_medium)
                .color(c.text_muted)
                .nowrap(),
        );

    let mut card = col()
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(kit.radius.lg)
        .fill(if selected { c.layer_02 } else { c.layer_01 })
        .border(
            if selected { 2.0 } else { 1.0 },
            if selected {
                c.border_focus
            } else {
                c.border_base
            },
        )
        .child(header);

    for rel in &discovered.relationships {
        let rel_selected = matches!(
            &map.selection,
            MapSelection::ReportedRelationship {
                reporter_fingerprint,
                direction,
                peer_fingerprint,
            } if reporter_fingerprint == &rel.reporter_fingerprint
                && *direction == rel.direction
                && peer_fingerprint == &rel.peer_fingerprint
        );
        let r_fp = rel.reporter_fingerprint.clone();
        let r_dir = rel.direction;
        let p_fp = rel.peer_fingerprint.clone();
        let r_target = target.clone();
        let dir_words =
            disclosed_direction_label(rel.direction, &rel.reporter_name, &rel.peer_name);
        let conn_words = disclosed_connectivity_label(rel.connectivity);
        let attr_words = reported_by_label(&rel.reporter_name);
        card = card.child(
            row()
                .key(list_reported_relationship_key(
                    &rel.reporter_fingerprint,
                    rel.direction,
                    &rel.peer_fingerprint,
                ))
                .role("button")
                .label(format!("{dir_words} · {conn_words} · {attr_words}"))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(if rel_selected { c.layer_03 } else { c.bg_base })
                .border(
                    1.0,
                    if rel_selected {
                        c.border_focus
                    } else {
                        c.border_base
                    },
                )
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    let sel = MapSelection::ReportedRelationship {
                        reporter_fingerprint: r_fp.clone(),
                        direction: r_dir,
                        peer_fingerprint: p_fp.clone(),
                    };
                    mutate_target(w, &r_target, tx, |m, snap, _| {
                        m.select(sel, snap);
                    });
                })
                .child(
                    text(format!("{dir_words} · {conn_words}"))
                        .font(kit.ty.small_medium)
                        .color(tone_ink(kit, rel.tone()))
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(attr_words)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .nowrap(),
                ),
        );
    }

    card
}

fn list_discovery_group_card(
    group: &DiscoveryGroupNode,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let selected = map.selection.group_id() == Some(group.id.as_str());
    let gid = group.id.clone();
    let g_target = target.clone();
    let age = format_elapsed_age(group.freshest_age_ms);
    let member_names: Vec<&str> = group
        .members
        .iter()
        .map(|m| m.primary_name.as_str())
        .collect();
    let mut subtitle = if let Some(inf) = &group.inference {
        format!(
            "Inferred group · {} · {} · {} · Observed {}",
            inf.corroboration.label(),
            group.redacted_interface_summary(),
            group.member_count_label(),
            age
        )
    } else {
        format!(
            "{} · {} · {} · Observed {}",
            group.label_source.label(),
            group.redacted_interface_summary(),
            group.member_count_label(),
            age
        )
    };
    if group.has_relay_member() {
        subtitle.push_str(" · active work may still use a Shaman relay");
    }

    col()
        .key(list_group_key(&group.id))
        .role("button")
        .label(format!(
            "Local discovery group {} · {}",
            group.display_label, subtitle
        ))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(4.0)
        .radius(kit.radius.lg)
        .fill(if selected { c.layer_02 } else { c.layer_01 })
        .border(
            if selected { 2.0 } else { 1.0 },
            if selected {
                c.border_focus
            } else {
                c.border_base
            },
        )
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            let sel = MapSelection::DiscoveryGroup {
                group_id: gid.clone(),
            };
            mutate_target(w, &g_target, tx, |m, snap, _| {
                m.select(sel, snap);
            });
        })
        .child(
            text(group.display_label.clone())
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(text(subtitle).font(kit.ty.small).color(c.text_muted).wrap())
        .child(
            text(format!("Discovered machines: {}", member_names.join(", ")))
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap(),
        )
}

fn list_machine_card(
    machine: &MachineNode,
    snapshot: &NetworkMapSnapshot,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let machine_selected = matches!(
        &map.selection,
        MapSelection::Machine { fingerprint, .. } if fingerprint == &machine.fingerprint
    );
    let fp = machine.fingerprint.clone();
    let primary = machine.primary_name.clone();
    let m_target = target.clone();

    let mut header = row()
        .key(list_machine_key(&machine.fingerprint))
        .role("button")
        .label(spoken_machine_label(machine))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            let sel = MapSelection::Machine {
                fingerprint: fp.clone(),
                alias: Some(primary.clone()),
            };
            mutate_target(w, &m_target, tx, |m, snap, _| {
                m.select(sel, snap);
            });
        })
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(machine.primary_name.clone())
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "{} · {}",
                        short_fingerprint(&machine.fingerprint),
                        machine.subtitle()
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                ),
        );

    if machine.is_selected_remote {
        header = header.child(
            text("Selected remote")
                .font(kit.ty.small_medium)
                .color(c.info.fg)
                .nowrap(),
        );
    }

    let mut card = col()
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(kit.radius.lg)
        .fill(if machine_selected {
            c.layer_02
        } else {
            c.layer_01
        })
        .border(
            if machine_selected { 2.0 } else { 1.0 },
            if machine_selected {
                c.border_focus
            } else {
                c.border_base
            },
        )
        .child(header);

    if !machine.discovery_associations.is_empty() {
        let assoc_summary = machine
            .discovery_associations
            .iter()
            .map(|a| format!("{} ({})", a.group_label, format_elapsed_age(a.age_ms)))
            .collect::<Vec<_>>()
            .join(", ");
        card = card.child(
            text(format!(
                "Discovered locally: {assoc_summary} · per-interface only"
            ))
            .font(kit.ty.small)
            .color(c.info.fg)
            .wrap(),
        );
    }

    for out in &machine.outgoing {
        card = card.child(list_outgoing_row(out, map, target, kit));
        if let Some(backup_kind) = out.aggregate_backup {
            card = card.child(
                text(format!(
                    "Validated backup · {} · ownership unknown across connections",
                    backup_kind.label()
                ))
                .key(format!(
                    "network-map-list-aggregate-backup-{}-{}",
                    out.fingerprint, out.alias
                ))
                .font(kit.ty.small)
                .color(c.info.fg)
                .pl(20.0)
                .wrap(),
            );
        }
        for conn in &out.connections {
            card = card.child(list_connection_row(
                conn,
                &machine.primary_name,
                &out.fingerprint,
                &out.alias,
                out.access.is_paused(),
                snapshot,
                map,
                target,
                kit,
            ));
            for backup in conn.ready_backups() {
                card = card.child(list_backup_row(
                    conn,
                    backup,
                    &out.fingerprint,
                    &out.alias,
                    map,
                    target,
                    kit,
                ));
            }
        }
        if let Some(own_fp) = snapshot.this_machine.fingerprint.as_deref()
            && snapshot
                .reconciled_pairing(own_fp, &out.fingerprint)
                .is_some_and(|p| p.exact_connection_count.is_none())
        {
            card = card.child(
                text(UNMATCHED_ACCOUNTS_NOTE)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .pl(20.0)
                    .wrap(),
            );
        }
    }
    for inc in &machine.incoming {
        card = card.child(list_incoming_row(inc, map, target, kit));
        for conn in &inc.connections {
            card = card.child(list_connection_row(
                conn,
                &machine.primary_name,
                &inc.fingerprint,
                &inc.peer_id,
                inc.access.is_paused(),
                snapshot,
                map,
                target,
                kit,
            ));
            for backup in conn.ready_backups() {
                card = card.child(list_backup_row(
                    conn,
                    backup,
                    &inc.fingerprint,
                    &inc.peer_id,
                    map,
                    target,
                    kit,
                ));
            }
        }
        if let Some(own_fp) = snapshot.this_machine.fingerprint.as_deref()
            && snapshot
                .reconciled_pairing(&inc.fingerprint, own_fp)
                .is_some_and(|p| p.exact_connection_count.is_none())
        {
            card = card.child(
                text(UNMATCHED_ACCOUNTS_NOTE)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .pl(20.0)
                    .wrap(),
            );
        }
    }

    card
}

fn list_outgoing_row(
    out: &OutgoingPairing,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let selected = matches!(
        &map.selection,
        MapSelection::Outgoing { fingerprint, alias }
            if fingerprint == &out.fingerprint && alias == &out.alias
    );
    let fp = out.fingerprint.clone();
    let alias = out.alias.clone();
    let row_target = target.clone();
    let ways_note = match out.saved_ways.len() {
        0 => "No saved ways".to_owned(),
        1 => "1 saved way".to_owned(),
        n => format!("{n} saved ways"),
    };
    let line = format!(
        "This machine → {} · {} · {} · {}",
        out.alias,
        out.connectivity.short_label(),
        out.access.label(),
        ways_note
    );

    row()
        .key(list_outgoing_key(&out.fingerprint, &out.alias))
        .role("button")
        .label(spoken_outgoing_label(out))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .radius(kit.radius.md)
        .fill(if selected { c.layer_03 } else { c.bg_base })
        .border(
            1.0,
            if selected {
                c.border_focus
            } else {
                c.border_muted
            },
        )
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            let sel = MapSelection::Outgoing {
                fingerprint: fp.clone(),
                alias: alias.clone(),
            };
            mutate_target(w, &row_target, tx, |m, snap, _| {
                m.select(sel, snap);
            });
        })
        .child(text(line).font(kit.ty.small).color(c.text_base).wrap())
}

fn list_incoming_row(
    inc: &IncomingPairing,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let selected = matches!(
        &map.selection,
        MapSelection::Incoming { fingerprint, peer_id }
            if fingerprint == &inc.fingerprint && peer_id == &inc.peer_id
    );
    let fp = inc.fingerprint.clone();
    let peer_id = inc.peer_id.clone();
    let row_target = target.clone();
    let line = format!(
        "{} → This machine · {} · {}",
        inc.name,
        inc.connectivity.short_label(),
        inc.access.label()
    );

    row()
        .key(list_incoming_key(&inc.fingerprint, &inc.peer_id))
        .role("button")
        .label(spoken_incoming_label(inc))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .radius(kit.radius.md)
        .fill(if selected { c.layer_03 } else { c.bg_base })
        .border(
            1.0,
            if selected {
                c.border_focus
            } else {
                c.border_muted
            },
        )
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            let sel = MapSelection::Incoming {
                fingerprint: fp.clone(),
                peer_id: peer_id.clone(),
            };
            mutate_target(w, &row_target, tx, |m, snap, _| {
                m.select(sel, snap);
            });
        })
        .child(text(line).font(kit.ty.small).color(c.text_base).wrap())
}

#[allow(clippy::too_many_arguments)]
fn list_connection_row(
    conn: &LiveConnectionRecord,
    peer_name: &str,
    fingerprint: &str,
    pairing_key: &str,
    paused: bool,
    snapshot: &NetworkMapSnapshot,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let selected = matches!(
        &map.selection,
        MapSelection::Connection {
            fingerprint: sel_fp,
            direction,
            pairing_key: sel_key,
            connection_id,
        } if sel_fp == fingerprint
            && *direction == conn.direction
            && sel_key == pairing_key
            && connection_id == &conn.connection_id
    );
    let mut line = format!(
        "{} · {}",
        conn.connection_id,
        connection_edge_label(conn, paused)
    );
    if let Some(primary) = &conn.primary
        && let Some((local_leg, far_leg)) = primary.relay_leg_labels(&conn.connection_id)
    {
        line.push_str(&format!(" · {local_leg} · {far_leg}"));
    }
    if !conn.missing_evidence.is_empty() {
        let missing = conn
            .missing_evidence
            .iter()
            .map(|m| m.label())
            .collect::<Vec<_>>()
            .join(", ");
        line.push_str(&format!(" · {missing}"));
    }
    let mut is_disagreeing = false;
    if let Some(ReconciledConnection::Matched {
        primary_account,
        secondary_account,
        agreement,
        ..
    }) = snapshot.reconciled_match_for_local_connection(
        conn.direction,
        fingerprint,
        &conn.connection_id,
    ) {
        match agreement {
            ReconciliationAgreement::ReportsDiffer => {
                is_disagreeing = true;
                line.push_str(&format!(
                    " · {}",
                    reports_differ_summary(primary_account, secondary_account)
                ));
            }
            ReconciliationAgreement::Agreed => {
                line.push_str(&format!(" · {REPORTS_AGREE_LABEL}"));
            }
        }
    }
    let fp = fingerprint.to_owned();
    let dir = conn.direction;
    let pkey = pairing_key.to_owned();
    let cid = conn.connection_id.clone();
    let row_target = target.clone();

    let spoken = spoken_connection_label(peer_name, conn, paused);
    row()
        .key(list_connection_key(&conn.connection_id))
        .role("button")
        .label(spoken)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .pl(20.0)
        .pr(10.0)
        .py(6.0)
        .radius(kit.radius.md)
        .fill(if selected { c.layer_03 } else { c.bg_base })
        .border(
            1.0,
            if selected {
                c.border_focus
            } else {
                c.border_muted
            },
        )
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            let sel = MapSelection::Connection {
                fingerprint: fp.clone(),
                direction: dir,
                pairing_key: pkey.clone(),
                connection_id: cid.clone(),
            };
            mutate_target(w, &row_target, tx, |m, snap, _| {
                m.select(sel, snap);
            });
        })
        .child(
            text(line)
                .font(kit.ty.small)
                .color(if is_disagreeing {
                    tone_ink(kit, PortTone::Warning)
                } else {
                    c.text_base
                })
                .wrap(),
        )
}

#[allow(clippy::too_many_arguments)]
fn list_backup_row(
    conn: &LiveConnectionRecord,
    backup: &shaman_protocol::BackupPathObservation,
    fingerprint: &str,
    pairing_key: &str,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let selected = matches!(
        &map.selection,
        MapSelection::Connection {
            fingerprint: sel_fp,
            direction,
            pairing_key: sel_key,
            connection_id,
        } if sel_fp == fingerprint
            && *direction == conn.direction
            && sel_key == pairing_key
            && connection_id == &conn.connection_id
    );
    let mut line = format!(
        "Validated backup · {} · {}",
        backup.label(),
        conn.connection_id
    );
    if let shaman_protocol::PathLatencyReading::Measured { smoothed_ms, .. } = backup.latency {
        line.push_str(&format!(" · {smoothed_ms} ms"));
    }
    let spoken = spoken_backup_label(&conn.connection_id, backup);
    let fp = fingerprint.to_owned();
    let dir = conn.direction;
    let pkey = pairing_key.to_owned();
    let cid = conn.connection_id.clone();
    let row_target = target.clone();

    row()
        .key(list_backup_key(&conn.connection_id, &backup.path_id))
        .role("button")
        .label(spoken)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .pl(34.0)
        .pr(10.0)
        .py(5.0)
        .radius(kit.radius.md)
        .fill(if selected { c.layer_02 } else { c.bg_base })
        .border(
            1.0,
            if selected {
                c.border_focus
            } else {
                c.border_muted
            },
        )
        .on_press(move |w: &mut Window, tx: &mut Tx| {
            let sel = MapSelection::Connection {
                fingerprint: fp.clone(),
                direction: dir,
                pairing_key: pkey.clone(),
                connection_id: cid.clone(),
            };
            mutate_target(w, &row_target, tx, |m, snap, _| {
                m.select(sel, snap);
            });
        })
        .child(text(line).font(kit.ty.small).color(c.text_muted).wrap())
}

/// Button offered in the inspector for locally paired machines to jump straight
/// to Settings → Remote access → Network sharing without editing permissions
/// (#1274, #1293). Never shown for discovered-only machines.
fn manage_sharing_button(kit: &Kit) -> El {
    Button::new(shaman_client_model::network_sharing::MANAGE_NETWORK_SHARING_LABEL)
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .on_press(|w: &mut Window, tx: &mut Tx| {
            w.open_network_sharing_settings(tx);
        })
        .build(kit)
        .key(MAP_MANAGE_SHARING_KEY)
}

/// Draws the right inspector for the active selection in `target`.
pub(crate) fn view_inspector(window: &Window, target: &MapTarget, kit: &Kit) -> El {
    let snapshot = window.network_map.snapshot();
    let Some(map) = window.network_map.window(target) else {
        return el().w_full().h_full();
    };
    let c = &kit.c;

    let mut panel = col()
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(8.0)
        .scroll(ScrollSpec::default());

    match &map.selection {
        MapSelection::ThisMachine => {
            let outgoing_count: usize = snapshot.machines.iter().map(|m| m.outgoing.len()).sum();
            let incoming_count: usize = snapshot.machines.iter().map(|m| m.incoming.len()).sum();
            let connected_incoming: usize = snapshot
                .machines
                .iter()
                .flat_map(|m| &m.incoming)
                .filter(|p| p.connectivity.is_active())
                .count();
            let paused_count: usize = snapshot
                .machines
                .iter()
                .map(|m| {
                    m.outgoing.iter().filter(|p| p.access.is_paused()).count()
                        + m.incoming.iter().filter(|p| p.access.is_paused()).count()
                })
                .sum();

            let discovery_summary = match snapshot.discovery_standing {
                LocalDiscoveryStanding::Active if snapshot.discovery_groups.is_empty() => {
                    "No current announcements".to_owned()
                }
                LocalDiscoveryStanding::Active => {
                    let group_count = snapshot.discovery_groups.len();
                    let assoc_count: usize = snapshot
                        .discovery_groups
                        .iter()
                        .map(|g| g.members.len())
                        .sum();
                    format!(
                        "{group_count} interface {} · {assoc_count} {}",
                        if group_count == 1 { "group" } else { "groups" },
                        if assoc_count == 1 {
                            "association"
                        } else {
                            "associations"
                        }
                    )
                }
                LocalDiscoveryStanding::DeniedOrDisabled => {
                    "Turned off or permission denied".to_owned()
                }
                LocalDiscoveryStanding::Unavailable => "Unavailable".to_owned(),
            };

            panel = panel
                .child(inspector_heading("This machine", kit))
                .child(inspector_row(
                    "Identity",
                    snapshot
                        .this_machine
                        .fingerprint
                        .as_deref()
                        .unwrap_or("Unavailable"),
                    kit,
                ))
                .child(inspector_row("Evidence", snapshot.evidence.label(), kit))
                .child(inspector_row("Local discovery", &discovery_summary, kit))
                .child(inspector_row(
                    "New sessions begin on",
                    snapshot
                        .this_machine
                        .selected_remote
                        .as_deref()
                        .unwrap_or("This machine"),
                    kit,
                ))
                .child(inspector_row(
                    "Paired identities",
                    &snapshot.machines.len().to_string(),
                    kit,
                ))
                .child(inspector_row(
                    "Outgoing pairings",
                    &outgoing_count.to_string(),
                    kit,
                ))
                .child(inspector_row(
                    "Incoming pairings",
                    &format!("{incoming_count} ({connected_incoming} connected)"),
                    kit,
                ))
                .child(inspector_row(
                    "Paused directions",
                    &paused_count.to_string(),
                    kit,
                ))
                .child(inspector_row(
                    "Live connections",
                    &snapshot.live_connection_count().to_string(),
                    kit,
                ));
        }
        MapSelection::Machine { fingerprint, alias } => {
            if let Some(machine) = snapshot.machine(fingerprint) {
                panel = panel
                    .child(inspector_heading(&machine.primary_name, kit))
                    .child(inspector_row("Full identity", &machine.fingerprint, kit));

                if let Some(selected_alias) = alias {
                    panel = panel.child(inspector_row("Selected alias", selected_alias, kit));
                }

                if machine.is_selected_remote {
                    panel = panel.child(inspector_row("New sessions", "Begin here", kit));
                }

                if !machine.aliases.is_empty() {
                    let alias_list = machine
                        .aliases
                        .iter()
                        .map(|a| a.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    panel = panel.child(inspector_row("Aliases", &alias_list, kit));
                }

                panel = panel.child(section_label("Local discovery", kit));
                if !machine.discovery_associations.is_empty() {
                    for el in inspector_machine_discovery_associations(
                        &machine.fingerprint,
                        &machine.discovery_associations,
                        target,
                        kit,
                    ) {
                        panel = panel.child(el);
                    }
                } else if snapshot.discovery_standing == LocalDiscoveryStanding::DeniedOrDisabled {
                    panel = panel.child(muted_note(
                        "Local discovery is turned off or permission was denied.",
                        kit,
                    ));
                } else {
                    panel = panel.child(muted_note(
                        "No current local discovery announcements for this machine. Silence does not prove a separate network.",
                        kit,
                    ));
                }

                panel = panel.child(section_label("Outgoing pairings", kit));
                if machine.outgoing.is_empty() {
                    panel = panel.child(muted_note("No outgoing pairing to this machine.", kit));
                } else {
                    for out in &machine.outgoing {
                        let fp = out.fingerprint.clone();
                        let name = out.alias.clone();
                        let t = target.clone();
                        panel = panel.child(
                            Button::new(format!(
                                "This machine → {} · {} · {}",
                                out.alias,
                                out.connectivity.short_label(),
                                out.access.label()
                            ))
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::Outgoing {
                                    fingerprint: fp.clone(),
                                    alias: name.clone(),
                                };
                                mutate_target(w, &t, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key(inspector_outgoing_key(&out.fingerprint, &out.alias)),
                        );
                    }
                }

                panel = panel.child(section_label("Incoming pairings", kit));
                if machine.incoming.is_empty() {
                    panel = panel.child(muted_note("No incoming pairing from this machine.", kit));
                } else {
                    for inc in &machine.incoming {
                        let fp = inc.fingerprint.clone();
                        let pid = inc.peer_id.clone();
                        let t = target.clone();
                        panel = panel.child(
                            Button::new(format!(
                                "{} → This machine · {} · {}",
                                inc.name,
                                inc.connectivity.short_label(),
                                inc.access.label()
                            ))
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::Incoming {
                                    fingerprint: fp.clone(),
                                    peer_id: pid.clone(),
                                };
                                mutate_target(w, &t, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key(inspector_incoming_key(&inc.fingerprint, &inc.peer_id)),
                        );
                    }
                }
                if !machine.outgoing.is_empty() || !machine.incoming.is_empty() {
                    panel = panel.child(manage_sharing_button(kit));
                }
            }
        }
        MapSelection::Outgoing { fingerprint, alias } => {
            if let Some(out) = snapshot.outgoing(fingerprint, alias) {
                let fp = out.fingerprint.clone();
                let name = out.alias.clone();
                let t = target.clone();
                panel = panel
                    .child(inspector_heading(
                        &format!("This machine → {}", out.alias),
                        kit,
                    ))
                    .child(inspector_row("Direction", "Outgoing pairing", kit))
                    .child(inspector_row("Full identity", &out.fingerprint, kit))
                    .child(inspector_row(
                        "Connectivity",
                        &out.connectivity.detail_label(&out.alias),
                        kit,
                    ))
                    .child(inspector_row("Access", out.access.label(), kit));

                if out.is_selected_remote {
                    panel = panel.child(inspector_row("New sessions", "Begin here", kit));
                }

                if let Some(machine) = snapshot.machine(&out.fingerprint)
                    && !machine.discovery_associations.is_empty()
                {
                    panel = panel.child(section_label("Local discovery", kit));
                    for el in inspector_machine_discovery_associations(
                        &out.fingerprint,
                        &machine.discovery_associations,
                        target,
                        kit,
                    ) {
                        panel = panel.child(el);
                    }
                }

                if let Some(backup_kind) = out.aggregate_backup {
                    panel = panel.child(inspector_row(
                        "Aggregate backup",
                        &format!(
                            "{} · ownership unknown across connections",
                            backup_kind.label()
                        ),
                        kit,
                    ));
                }

                let evidence_stale =
                    snapshot.connectivity_stream_stale || snapshot.evidence.is_unavailable();
                panel = panel.child(section_label("Live connections", kit));
                if out.connections.is_empty() {
                    panel = panel.child(muted_note(
                        if evidence_stale {
                            "Live path evidence unavailable (stale)."
                        } else {
                            "No open connections on this pairing."
                        },
                        kit,
                    ));
                } else {
                    for conn in &out.connections {
                        let c_fp = out.fingerprint.clone();
                        let c_alias = out.alias.clone();
                        let c_id = conn.connection_id.clone();
                        let c_target = target.clone();
                        panel = panel.child(
                            Button::new(format!(
                                "{} · {}",
                                conn.connection_id,
                                connection_edge_label(conn, out.access.is_paused())
                            ))
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::Connection {
                                    fingerprint: c_fp.clone(),
                                    direction: ConnectionDirection::Outgoing,
                                    pairing_key: c_alias.clone(),
                                    connection_id: c_id.clone(),
                                };
                                mutate_target(w, &c_target, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key(inspector_connection_key(&conn.connection_id)),
                        );
                    }
                }
                for el in view_outgoing_diagnostics_sections(
                    out,
                    evidence_stale,
                    window.model.access_reading().ready,
                    target,
                    kit,
                ) {
                    panel = panel.child(el);
                }
                if let Some(el) = view_evidence_limitations_section(snapshot, map, kit) {
                    panel = panel.child(el);
                }
                if let Some(el) = view_revealed_network_details_panel(map, kit) {
                    panel = panel.child(el);
                }

                panel = panel
                    .child(
                        Button::new("Inspect machine identity")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::Machine {
                                    fingerprint: fp.clone(),
                                    alias: Some(name.clone()),
                                };
                                mutate_target(w, &t, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key("network-map-inspect-machine"),
                    )
                    .child(manage_sharing_button(kit));
            }
        }
        MapSelection::Incoming {
            fingerprint,
            peer_id,
        } => {
            if let Some(inc) = snapshot.incoming(fingerprint, peer_id) {
                let fp = inc.fingerprint.clone();
                let name = inc.name.clone();
                let t = target.clone();
                panel = panel
                    .child(inspector_heading(
                        &format!("{} → This machine", inc.name),
                        kit,
                    ))
                    .child(inspector_row("Direction", "Incoming pairing", kit))
                    .child(inspector_row("Full identity", &inc.fingerprint, kit))
                    .child(inspector_row(
                        "Connectivity",
                        &inc.connectivity.detail_label(&inc.name),
                        kit,
                    ))
                    .child(inspector_row("Access", inc.access.label(), kit));

                if inc.access.is_paused() && inc.connectivity.is_active() {
                    panel = panel.child(muted_note(
                        "Access is paused while a connection remains open; access and connectivity are tracked independently.",
                        kit,
                    ));
                }

                let evidence_stale =
                    snapshot.connectivity_stream_stale || snapshot.evidence.is_unavailable();
                panel = panel.child(section_label("Live connections", kit));
                if inc.connections.is_empty() {
                    panel = panel.child(muted_note(
                        if evidence_stale {
                            "Live path evidence unavailable (stale)."
                        } else {
                            "No open connections on this pairing."
                        },
                        kit,
                    ));
                } else {
                    for conn in &inc.connections {
                        let c_fp = inc.fingerprint.clone();
                        let c_pid = inc.peer_id.clone();
                        let c_id = conn.connection_id.clone();
                        let c_target = target.clone();
                        panel = panel.child(
                            Button::new(format!(
                                "{} · {}",
                                conn.connection_id,
                                connection_edge_label(conn, inc.access.is_paused())
                            ))
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::Connection {
                                    fingerprint: c_fp.clone(),
                                    direction: ConnectionDirection::Incoming,
                                    pairing_key: c_pid.clone(),
                                    connection_id: c_id.clone(),
                                };
                                mutate_target(w, &c_target, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key(inspector_connection_key(&conn.connection_id)),
                        );
                    }
                }

                if let Some(el) = view_evidence_limitations_section(snapshot, map, kit) {
                    panel = panel.child(el);
                }
                if let Some(el) = view_revealed_network_details_panel(map, kit) {
                    panel = panel.child(el);
                }

                panel = panel
                    .child(
                        Button::new("Inspect machine identity")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::Machine {
                                    fingerprint: fp.clone(),
                                    alias: Some(name.clone()),
                                };
                                mutate_target(w, &t, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key("network-map-inspect-machine"),
                    )
                    .child(manage_sharing_button(kit));
            }
        }
        MapSelection::DiscoveryGroup { group_id } => {
            if let Some(group) = snapshot.discovery_group(group_id) {
                panel = panel.child(inspector_heading(&group.display_label, kit));

                let editing = map
                    .group_rename
                    .as_ref()
                    .filter(|draft| draft.group_id == group.id);
                if let Some(draft) = editing {
                    let edit_target = target.clone();
                    let save_target = target.clone();
                    let save_gid = group.id.clone();
                    let cancel_target = target.clone();
                    let rename_field = text_input(&draft.input, kit.ty.small)
                        .key(MAP_GROUP_RENAME_INPUT_KEY)
                        .label("Local group label")
                        .placeholder("Enter a local label", c.text_faint)
                        .color(c.text_base)
                        .w_full()
                        .h(28.0)
                        .px(8.0)
                        .radius(kit.radius.md)
                        .fill(c.layer_01)
                        .border(1.0, c.border_focus)
                        .on_edit(move |w: &mut Window| {
                            &mut w
                                .network_map
                                .window_mut(&edit_target)
                                .expect("network map target exists during group rename")
                                .group_rename
                                .as_mut()
                                .expect("group rename draft exists during edit")
                                .input
                        });
                    panel = panel.child(
                        col().w_full().gap(6.0).child(rename_field).child(
                            row()
                                .w_full()
                                .gap(6.0)
                                .child(
                                    Button::new("Save label")
                                        .variant(ButtonVariant::Outline)
                                        .control_size(ControlSize::Small)
                                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                                            let value = w
                                                .network_map
                                                .window_mut(&save_target)
                                                .and_then(|m| m.group_rename.take())
                                                .map(|d| d.input.text.clone())
                                                .unwrap_or_default();
                                            w.set_network_map_group_label(save_gid.clone(), value);
                                            if matches!(save_target, MapTarget::Detached(_)) {
                                                tx.local_only();
                                            }
                                        })
                                        .build(kit)
                                        .key(MAP_GROUP_RENAME_SAVE_KEY),
                                )
                                .child(
                                    Button::new("Cancel")
                                        .variant(ButtonVariant::Ghost)
                                        .control_size(ControlSize::Small)
                                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                                            mutate_target(w, &cancel_target, tx, |m, _, _| {
                                                m.cancel_group_rename();
                                            });
                                        })
                                        .build(kit)
                                        .key(MAP_GROUP_RENAME_CANCEL_KEY),
                                ),
                        ),
                    );
                } else {
                    let rename_target = target.clone();
                    let group_for_rename = group.clone();
                    let mut actions = row().w_full().gap(6.0).child(
                        Button::new("Rename locally")
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                mutate_target(w, &rename_target, tx, |m, _, tx| {
                                    m.begin_group_rename(&group_for_rename);
                                    tx.focus(MAP_GROUP_RENAME_INPUT_KEY, false);
                                });
                            })
                            .build(kit)
                            .key(MAP_GROUP_RENAME_BTN_KEY),
                    );
                    if group.label_source == DiscoveryLabelSource::LocalLabel {
                        let reset_gid = group.id.clone();
                        let reset_target = target.clone();
                        actions = actions.child(
                            Button::new("Reset label")
                                .variant(ButtonVariant::Ghost)
                                .control_size(ControlSize::Small)
                                .on_press(move |w: &mut Window, tx: &mut Tx| {
                                    w.clear_network_map_group_label(&reset_gid);
                                    if matches!(reset_target, MapTarget::Detached(_)) {
                                        tx.local_only();
                                    }
                                })
                                .build(kit)
                                .key(MAP_GROUP_RENAME_RESET_KEY),
                        );
                    }
                    panel = panel.child(actions);
                }

                panel = panel
                    .child(inspector_row(
                        "Label source",
                        group.label_source.label(),
                        kit,
                    ))
                    .child(inspector_row("Observer", "This machine", kit));

                if let Some(inf) = &group.inference {
                    let shared_word = if inf.shared_announcement_count == 1 {
                        "1 matching current announcement (same rotating instance, address, and ports)"
                            .to_owned()
                    } else {
                        format!(
                            "{} matching current announcements (same rotating instance, address, and ports)",
                            inf.shared_announcement_count
                        )
                    };
                    let why_grouped = format!(
                        "{shared_word}; compatible physical Ethernet and Wi-Fi interfaces with matching on-link prefix; corroborated by {} (observed {}).",
                        inf.corroboration.label(),
                        format_elapsed_age(inf.corroboration_age_ms)
                    );
                    panel = panel
                        .child(inspector_row(
                            "Grouping",
                            "Inferred group (reversible pairwise correlation)",
                            kit,
                        ))
                        .child(inspector_row(
                            "Combined interfaces",
                            &group.redacted_interface_summary(),
                            kit,
                        ))
                        .child(muted_note(
                            "Interface names and indexes are hidden until revealed.",
                            kit,
                        ))
                        .child(inspector_row("Why grouped", &why_grouped, kit))
                        .child(inspector_row(
                            "Evidence age",
                            &format_elapsed_age(group.freshest_age_ms),
                            kit,
                        ))
                        .child(inspector_row(
                            "Uncertainty",
                            DISCOVERY_INFERRED_UNCERTAINTY_DETAIL,
                            kit,
                        ));
                } else {
                    let correlation_status = if !group.interface_kind.is_physical_lan()
                        && group.interface_kind != LocalDiscoveryInterfaceKind::Unknown
                    {
                        "Separate per interface (non-physical interfaces such as WSL, bridges, tunnels, or virtual adapters are never merged)"
                    } else {
                        match snapshot.discovery_correlation_support {
                            LocalDiscoveryPlatformSupport::Enabled => {
                                "Separate per interface (merging requires matching current announcements, compatible physical interfaces, and independent corroboration)"
                            }
                            LocalDiscoveryPlatformSupport::PendingHardwareVerification => {
                                "Separate per interface (Ethernet and Wi-Fi merging awaits corroborated hardware verification on this platform)"
                            }
                            LocalDiscoveryPlatformSupport::Unsupported => {
                                "Separate per interface (independent corroboration is unsupported on this platform)"
                            }
                        }
                    };

                    panel = panel
                        .child(inspector_row(
                            "Receiving interface",
                            &group.redacted_interface_summary(),
                            kit,
                        ))
                        .child(muted_note(
                            "Interface names and indexes are hidden until revealed.",
                            kit,
                        ))
                        .child(inspector_row(
                            "Evidence",
                            "Accepted current mDNS announcements for paired identities",
                            kit,
                        ))
                        .child(inspector_row(
                            "Evidence age",
                            &format_elapsed_age(group.freshest_age_ms),
                            kit,
                        ))
                        .child(inspector_row(
                            "Cross-interface correlation",
                            correlation_status,
                            kit,
                        ))
                        .child(inspector_row(
                            "Uncertainty",
                            DISCOVERY_UNCERTAINTY_DETAIL,
                            kit,
                        ));
                }

                if let Some(el) = view_revealed_network_details_panel(map, kit) {
                    panel = panel.child(el);
                }

                if group.has_duplicate_label {
                    panel = panel.child(muted_note(
                        "Another discovery group uses the same name. Names alone never merge groups.",
                        kit,
                    ));
                }

                panel = panel.child(section_label("Discovered machines", kit));
                for member in &group.members {
                    let fp = member.fingerprint.clone();
                    let name = member.primary_name.clone();
                    let t = target.clone();
                    let age = format_elapsed_age(member.age_ms);
                    let label = match &member.active_outgoing_path {
                        Some(path) => format!("{} · Observed {age} · {path}", member.primary_name),
                        None => format!("{} · Observed {age}", member.primary_name),
                    };
                    panel = panel.child(
                        Button::new(label)
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::Machine {
                                    fingerprint: fp.clone(),
                                    alias: Some(name.clone()),
                                };
                                mutate_target(w, &t, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key(inspector_group_member_key(&group.id, &member.fingerprint)),
                    );
                }
            }
        }
        MapSelection::Connection {
            fingerprint,
            direction,
            pairing_key,
            connection_id,
        } => {
            if let Some(conn) =
                snapshot.connection(fingerprint, *direction, pairing_key, connection_id)
            {
                let machine_name = snapshot
                    .machine(fingerprint)
                    .map(|m| m.primary_name.clone())
                    .unwrap_or_else(|| short_fingerprint(fingerprint));
                let heading = match direction {
                    ConnectionDirection::Outgoing => format!("This machine → {pairing_key}"),
                    ConnectionDirection::Incoming => format!("{machine_name} → This machine"),
                };
                let dir_label = match direction {
                    ConnectionDirection::Outgoing => "Outgoing connection",
                    ConnectionDirection::Incoming => "Incoming connection",
                };
                let access_label = match direction {
                    ConnectionDirection::Outgoing => snapshot
                        .outgoing(fingerprint, pairing_key)
                        .map(|o| o.access.label())
                        .unwrap_or("Access unknown"),
                    ConnectionDirection::Incoming => snapshot
                        .incoming(fingerprint, pairing_key)
                        .map(|i| i.access.label())
                        .unwrap_or("Access unknown"),
                };
                panel = panel
                    .child(inspector_heading(&heading, kit))
                    .child(inspector_row(
                        "Direction",
                        &format!("{dir_label} · Access: {access_label}"),
                        kit,
                    ))
                    .child(inspector_row("Connection ID", &conn.connection_id, kit))
                    .child(muted_note(
                        "Process-local opaque identity scoped to this directed pairing.",
                        kit,
                    ))
                    .child(inspector_row("Primary path", &conn.primary_label(), kit))
                    .child(inspector_row(
                        "Path instance",
                        conn.primary
                            .as_ref()
                            .map(|p| p.path_id.as_str())
                            .unwrap_or("Unavailable"),
                        kit,
                    ))
                    .child(
                        inspector_row(
                            "Last response",
                            &conn
                                .primary
                                .as_ref()
                                .and_then(|p| p.last_response_age_ms)
                                .map(format_elapsed_age)
                                .unwrap_or_else(|| "Not observed".to_owned()),
                            kit,
                        )
                        .key(MAP_CONNECTION_PRIMARY_AGE_KEY),
                    )
                    .child(
                        inspector_row(
                            "Latency",
                            &conn
                                .primary
                                .as_ref()
                                .map(|p| p.latency.label())
                                .unwrap_or_else(|| "Unavailable".to_owned()),
                            kit,
                        )
                        .key(MAP_CONNECTION_PRIMARY_LATENCY_KEY),
                    )
                    .child(inspector_row("Work", conn.work_state.detail_label(), kit));

                if let Some(primary) = &conn.primary
                    && let Some((local_leg, far_leg)) =
                        primary.relay_leg_labels(&conn.connection_id)
                {
                    panel = panel
                        .child(inspector_row(
                            &format!("Local relay leg ({})", conn.connection_id),
                            &local_leg,
                            kit,
                        ))
                        .child(inspector_row(
                            &format!("Far relay leg ({})", conn.connection_id),
                            &far_leg,
                            kit,
                        ));
                }

                if let Some(primary) = &conn.primary
                    && let Some(ts_match) = &primary.tailscale_match
                {
                    panel = panel.child(section_label("Tailscale", kit)).child(
                        inspector_row("Tailscale", ts_match.badge_label(), kit)
                            .key(MAP_CONNECTION_TAILSCALE_KEY),
                    );
                    if let Some(route_label) = ts_match.route_label() {
                        panel = panel.child(
                            inspector_row("Tailscale route", route_label, kit)
                                .key(MAP_CONNECTION_TAILSCALE_ROUTE_KEY),
                        );
                    }
                    panel = panel
                        .child(
                            inspector_row("Tailscale peer", ts_match.peer_status_label(), kit)
                                .key(MAP_CONNECTION_TAILSCALE_PEER_STATUS_KEY),
                        )
                        .child(
                            muted_note(&ts_match.inspector_summary(), kit)
                                .key(MAP_CONNECTION_TAILSCALE_DETAIL_KEY),
                        )
                        .child(
                            muted_note(&ts_match.peer_status_summary(), kit)
                                .key(MAP_CONNECTION_TAILSCALE_PEER_DETAIL_KEY),
                        );
                } else if let Some(detail) = snapshot.tailscale_status.detail_words() {
                    panel = panel
                        .child(section_label("Tailscale", kit))
                        .child(
                            inspector_row("Tailscale", snapshot.tailscale_status.label(), kit)
                                .key(MAP_CONNECTION_TAILSCALE_KEY),
                        )
                        .child(muted_note(detail, kit).key(MAP_CONNECTION_TAILSCALE_DETAIL_KEY));
                }

                if let Some(ReconciledConnection::Matched {
                    primary_account,
                    secondary_account,
                    agreement,
                    ..
                }) = snapshot.reconciled_match_for_local_connection(
                    *direction,
                    fingerprint,
                    &conn.connection_id,
                ) {
                    let mut rec_section = col()
                        .key("network-map-inspector-reconciliation")
                        .w_full()
                        .gap(4.0)
                        .child(section_label("Endpoint reconciliation", kit));
                    match agreement {
                        ReconciliationAgreement::ReportsDiffer => {
                            rec_section = rec_section
                                .child(inspector_row("Standing", REPORTS_DIFFER_LABEL, kit))
                                .child(muted_note(LOCAL_PRECEDENCE_NOTE, kit))
                                .child(inspector_row(
                                    &primary_account.attribution_label(),
                                    &primary_account.observation_summary(),
                                    kit,
                                ))
                                .child(inspector_row(
                                    &secondary_account.attribution_label(),
                                    &secondary_account.observation_summary(),
                                    kit,
                                ));
                        }
                        ReconciliationAgreement::Agreed => {
                            rec_section = rec_section
                                .child(inspector_row("Standing", REPORTS_AGREE_LABEL, kit))
                                .child(inspector_row(
                                    &secondary_account.attribution_label(),
                                    &secondary_account.observation_summary(),
                                    kit,
                                ));
                        }
                    }
                    panel = panel.child(rec_section);
                } else if let Some(own_fp) = snapshot.this_machine.fingerprint.as_deref() {
                    let (src_fp, dst_fp) = match direction {
                        ConnectionDirection::Outgoing => (own_fp, fingerprint.as_str()),
                        ConnectionDirection::Incoming => (fingerprint.as_str(), own_fp),
                    };
                    if snapshot
                        .reconciled_pairing(src_fp, dst_fp)
                        .is_some_and(|p| p.exact_connection_count.is_none())
                    {
                        panel = panel.child(muted_note(UNMATCHED_ACCOUNTS_NOTE, kit));
                    }
                }

                panel = panel.child(section_label("Validated backups", kit));
                if !conn.backups.is_empty() {
                    for backup in &conn.backups {
                        let age = backup
                            .last_validation_age_ms
                            .map(|ms| format!("Validated {}", format_elapsed_age(ms)))
                            .unwrap_or_else(|| backup.state.label().to_owned());
                        let row_label = if backup.is_ready() {
                            format!("Backup ready ({})", backup.path_id)
                        } else {
                            format!("Backup ({})", backup.path_id)
                        };
                        let summary =
                            format!("{} · {} · {}", backup.label(), backup.state.label(), age);
                        panel = panel
                            .child(
                                inspector_row(&row_label, &summary, kit)
                                    .key(connection_backup_key(&backup.path_id)),
                            )
                            .child(
                                inspector_row("Backup latency", &backup.latency.label(), kit)
                                    .key(connection_backup_latency_key(&backup.path_id)),
                            );
                        if let Some((local_leg, far_leg)) =
                            backup.relay_leg_labels(&conn.connection_id)
                        {
                            panel = panel
                                .child(inspector_row(
                                    &format!("Backup local leg ({})", conn.connection_id),
                                    &local_leg,
                                    kit,
                                ))
                                .child(inspector_row(
                                    &format!("Backup far leg ({})", conn.connection_id),
                                    &far_leg,
                                    kit,
                                ));
                        }
                    }
                } else if conn.has_complete_no_backup() {
                    panel = panel.child(inspector_row("Backup", "No backup", kit));
                } else {
                    panel = panel.child(inspector_row(
                        "Backup",
                        "Backup unknown · Backup evidence unavailable on this connection",
                        kit,
                    ));
                }

                let perf_open = map.performance_details_open;
                let perf_t = target.clone();
                panel = panel
                    .child(section_label("Performance details", kit))
                    .child(
                        Button::new(if perf_open {
                            "Hide performance details"
                        } else {
                            "Show performance details"
                        })
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                            mutate_target(w, &perf_t, tx, |m, _, _| {
                                m.performance_details_open = !m.performance_details_open;
                            });
                        })
                        .build(kit)
                        .key(MAP_CONNECTION_PERF_TOGGLE_KEY),
                    );
                if perf_open {
                    let traffic_label = snapshot.traffic_rate(&conn.connection_id).label();
                    let loss_label = conn
                        .primary
                        .as_ref()
                        .map(|p| p.loss.label())
                        .unwrap_or_else(|| "Unavailable".to_owned());
                    panel = panel
                        .child(
                            inspector_row("Local traffic", &traffic_label, kit)
                                .key(MAP_CONNECTION_TRAFFIC_KEY),
                        )
                        .child(
                            inspector_row("Estimated packet loss", &loss_label, kit)
                                .key(MAP_CONNECTION_LOSS_KEY),
                        )
                        .child(muted_note(
                            "Local transport byte rates over actual elapsed time; control packets may contribute. Estimated loss uses a rolling 30 s sending QUIC window with at least 100 eligible non-probe packets.",
                            kit,
                        ));
                }

                panel = panel.child(section_label("Active subscriptions", kit));
                if conn.subscriptions.is_empty() {
                    panel = panel.child(muted_note(
                        "No active subscriptions bound to this connection.",
                        kit,
                    ));
                } else {
                    for sub in &conn.subscriptions {
                        panel = panel.child(inspector_row(&sub.subscription_id, &sub.label(), kit));
                    }
                }

                if !conn.missing_evidence.is_empty() {
                    panel = panel.child(section_label("Missing evidence", kit));
                    for item in &conn.missing_evidence {
                        panel = panel.child(muted_note(item.label(), kit));
                    }
                }

                panel = panel.child(view_recent_changes_section(
                    snapshot,
                    map,
                    target,
                    fingerprint,
                    *direction,
                    pairing_key,
                    &conn.connection_id,
                    kit,
                ));

                if *direction == ConnectionDirection::Outgoing
                    && let Some(out) = snapshot.outgoing(fingerprint, pairing_key)
                {
                    let evidence_stale =
                        snapshot.connectivity_stream_stale || snapshot.evidence.is_unavailable();
                    for el in view_outgoing_diagnostics_sections(
                        out,
                        evidence_stale,
                        window.model.access_reading().ready,
                        target,
                        kit,
                    ) {
                        panel = panel.child(el);
                    }
                }
                if let Some(el) = view_evidence_limitations_section(snapshot, map, kit) {
                    panel = panel.child(el);
                }
                if let Some(el) = view_revealed_network_details_panel(map, kit) {
                    panel = panel.child(el);
                }

                let back_fp = fingerprint.clone();
                let back_key = pairing_key.clone();
                let back_dir = *direction;
                let t = target.clone();
                panel = panel.child(
                    Button::new("Inspect pairing")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                            let sel = match back_dir {
                                ConnectionDirection::Outgoing => MapSelection::Outgoing {
                                    fingerprint: back_fp.clone(),
                                    alias: back_key.clone(),
                                },
                                ConnectionDirection::Incoming => MapSelection::Incoming {
                                    fingerprint: back_fp.clone(),
                                    peer_id: back_key.clone(),
                                },
                            };
                            mutate_target(w, &t, tx, |m, snap, _| {
                                m.select(sel, snap);
                            });
                        })
                        .build(kit)
                        .key("network-map-inspect-parent-pairing"),
                );
            } else if let Some(ended) = map
                .ended_connection
                .as_ref()
                .filter(|e| e.record.connection_id == *connection_id)
            {
                let machine_name = snapshot
                    .machine(fingerprint)
                    .map(|m| m.primary_name.clone())
                    .unwrap_or_else(|| short_fingerprint(fingerprint));
                let heading = match direction {
                    ConnectionDirection::Outgoing => format!("This machine → {pairing_key}"),
                    ConnectionDirection::Incoming => format!("{machine_name} → This machine"),
                };
                let dir_label = match direction {
                    ConnectionDirection::Outgoing => "Outgoing connection",
                    ConnectionDirection::Incoming => "Incoming connection",
                };
                panel = panel
                    .child(inspector_heading(&heading, kit))
                    .child(
                        text("Connection ended")
                            .key("network-map-connection-ended-status")
                            .font(kit.ty.small_medium)
                            .color(tone_ink(kit, PortTone::Warning)),
                    )
                    .child(inspector_row(
                        "Connection ID",
                        &ended.record.connection_id,
                        kit,
                    ))
                    .child(inspector_row("Direction", dir_label, kit))
                    .child(inspector_row(
                        "Last primary path",
                        &ended.record.primary_label(),
                        kit,
                    ))
                    .child(inspector_row(
                        "Last path instance",
                        ended
                            .record
                            .primary
                            .as_ref()
                            .map(|p| p.path_id.as_str())
                            .unwrap_or("Unavailable"),
                        kit,
                    ))
                    .child(muted_note(
                        "This connection has ended. Any replacement connection is tracked separately with its own identity.",
                        kit,
                    ));

                // Surface a direct "Inspect replacement" action in the ended summary
                // whenever history records a known replacement that is currently live (#1253).
                let known_replacement = snapshot
                    .connection_history(
                        fingerprint,
                        *direction,
                        pairing_key,
                        &ended.record.connection_id,
                    )
                    .into_iter()
                    .rev()
                    .find_map(|event| event.replacement_connection_id)
                    .filter(|rep_id| {
                        snapshot
                            .connection(fingerprint, *direction, pairing_key, rep_id)
                            .is_some()
                    });
                if let Some(rep_id) = known_replacement {
                    let r_fp = fingerprint.clone();
                    let r_key = pairing_key.clone();
                    let r_dir = *direction;
                    let r_target = target.clone();
                    panel = panel.child(
                        Button::new("Inspect replacement")
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::Connection {
                                    fingerprint: r_fp.clone(),
                                    direction: r_dir,
                                    pairing_key: r_key.clone(),
                                    connection_id: rep_id.clone(),
                                };
                                mutate_target(w, &r_target, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key(MAP_ENDED_INSPECT_REPLACEMENT_KEY),
                    );
                }

                let live_on_pairing: Vec<(&LiveConnectionRecord, bool)> = match direction {
                    ConnectionDirection::Outgoing => snapshot
                        .outgoing(fingerprint, pairing_key)
                        .map(|o| {
                            o.connections
                                .iter()
                                .map(|c| (c, o.access.is_paused()))
                                .collect()
                        })
                        .unwrap_or_default(),
                    ConnectionDirection::Incoming => snapshot
                        .incoming(fingerprint, pairing_key)
                        .map(|i| {
                            i.connections
                                .iter()
                                .map(|c| (c, i.access.is_paused()))
                                .collect()
                        })
                        .unwrap_or_default(),
                };
                if !live_on_pairing.is_empty() {
                    panel =
                        panel.child(section_label("Other live connections on this pairing", kit));
                    for (other, paused) in live_on_pairing {
                        let o_fp = fingerprint.clone();
                        let o_key = pairing_key.clone();
                        let o_dir = *direction;
                        let o_id = other.connection_id.clone();
                        let o_target = target.clone();
                        panel = panel.child(
                            Button::new(format!(
                                "{} · {}",
                                other.connection_id,
                                connection_edge_label(other, paused)
                            ))
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::Connection {
                                    fingerprint: o_fp.clone(),
                                    direction: o_dir,
                                    pairing_key: o_key.clone(),
                                    connection_id: o_id.clone(),
                                };
                                mutate_target(w, &o_target, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key(inspector_connection_key(&other.connection_id)),
                        );
                    }
                }

                panel = panel.child(view_recent_changes_section(
                    snapshot,
                    map,
                    target,
                    fingerprint,
                    *direction,
                    pairing_key,
                    &ended.record.connection_id,
                    kit,
                ));

                if *direction == ConnectionDirection::Outgoing
                    && let Some(out) = snapshot.outgoing(fingerprint, pairing_key)
                {
                    let evidence_stale =
                        snapshot.connectivity_stream_stale || snapshot.evidence.is_unavailable();
                    for el in view_outgoing_diagnostics_sections(
                        out,
                        evidence_stale,
                        window.model.access_reading().ready,
                        target,
                        kit,
                    ) {
                        panel = panel.child(el);
                    }
                }
                if let Some(el) = view_evidence_limitations_section(snapshot, map, kit) {
                    panel = panel.child(el);
                }
                if let Some(el) = view_revealed_network_details_panel(map, kit) {
                    panel = panel.child(el);
                }

                let back_fp = fingerprint.clone();
                let back_key = pairing_key.clone();
                let back_dir = *direction;
                let t = target.clone();
                panel = panel.child(
                    Button::new("Inspect pairing")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                            let sel = match back_dir {
                                ConnectionDirection::Outgoing => MapSelection::Outgoing {
                                    fingerprint: back_fp.clone(),
                                    alias: back_key.clone(),
                                },
                                ConnectionDirection::Incoming => MapSelection::Incoming {
                                    fingerprint: back_fp.clone(),
                                    peer_id: back_key.clone(),
                                },
                            };
                            mutate_target(w, &t, tx, |m, snap, _| {
                                m.select(sel, snap);
                            });
                        })
                        .build(kit)
                        .key("network-map-inspect-parent-pairing"),
                );
            }
        }
        MapSelection::DiscoveredMachine { fingerprint } => {
            if let Some(discovered) = snapshot.discovered_machine(fingerprint) {
                panel = panel
                    .child(inspector_heading(&discovered.primary_name, kit))
                    .child(inspector_row("Standing", DISCOVERED_MACHINE_BADGE, kit))
                    .child(inspector_row("Identity", &discovered.fingerprint, kit))
                    .child(inspector_row(
                        "Reported by",
                        &discovered.reporters.join(", "),
                        kit,
                    ))
                    .child(muted_note(DISCOVERED_NO_ACCESS_NOTE, kit));

                if discovered.attributed_names.len() > 1 {
                    panel = panel.child(section_label("Attributed names", kit));
                    for (reporter, name) in &discovered.attributed_names {
                        panel = panel.child(inspector_row(reporter, name, kit));
                    }
                }

                panel = panel.child(section_label("Reported relationships", kit));
                for rel in &discovered.relationships {
                    let r_fp = rel.reporter_fingerprint.clone();
                    let r_dir = rel.direction;
                    let p_fp = rel.peer_fingerprint.clone();
                    let t = target.clone();
                    let label = format!(
                        "{} · {} · {}",
                        disclosed_direction_label(
                            rel.direction,
                            &rel.reporter_name,
                            &rel.peer_name
                        ),
                        disclosed_connectivity_label(rel.connectivity),
                        reported_by_label(&rel.reporter_name),
                    );
                    panel = panel.child(
                        Button::new(label)
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |w: &mut Window, tx: &mut Tx| {
                                let sel = MapSelection::ReportedRelationship {
                                    reporter_fingerprint: r_fp.clone(),
                                    direction: r_dir,
                                    peer_fingerprint: p_fp.clone(),
                                };
                                mutate_target(w, &t, tx, |m, snap, _| {
                                    m.select(sel, snap);
                                });
                            })
                            .build(kit)
                            .key(inspector_reported_relationship_key(
                                &rel.reporter_fingerprint,
                                rel.direction,
                                &rel.peer_fingerprint,
                            )),
                    );
                }
            }
        }
        MapSelection::ReportedRelationship {
            reporter_fingerprint,
            direction,
            peer_fingerprint,
        } => {
            if let Some(rel) =
                snapshot.reported_relationship(reporter_fingerprint, *direction, peer_fingerprint)
            {
                let heading =
                    disclosed_direction_label(rel.direction, &rel.reporter_name, &rel.peer_name);
                panel = panel
                    .child(inspector_heading(&heading, kit))
                    .child(inspector_row(
                        "Source",
                        &reported_by_label(&rel.reporter_name),
                        kit,
                    ))
                    .child(inspector_row(
                        "Reporter identity",
                        &rel.reporter_fingerprint,
                        kit,
                    ))
                    .child(inspector_row(
                        "Connectivity",
                        if rel.stale {
                            "Stale"
                        } else {
                            disclosed_connectivity_label(rel.connectivity)
                        },
                        kit,
                    ))
                    .child(inspector_row("Peer name", &rel.peer_name, kit))
                    .child(inspector_row("Peer identity", &rel.peer_fingerprint, kit));

                if rel.delayed {
                    panel = panel.child(inspector_row("Updates", "Delayed", kit));
                }
                if rel.stale {
                    panel = panel.child(muted_note(REMOTE_STALE_NOTE, kit));
                }
                if let Some((canon_src, canon_dst)) =
                    NetworkMapSnapshot::canonical_directed_endpoints(
                        &rel.reporter_fingerprint,
                        rel.direction,
                        &rel.peer_fingerprint,
                    )
                    && snapshot
                        .reconciled_pairing(canon_src, canon_dst)
                        .is_some_and(|p| p.exact_connection_count.is_none())
                {
                    panel = panel.child(muted_note(UNMATCHED_ACCOUNTS_NOTE, kit));
                }
                if !rel.stale && !rel.connections.is_empty() {
                    panel = panel.child(section_label("Live connections", kit));
                    for conn in &rel.connections {
                        let r_fp = rel.reporter_fingerprint.clone();
                        let r_dir = rel.direction;
                        let p_fp = rel.peer_fingerprint.clone();
                        let c_id = conn.connection_id.clone();
                        let t = target.clone();
                        let differs = snapshot
                            .reconciled_match_for_reported_connection(
                                &rel.reporter_fingerprint,
                                rel.direction,
                                &rel.peer_fingerprint,
                                &conn.connection_id,
                            )
                            .is_some_and(ReconciledConnection::reports_differ);
                        let mut label = format!(
                            "{} · {} · {} · {}",
                            conn.connection_id,
                            conn.state.label(),
                            conn.primary_label(),
                            conn.backup_summary_label(),
                        );
                        if differs {
                            label.push_str(&format!(" · {REPORTS_DIFFER_LABEL}"));
                        }
                        panel = panel.child(
                            Button::new(label)
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Small)
                                .on_press(move |w: &mut Window, tx: &mut Tx| {
                                    let sel = MapSelection::ReportedConnection {
                                        reporter_fingerprint: r_fp.clone(),
                                        direction: r_dir,
                                        peer_fingerprint: p_fp.clone(),
                                        connection_id: c_id.clone(),
                                    };
                                    mutate_target(w, &t, tx, |m, snap, _| {
                                        m.select(sel, snap);
                                    });
                                })
                                .build(kit)
                                .key(format!(
                                    "network-map-inspector-remote-conn-{}-{}",
                                    rel.edge_id(),
                                    conn.connection_id
                                )),
                        );
                    }
                }

                panel = panel.child(view_remote_recent_changes_section(
                    map,
                    target,
                    &rel.recent_changes,
                    rel.history_gap,
                    kit,
                ));

                panel = panel.child(muted_note(PARTIAL_COVERAGE_NOTE, kit));

                if rel.peer_is_discovered {
                    panel = panel.child(muted_note(DISCOVERED_NO_ACCESS_NOTE, kit));
                }
            }
        }
        MapSelection::ReportedConnection {
            reporter_fingerprint,
            direction,
            peer_fingerprint,
            connection_id,
        } => {
            if let Some((rel, conn)) = snapshot.reported_connection(
                reporter_fingerprint,
                *direction,
                peer_fingerprint,
                connection_id,
            ) {
                let heading = format!(
                    "{} · {}",
                    disclosed_direction_label(rel.direction, &rel.reporter_name, &rel.peer_name),
                    conn.connection_id
                );
                let primary_latency =
                    disclosed_latency_label(conn.primary.as_ref().and_then(|p| p.latency.as_ref()));
                panel = panel
                    .child(inspector_heading(&heading, kit))
                    .child(inspector_row(
                        "Source",
                        &reported_by_label(&rel.reporter_name),
                        kit,
                    ))
                    .child(inspector_row("Connection", &conn.connection_id, kit))
                    .child(inspector_row("State", conn.state.label(), kit))
                    .child(inspector_row("Primary path", &conn.primary_label(), kit))
                    .child(
                        inspector_row("Latency", &primary_latency, kit)
                            .key("network-map-inspector-remote-latency"),
                    )
                    .child(inspector_row("Backups", &conn.backup_summary_label(), kit));

                if !conn.backups.is_empty() {
                    panel = panel.child(section_label("Backup paths", kit));
                    for backup in &conn.backups {
                        let backup_value = format!(
                            "{} · Latency {}",
                            backup.label(),
                            disclosed_latency_label(backup.latency.as_ref())
                        );
                        panel =
                            panel.child(inspector_row(backup.state.label(), &backup_value, kit));
                    }
                }

                if let Some(ReconciledConnection::Matched {
                    primary_account,
                    secondary_account,
                    agreement,
                    ..
                }) = snapshot.reconciled_match_for_reported_connection(
                    reporter_fingerprint,
                    *direction,
                    peer_fingerprint,
                    connection_id,
                ) {
                    let mut rec_section = col()
                        .key("network-map-inspector-reconciliation")
                        .w_full()
                        .gap(4.0)
                        .child(section_label("Endpoint reconciliation", kit));
                    let standing = match agreement {
                        ReconciliationAgreement::ReportsDiffer => REPORTS_DIFFER_LABEL,
                        ReconciliationAgreement::Agreed => REPORTS_AGREE_LABEL,
                    };
                    rec_section = rec_section
                        .child(inspector_row("Standing", standing, kit))
                        .child(inspector_row(
                            &primary_account.attribution_label(),
                            &primary_account.observation_summary(),
                            kit,
                        ))
                        .child(inspector_row(
                            &secondary_account.attribution_label(),
                            &secondary_account.observation_summary(),
                            kit,
                        ));
                    panel = panel.child(rec_section);
                }

                panel = panel.child(muted_note(REMOTE_LATENCY_LOCAL_ONLY_NOTE, kit));

                let conn_history: Vec<DisclosedHistoryEvent> = rel
                    .connection_history(connection_id)
                    .into_iter()
                    .cloned()
                    .collect();
                panel = panel.child(view_remote_recent_changes_section(
                    map,
                    target,
                    &conn_history,
                    rel.history_gap,
                    kit,
                ));

                match map.remote_detail_state.as_deref() {
                    None | Some(RemoteConnectionDetailState::Hidden) => {}
                    Some(RemoteConnectionDetailState::Loading { selection, .. })
                        if *selection == map.selection =>
                    {
                        panel = panel.child(
                            col()
                                .key(MAP_REMOTE_DETAILS_STATUS_KEY)
                                .w_full()
                                .min_w(0.0)
                                .pt(4.0)
                                .child(muted_note("Loading remote network details…", kit)),
                        );
                    }
                    Some(RemoteConnectionDetailState::Unavailable { selection, status })
                        if *selection == map.selection =>
                    {
                        let note = remote_detail_status_note(*status, &rel.reporter_name);
                        panel = panel.child(
                            col()
                                .key(MAP_REMOTE_DETAILS_STATUS_KEY)
                                .w_full()
                                .min_w(0.0)
                                .pt(4.0)
                                .child(muted_note(&note, kit)),
                        );
                    }
                    Some(RemoteConnectionDetailState::Revealed { selection, detail })
                        if *selection == map.selection =>
                    {
                        panel = panel.child(view_revealed_remote_connection_details(detail, kit));
                    }
                    _ => {}
                }

                let r_fp = rel.reporter_fingerprint.clone();
                let r_dir = rel.direction;
                let p_fp = rel.peer_fingerprint.clone();
                let t = target.clone();
                panel = panel.child(
                    Button::new("Inspect reported relationship")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                            let sel = MapSelection::ReportedRelationship {
                                reporter_fingerprint: r_fp.clone(),
                                direction: r_dir,
                                peer_fingerprint: p_fp.clone(),
                            };
                            mutate_target(w, &t, tx, |m, snap, _| {
                                m.select(sel, snap);
                            });
                        })
                        .build(kit)
                        .key("network-map-inspect-parent-reported-relationship"),
                );

                panel = panel.child(muted_note(PARTIAL_COVERAGE_NOTE, kit));
                if rel.peer_is_discovered {
                    panel = panel.child(muted_note(DISCOVERED_NO_ACCESS_NOTE, kit));
                }
            }
        }
    }

    let mut container = col()
        .key(MAP_INSPECTOR_KEY)
        .role("region")
        .label("Network map inspector")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(c.bg_base)
        .child(panel);

    if matches!(
        map.selection,
        MapSelection::Outgoing { .. }
            | MapSelection::Incoming { .. }
            | MapSelection::Connection { .. }
            | MapSelection::DiscoveryGroup { .. }
            | MapSelection::ReportedRelationship { .. }
            | MapSelection::ReportedConnection { .. }
    ) {
        container = container.child(view_inspector_diagnostics_footer(map, target, kit));
    }

    container
}

fn stale_stream_banner(kit: &Kit) -> El {
    let c = &kit.c;
    row()
        .key(MAP_STALE_NOTICE_KEY)
        .role("status")
        .live_region(LiveRegion::Polite)
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .fill(c.layer_01)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text(
                "Temporarily stale — live connection observations paused while waiting for a fresh snapshot. Saved pairings remain visible.",
            )
            .font(kit.ty.small)
            .color(theme::role(kit, StatusRole::Warning))
            .wrap(),
        )
}

#[allow(clippy::too_many_arguments)]
fn view_recent_changes_section(
    snapshot: &NetworkMapSnapshot,
    map: &NetworkMapWindow,
    target: &MapTarget,
    fingerprint: &str,
    direction: ConnectionDirection,
    pairing_key: &str,
    connection_id: &str,
    kit: &Kit,
) -> El {
    let timeline = snapshot.connection_history(fingerprint, direction, pairing_key, connection_id);
    let expanded = map.recent_changes_expanded;
    let chevron = if expanded { "▾" } else { "▸" };
    let toggle_label = if timeline.is_empty() {
        format!("{chevron} Recent changes")
    } else {
        format!("{chevron} Recent changes ({})", timeline.len())
    };
    let toggle_target = target.clone();
    let mut section = col().w_full().min_w(0.0).gap(6.0).pt(4.0).child(
        Button::new(toggle_label)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |w: &mut Window, tx: &mut Tx| {
                mutate_target(w, &toggle_target, tx, |m, _, _| {
                    m.toggle_recent_changes();
                });
            })
            .build(kit)
            .key(MAP_RECENT_CHANGES_TOGGLE_KEY),
    );

    if !expanded {
        return section;
    }

    if timeline.is_empty() {
        section = section.child(muted_note(
            shaman_protocol::EMPTY_CONNECTIVITY_HISTORY_MESSAGE,
            kit,
        ));
        return section;
    }

    let mut list = col()
        .key(MAP_RECENT_CHANGES_LIST_KEY)
        .w_full()
        .min_w(0.0)
        .gap(4.0);
    let mut selected_event = None;
    for event in &timeline {
        let is_selected = map.selected_history_sequence == Some(event.sequence);
        if is_selected {
            selected_event = Some(event);
        }
        let seq = event.sequence;
        let row_target = target.clone();
        let variant = if is_selected {
            ButtonVariant::Outline
        } else {
            ButtonVariant::Ghost
        };
        list = list.child(
            Button::new(event.summary.clone())
                .variant(variant)
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    mutate_target(w, &row_target, tx, |m, _, _| {
                        m.select_history_event(seq);
                    });
                })
                .build(kit)
                .key(inspector_history_event_key(event.sequence)),
        );
    }
    section = section.child(list);

    if let Some(event) = selected_event {
        let mut detail = col()
            .key(MAP_HISTORY_DETAIL_KEY)
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .px(8.0)
            .py(8.0)
            .fill(kit.c.bg_base)
            .border(1.0, kit.c.border_muted)
            .radius(kit.radius.md)
            .child(
                text(format!("{} · {}", event.title, event.age))
                    .font(kit.ty.small_medium)
                    .color(kit.c.text_base)
                    .wrap(),
            )
            .child(
                text(event.explanation.clone())
                    .font(kit.ty.small)
                    .color(kit.c.text_base)
                    .wrap(),
            )
            .child(muted_note(
                "Graph continues showing live connectivity.",
                kit,
            ));

        if let Some(rep_id) = &event.replacement_connection_id
            && snapshot
                .connection(fingerprint, direction, pairing_key, rep_id)
                .is_some()
        {
            let r_fp = fingerprint.to_owned();
            let r_key = pairing_key.to_owned();
            let r_id = rep_id.clone();
            let r_target = target.clone();
            detail = detail.child(
                Button::new("Inspect replacement")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        let sel = MapSelection::Connection {
                            fingerprint: r_fp.clone(),
                            direction,
                            pairing_key: r_key.clone(),
                            connection_id: r_id.clone(),
                        };
                        mutate_target(w, &r_target, tx, |m, snap, _| {
                            m.select(sel, snap);
                        });
                    })
                    .build(kit)
                    .key(inspector_history_replacement_key(rep_id)),
            );
        }

        section = section.child(detail);
    }

    section
}

fn view_outgoing_diagnostics_sections(
    out: &OutgoingPairing,
    evidence_stale: bool,
    ready: bool,
    target: &MapTarget,
    kit: &Kit,
) -> Vec<El> {
    let mut sections = Vec::new();

    // 1. Offered ways (strictly separate from live paths; technical details hidden by default).
    let offered_summary = OfferedWayCategory::redacted_summary(&out.way_categories);
    let mut offered_col = col()
        .w_full()
        .gap(4.0)
        .key(MAP_OFFERED_WAYS_KEY)
        .child(section_label("Offered ways (not live paths)", kit))
        .child(inspector_row("Offered ways", &offered_summary, kit));
    if !out.saved_ways.is_empty() {
        offered_col = offered_col.child(muted_note(
            "Addresses and technical hostnames are hidden until revealed.",
            kit,
        ));
    }
    sections.push(offered_col);

    // 2. Attempts currently in progress (strictly separate from offered ways and live paths).
    let mut attempts_col = col()
        .w_full()
        .gap(4.0)
        .key(MAP_ATTEMPTS_KEY)
        .child(section_label("Attempts", kit));
    if out.attempts.is_empty() {
        attempts_col = attempts_col.child(muted_note(
            if evidence_stale {
                "Attempts unknown (evidence stale)."
            } else {
                "No attempts in progress."
            },
            kit,
        ));
    } else {
        for attempt in &out.attempts {
            attempts_col = attempts_col.child(inspector_row("In progress", &attempt.label, kit));
        }
    }
    sections.push(attempts_col);

    // 3. Explicit bounded connectivity check (outgoing pairings only; never becomes a live path).
    let check_alias = out.alias.clone();
    let check_target = target.clone();
    let check_btn = Button::new(if out.check_standing.is_checking() {
        "Checking connectivity…"
    } else {
        CHECK_CONNECTIVITY_LABEL
    })
    .variant(ButtonVariant::Outline)
    .control_size(ControlSize::Small)
    .disabled(!ready || out.check_standing.is_checking())
    .on_press(move |w: &mut Window, tx: &mut Tx| {
        w.check_remote_connectivity(&check_alias);
        if matches!(check_target, MapTarget::Detached(_)) {
            tx.local_only();
        }
    })
    .build(kit)
    .key(MAP_CHECK_CONNECTIVITY_KEY);

    let check_col = col()
        .w_full()
        .gap(4.0)
        .key(MAP_EXPLICIT_CHECK_KEY)
        .child(section_label("Explicit check", kit))
        .child(inspector_row(
            "Check status",
            &out.check_standing.label(),
            kit,
        ))
        .child(check_btn);
    sections.push(check_col);

    // 4. Recovery & fallback evidence (separate from live paths).
    let mut recovery_col = col()
        .w_full()
        .gap(4.0)
        .key(MAP_RECOVERY_KEY)
        .child(section_label("Recovery", kit));
    if let Some(note) = &out.diagnostic_note {
        recovery_col = recovery_col.child(inspector_row("Status", note, kit));
    } else {
        recovery_col = recovery_col.child(muted_note(
            if evidence_stale {
                "Recovery status unknown (evidence stale)."
            } else {
                "No active recovery issues."
            },
            kit,
        ));
    }
    sections.push(recovery_col);

    sections
}

fn view_evidence_limitations_section(
    snapshot: &NetworkMapSnapshot,
    map: &NetworkMapWindow,
    kit: &Kit,
) -> Option<El> {
    let limitations =
        snapshot.evidence_limitations_for(&map.selection, map.ended_connection.as_deref());
    if limitations.is_empty() {
        return None;
    }
    let mut col_el = col()
        .w_full()
        .gap(4.0)
        .key(MAP_EVIDENCE_LIMITATIONS_KEY)
        .child(section_label("Evidence limitations", kit));
    for note in limitations {
        col_el = col_el.child(muted_note(&note, kit));
    }
    Some(col_el)
}

fn view_revealed_network_details_panel(map: &NetworkMapWindow, kit: &Kit) -> Option<El> {
    let details = map.revealed_details.as_ref()?;
    let mut revealed_panel = col()
        .w_full()
        .gap(4.0)
        .key(MAP_NETWORK_DETAILS_PANEL_KEY)
        .child(section_label("Network details", kit))
        .child(muted_note(
            "Permitted technical details (hidden and released automatically when leaving inspection).",
            kit,
        ));
    if details.ways.is_empty() && details.interfaces.is_empty() {
        revealed_panel = revealed_panel.child(muted_note(
            "No permitted addresses, hostnames, or interfaces recorded for this inspection.",
            kit,
        ));
    } else {
        for way in &details.ways {
            revealed_panel = revealed_panel.child(inspector_row(way.kind, &way.address, kit));
        }
        for iface in &details.interfaces {
            let mut value = match iface.interface_index {
                Some(idx) => format!("{} (index {idx})", iface.interface_name),
                None => iface.interface_name.clone(),
            };
            if let Some(extra) = &iface.detail {
                value.push_str(&format!(" · {extra}"));
            }
            revealed_panel = revealed_panel.child(inspector_row(
                &format!("Interface ({})", iface.group_label),
                &value,
                kit,
            ));
        }
    }
    Some(revealed_panel)
}

fn view_remote_recent_changes_section(
    map: &NetworkMapWindow,
    target: &MapTarget,
    events: &[DisclosedHistoryEvent],
    history_gap: bool,
    kit: &Kit,
) -> El {
    let expanded = map.recent_changes_expanded;
    let chevron = if expanded { "▾" } else { "▸" };
    let toggle_label = if events.is_empty() {
        format!("{chevron} Recent changes")
    } else {
        format!("{chevron} Recent changes ({})", events.len())
    };
    let toggle_target = target.clone();
    let mut section = col().w_full().min_w(0.0).gap(6.0).pt(4.0).child(
        Button::new(toggle_label)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |w: &mut Window, tx: &mut Tx| {
                mutate_target(w, &toggle_target, tx, |m, _, _| {
                    m.toggle_recent_changes();
                });
            })
            .build(kit)
            .key(MAP_RECENT_CHANGES_TOGGLE_KEY),
    );

    if !expanded {
        return section;
    }

    if history_gap {
        section = section.child(
            text(REMOTE_HISTORY_GAP_NOTE)
                .key("network-map-remote-history-gap")
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }

    if events.is_empty() {
        section = section.child(muted_note(REMOTE_EMPTY_HISTORY_NOTE, kit));
        return section;
    }

    let mut list = col()
        .key(MAP_RECENT_CHANGES_LIST_KEY)
        .w_full()
        .min_w(0.0)
        .gap(4.0);
    let mut selected_event: Option<&DisclosedHistoryEvent> = None;
    for ev in events {
        let is_selected =
            map.selected_remote_history_event_id.as_deref() == Some(ev.event_id.as_str());
        if is_selected {
            selected_event = Some(ev);
        }
        let ev_id = ev.event_id.clone();
        let row_target = target.clone();
        let variant = if is_selected {
            ButtonVariant::Outline
        } else {
            ButtonVariant::Ghost
        };
        list = list.child(
            Button::new(ev.summary_line())
                .variant(variant)
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    mutate_target(w, &row_target, tx, |m, _, _| {
                        m.select_remote_history_event(ev_id.clone());
                    });
                })
                .build(kit)
                .key(format!("network-map-remote-history-event-{}", ev.event_id)),
        );
    }
    section = section.child(list);

    if let Some(ev) = selected_event {
        let age = format_elapsed_age(ev.elapsed_ms);
        let mut detail = col()
            .key(MAP_HISTORY_DETAIL_KEY)
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .px(8.0)
            .py(8.0)
            .fill(kit.c.bg_base)
            .border(1.0, kit.c.border_muted)
            .radius(kit.radius.md)
            .child(
                text(format!("{} · {age}", ev.transition.label()))
                    .font(kit.ty.small_medium)
                    .color(kit.c.text_base)
                    .wrap(),
            );
        if ev.reason != DisclosedDiagnosticReason::None {
            detail = detail.child(muted_note(&format!("Reason: {}", ev.reason.label()), kit));
        }
        if ev.repeat_count > 1 {
            detail = detail.child(muted_note(
                &format!("Repeated {} times", ev.repeat_count),
                kit,
            ));
        }
        section = section.child(detail);
    }

    section
}

fn view_revealed_remote_connection_details(
    detail: &shaman_protocol::DisclosedConnectionDetail,
    kit: &Kit,
) -> El {
    let mut section = col()
        .key(MAP_REMOTE_DETAILS_KEY)
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .pt(4.0)
        .child(section_label("Revealed network details", kit));

    if let Some(primary) = &detail.primary {
        let mut parts = vec![primary.kind.label().to_owned()];
        if primary.kind.is_relay() {
            let reporter_leg = primary
                .reporter_leg_carrier
                .and_then(DisclosedRelayLegCarrier::label)
                .unwrap_or("Unknown");
            let peer_leg = primary
                .peer_leg_carrier
                .and_then(DisclosedRelayLegCarrier::label)
                .unwrap_or("Unknown");
            parts.push(format!("Reporter leg: {reporter_leg}"));
            parts.push(format!("Peer leg: {peer_leg}"));
        }
        parts.push(format!(
            "Latency: {}",
            disclosed_detail_latency_label(primary.latency_state, primary.latency_ms)
        ));
        if let Some(age_ms) = primary.last_response_age_ms {
            parts.push(format!("Last response {}", format_elapsed_age(age_ms)));
        }
        section = section.child(inspector_row("Primary detail", &parts.join(" · "), kit));
    }

    for (idx, backup) in detail.backups.iter().enumerate() {
        let mut parts = vec![
            backup.state.label().to_owned(),
            backup.kind.label().to_owned(),
        ];
        if backup.kind.is_relay() {
            let reporter_leg = backup
                .reporter_leg_carrier
                .and_then(DisclosedRelayLegCarrier::label)
                .unwrap_or("Unknown");
            let peer_leg = backup
                .peer_leg_carrier
                .and_then(DisclosedRelayLegCarrier::label)
                .unwrap_or("Unknown");
            parts.push(format!("Reporter leg: {reporter_leg}"));
            parts.push(format!("Peer leg: {peer_leg}"));
        }
        parts.push(format!(
            "Latency: {}",
            disclosed_detail_latency_label(backup.latency_state, backup.latency_ms)
        ));
        if let Some(age_ms) = backup.last_validation_age_ms {
            parts.push(format!("Validated {}", format_elapsed_age(age_ms)));
        }
        section = section.child(inspector_row(
            &format!("Backup {} detail", idx + 1),
            &parts.join(" · "),
            kit,
        ));
    }

    if !detail.addresses.is_empty() {
        section = section.child(section_label("Available addresses", kit));
        for addr in &detail.addresses {
            let label = format!("{} · {}", addr.kind.label(), addr.source.label());
            section = section.child(inspector_row(&label, &addr.value, kit));
        }
    }

    if !detail.interfaces.is_empty() {
        section = section.child(section_label("Interfaces on reporter", kit));
        for iface in &detail.interfaces {
            let mut value = iface
                .interface_name
                .clone()
                .unwrap_or_else(|| iface.kind.label().to_owned());
            if let Some(index) = iface.interface_index {
                value.push_str(&format!(" (#{index})"));
            }
            if let Some(extra) = &iface.detail {
                value.push_str(&format!(" · {extra}"));
            }
            section = section.child(inspector_row(iface.kind.label(), &value, kit));
        }
    }

    if !detail.observations.is_empty() {
        section = section.child(section_label("Attributed observations", kit));
        for obs in &detail.observations {
            section = section.child(inspector_row(&obs.attribution, &obs.value, kit));
        }
    }

    if detail.addresses.is_empty() && detail.interfaces.is_empty() && detail.observations.is_empty()
    {
        section = section.child(muted_note(
            "No additional addresses, interfaces, or optional observations were reported for this connection.",
            kit,
        ));
    }

    section
}

fn view_inspector_diagnostics_footer(map: &NetworkMapWindow, target: &MapTarget, kit: &Kit) -> El {
    let c = &kit.c;
    let revealed = map.network_details_revealed();
    let toggle_target = target.clone();
    let copy_target = target.clone();
    let can_reveal_details = !matches!(map.selection, MapSelection::ReportedRelationship { .. });
    let mut footer = row()
        .key("network-map-inspector-footer")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base);
    if can_reveal_details {
        footer = footer.child(
            Button::new(if revealed {
                HIDE_NETWORK_DETAILS_LABEL
            } else {
                SHOW_NETWORK_DETAILS_LABEL
            })
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(move |w: &mut Window, tx: &mut Tx| {
                w.toggle_network_map_details(&toggle_target, tx);
            })
            .build(kit)
            .key(MAP_NETWORK_DETAILS_TOGGLE_KEY),
        );
    }
    if !matches!(map.selection, MapSelection::DiscoveryGroup { .. }) {
        footer = footer.child(
            Button::new(if map.copied_diagnostics {
                COPIED_DIAGNOSTICS_LABEL
            } else {
                COPY_DIAGNOSTICS_LABEL
            })
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(move |w: &mut Window, tx: &mut Tx| {
                w.copy_network_map_diagnostics(&copy_target, tx);
            })
            .build(kit)
            .key(MAP_COPY_DIAGNOSTICS_KEY)
            .help("Copies a redacted summary using the allowlist, even while technical details are revealed."),
        );
    }
    footer
}

fn inspector_heading(title: &str, kit: &Kit) -> El {
    text(title.to_owned())
        .key(MAP_INSPECTOR_TITLE_KEY)
        .font(kit.ty.ui_medium)
        .color(kit.c.text_base)
        .wrap()
}

fn section_label(title: &str, kit: &Kit) -> El {
    text(title.to_owned())
        .font(kit.ty.small_medium)
        .color(kit.c.text_muted)
        .pt(4.0)
}

fn inspector_row(label: &str, value: &str, kit: &Kit) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(label.to_owned())
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted),
        )
        .child(
            text(value.to_owned())
                .font(kit.ty.small)
                .color(kit.c.text_base)
                .wrap(),
        )
}

fn muted_note(words: &str, kit: &Kit) -> El {
    text(words.to_owned())
        .font(kit.ty.small)
        .color(kit.c.text_muted)
        .wrap()
}

fn tone_ink(kit: &Kit, tone: PortTone) -> rune::Color {
    match tone {
        PortTone::Success => theme::role(kit, StatusRole::Success),
        PortTone::Warning => theme::role(kit, StatusRole::Warning),
        PortTone::Info | PortTone::Accent => theme::role(kit, StatusRole::Info),
        PortTone::Danger => theme::role(kit, StatusRole::Error),
        PortTone::Neutral => kit.c.text_muted,
    }
}
