//! Rune views for the desktop network map: toolbar, Rune Kit `NodeGraph`, equivalent searchable
//! list, and right inspector (used both in-place and in detached `SharedWindowSpec` windows).

use rune::{Cursor, El, LiveRegion, ScrollSpec, TextStyle, Tx, col, el, row, text, text_input};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Kit, NodeGraph, NodeGraphChange, PortTone, SegmentedControl,
};
use shaman_client_model::status::StatusRole;

use super::model::{
    EvidenceStanding, IncomingConnectivity, IncomingPairing, MachineNode, MapFilter,
    MapPresentation, MapSelection, NetworkMapSnapshot, NetworkMapWindow, OutgoingConnectivity,
    OutgoingPairing, THIS_MACHINE_NODE_ID, short_fingerprint,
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
pub(crate) const MAP_CENTRE_KEY: &str = "network-map-centre";
pub(crate) const MAP_FOCUS_KEY: &str = "network-map-focus-selection";
pub(crate) const MAP_FIT_KEY: &str = "network-map-fit-all";
pub(crate) const MAP_RESET_KEY: &str = "network-map-reset-layout";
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

/// Draws the main pane of the network map (toolbar + graph or equivalent searchable list).
pub(crate) fn view_main(window: &Window, target: &MapTarget, kit: &Kit) -> El {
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

    if snapshot.evidence != EvidenceStanding::Complete {
        root = root.child(evidence_banner(snapshot.evidence, kit));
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
        MapPresentation::Graph => graph_surface(snapshot, map, target, kit),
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
            mutate_target(w, &back_target, tx, |m, snap, _| {
                m.go_back(snap);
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
            mutate_target(w, &fwd_target, tx, |m, snap, _| {
                m.go_forward(snap);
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
            mutate_target(w, &mode_target, tx, |m, snap, _| {
                m.set_presentation(next, snap);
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
                        m.inspector_open = !m.inspector_open;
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

    let mut controls_row = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(search_field);

    for filter in MapFilter::ALL {
        let active = map.filter == filter;
        let f_target = target.clone();
        controls_row = controls_row.child(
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

    if map.has_active_filters() {
        let clear_target = target.clone();
        controls_row = controls_row.child(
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
    }

    controls_row = controls_row.child(row().grow(1.0));

    if map.presentation == MapPresentation::Graph {
        let centre_target = target.clone();
        let focus_target = target.clone();
        let fit_target = target.clone();
        let reset_target = target.clone();
        controls_row = controls_row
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
                        mutate_target(w, &focus_target, tx, |m, _, tx| {
                            m.focus_selection(tx);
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
                        mutate_target(w, &fit_target, tx, |m, _, tx| {
                            m.fit_all(tx);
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
    }

    col()
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(10.0)
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(top_row)
        .child(controls_row)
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

fn graph_surface(
    snapshot: &NetworkMapSnapshot,
    map: &NetworkMapWindow,
    target: &MapTarget,
    kit: &Kit,
) -> El {
    let graph_kit = theme::network_map_kit(kit);
    let selected_fp = map.selection.fingerprint().map(str::to_owned);
    let this_selected = matches!(map.selection, MapSelection::ThisMachine);
    let selected_remote_name = snapshot.this_machine.selected_remote.clone();
    let machines_summary: std::collections::HashMap<String, (PortTone, bool, usize)> = snapshot
        .machines
        .iter()
        .map(|m| {
            (
                m.fingerprint.clone(),
                (m.tone(), m.is_selected_remote, m.aliases.len()),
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
        .min_scale(0.25)
        .padding(28.0)
        .node_view(move |node, _, k| {
            let id = node.id.as_str();
            let is_this = id == THIS_MACHINE_NODE_ID;
            let is_selected = if is_this {
                this_selected
            } else {
                selected_fp.as_deref() == Some(id)
            };
            let (tone, is_outlook_remote, alias_count) = if is_this {
                (PortTone::Info, false, 0)
            } else {
                machines_summary
                    .get(id)
                    .copied()
                    .unwrap_or((PortTone::Neutral, false, 0))
            };
            let ink = tone_ink(k, tone);
            let mut card = col()
                .items_center()
                .justify_center()
                .gap(3.0)
                .px(10.0)
                .py(6.0)
                .radius(k.radius.lg)
                .fill(k.c.layer_01)
                .border(
                    if is_selected { 2.5 } else { 1.0 },
                    if is_selected { ink } else { ink.alpha(0.6) },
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
            if is_outlook_remote {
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
                    text(format!("Outlook: {remote}"))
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

    let mut container = col()
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(graph_el);

    if snapshot.is_empty() && snapshot.evidence == EvidenceStanding::Complete {
        container = container.child(empty_pairings_strip(kit));
    }

    container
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
        .filter(|m| m.matches_query(&map.search.text) && m.matches_filter(map.filter))
        .collect();

    if visible.is_empty() {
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
        list = list.child(list_machine_card(machine, map, target, kit));
    }

    list
}

fn list_machine_card(
    machine: &MachineNode,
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
        .label(format!("Machine {}", machine.primary_name))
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

    for out in &machine.outgoing {
        card = card.child(list_outgoing_row(out, map, target, kit));
    }
    for inc in &machine.incoming {
        card = card.child(list_incoming_row(inc, map, target, kit));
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
        .label(line.clone())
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
        .label(line.clone())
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

/// Draws the right inspector for the active selection in `target`.
pub(crate) fn view_inspector(window: &Window, target: &MapTarget, kit: &Kit) -> El {
    let snapshot = window.network_map.snapshot();
    let Some(map) = window.network_map.window(target) else {
        return el().w_full().h_full();
    };
    let c = &kit.c;

    let mut panel = col()
        .key(MAP_INSPECTOR_KEY)
        .role("region")
        .label("Network map inspector")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(12.0)
        .fill(c.bg_base)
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
                .child(inspector_row(
                    "Selected outlook",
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
                    panel = panel.child(inspector_row("Outlook", "Selected remote", kit));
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
                        &outgoing_connectivity_detail(&out.connectivity, &out.alias),
                        kit,
                    ))
                    .child(inspector_row("Access", out.access.label(), kit));

                if out.is_selected_remote {
                    panel = panel.child(inspector_row("Outlook", "Selected remote", kit));
                }

                panel = panel.child(section_label("Saved ways (not live connections)", kit));
                if out.saved_ways.is_empty() {
                    panel = panel.child(muted_note("No saved ways recorded.", kit));
                } else {
                    for way in &out.saved_ways {
                        panel = panel.child(inspector_row(way.kind, &way.address, kit));
                    }
                }

                panel = panel.child(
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
                );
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
                        &incoming_connectivity_detail(&inc.connectivity, &inc.name),
                        kit,
                    ))
                    .child(inspector_row("Access", inc.access.label(), kit));

                if inc.access.is_paused() && inc.connectivity.is_active() {
                    panel = panel.child(muted_note(
                        "Access is paused while a connection remains open; access and connectivity are tracked independently.",
                        kit,
                    ));
                }

                panel = panel.child(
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
                );
            }
        }
    }

    panel
}

fn outgoing_connectivity_detail(conn: &OutgoingConnectivity, alias: &str) -> String {
    match conn {
        OutgoingConnectivity::Connected { path_summary } => format!("Connected ({path_summary})"),
        OutgoingConnectivity::Idle => {
            "Idle · no live connection evidence (saved ways do not prove a live connection)"
                .to_owned()
        }
        OutgoingConnectivity::Unavailable => "Unavailable · last observed not answering".to_owned(),
        OutgoingConnectivity::Revoked => "Revoked · pairing ended on the remote".to_owned(),
        OutgoingConnectivity::NeedsRemoteUpdate => {
            format!("Shaman on {alias} needs updating")
        }
        OutgoingConnectivity::NeedsLocalUpdate => {
            "Shaman on this machine needs updating".to_owned()
        }
    }
}

fn incoming_connectivity_detail(conn: &IncomingConnectivity, name: &str) -> String {
    match conn {
        IncomingConnectivity::Connected { active_paths } if active_paths.is_empty() => {
            "Connected · active path unknown".to_owned()
        }
        IncomingConnectivity::Connected { active_paths } => {
            format!("Connected ({})", active_paths.join(", "))
        }
        IncomingConnectivity::Idle { .. } => "Idle · not connected".to_owned(),
        IncomingConnectivity::NeedsPeerUpdate => format!("Shaman on {name} needs updating"),
    }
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
        PortTone::Success => kit.c.success.fg,
        PortTone::Warning => kit.c.warning.fg,
        PortTone::Info => kit.c.info.fg,
        PortTone::Danger => kit.c.danger.fg,
        PortTone::Accent => kit.c.info.fg,
        PortTone::Neutral => kit.c.text_muted,
    }
}
