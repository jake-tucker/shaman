//! Four structurally distinct Desktop GitHub Issues browser variants for #1060:
//! - Variant A (`view_t3_split_canvas`): T3-inspired grouped inbox + tabbed right detail drawer.
//! - Variant B (`view_workbench_main` + `view_inspector_aside`): Metrics-style 3-pane workbench.
//! - Variant C (`view_sidebar_mode_sidebar` + `view_sidebar_mode_main` + `view_inspector_aside`):
//!   Sidebar `Sessions | Issues` mode switcher where the Sidebar *is* the Issue Inbox.
//! - Variant D (`view_overlay_sheet`): Settings/DiffSheet-style floating `1080×740` master-detail
//!   modal sheet over the active Session.

use std::collections::BTreeMap;

use rune::{Cursor, El, ScrollSpec, TextStyle, col, el, icon, row, text, text_input};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, SegmentedControl,
};

use crate::sessions;
use crate::theme::Styles;
use crate::window::Window;

use super::shared::{
    active_popover_body, degraded_banner, issue_detail_view, label_chip, origin_badge,
    read_only_badge, state_color, state_pill,
};
use super::{
    ActiveView, BuiltInPreset, DetailPopover, ISSUES_ICON, InvolvementFilter, IssueStateFilter,
    IssuesVariant, LINK_ICON, LOCK_ICON, MockIssue, MockPrState, OriginFilter, PLAY_ICON, PR_ICON,
    REFRESH_ICON, SidebarMode,
};

// ============================================================================
// VARIANT A — T3 Split Canvas (Grouped Inbox + Tabbed Right Detail Drawer)
// ============================================================================

pub(crate) fn view_t3_split_canvas(window: &Window, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let p = &window.issues_proto;
    let narrow = window.layout_width < 940.0;

    // In narrow windows, if drawer is open, show full detail with a Back button.
    if narrow && p.t3_drawer_open {
        return col()
            .key("proto-a-narrow-detail")
            .w_full()
            .h_full()
            .min_h(0.0)
            .min_w(0.0)
            .child(issue_detail_view(
                window,
                styles,
                true,
                Some("← Issues"),
                Some(|w: &mut Window| {
                    w.issues_proto.t3_drawer_open = false;
                }),
            ));
    }

    // Top T3-style compact filter toolbar
    let active_filter_count = usize::from(p.state_filter != IssueStateFilter::Open)
        + usize::from(p.involvement_filter != InvolvementFilter::Everyone)
        + usize::from(p.label_filter.is_some())
        + usize::from(!p.hide_workspaces.is_empty());

    let toolbar = col()
        .key("proto-a-toolbar")
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    row().min_w(0.0).grow(1.0).child(
                        text_input(&p.search, kit.ty.ui)
                            .key("proto-a-search")
                            .label("Search issues")
                            .placeholder("Search issues…", c.text_faint)
                            .color(c.text_base)
                            .caret(c.text_base, kit.selection())
                            .w_full()
                            .px(10.0)
                            .py(5.0)
                            .radius(6.0)
                            .fill(c.layer_01)
                            .border(1.0, c.border_base)
                            .on_edit(|w: &mut Window| &mut w.issues_proto.search),
                    ),
                )
                .child(
                    IconButton::new(&REFRESH_ICON)
                        .variant(IconButtonVariant::Neutral)
                        .label("Refresh issues")
                        .on_press(|w: &mut Window| {
                            w.issues_proto.status_toast = Some(
                                "Refreshed issues (304 Not Modified — 0 GraphQL points)".into(),
                            );
                        })
                        .build(kit),
                )
                .child(
                    Button::new("+ New issue")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.open_create_issue();
                        })
                        .build(kit),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .wrap()
                .child(
                    Button::new(format!("Sort: {}", p.sort_order.label()))
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.sort_order = w.issues_proto.sort_order.toggle();
                        })
                        .build(kit),
                )
                .child(
                    Button::new(if active_filter_count > 0 {
                        format!("Filters ({active_filter_count})")
                    } else {
                        "Filters".to_owned()
                    })
                    .variant(if p.filters_popover_open {
                        ButtonVariant::Neutral
                    } else {
                        ButtonVariant::Outline
                    })
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        w.issues_proto.filters_popover_open = !w.issues_proto.filters_popover_open;
                        w.issues_proto.saved_views_popover_open = false;
                    })
                    .build(kit),
                )
                .child(
                    Button::new(active_view_label(window))
                        .variant(if p.saved_views_popover_open {
                            ButtonVariant::Neutral
                        } else {
                            ButtonVariant::Outline
                        })
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.saved_views_popover_open =
                                !w.issues_proto.saved_views_popover_open;
                            w.issues_proto.filters_popover_open = false;
                        })
                        .build(kit),
                )
                .child(
                    Button::new(p.origin_filter.label())
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.origin_filter = match w.issues_proto.origin_filter {
                                OriginFilter::Everywhere => OriginFilter::Local,
                                OriginFilter::Local => OriginFilter::Studio,
                                OriginFilter::Studio => OriginFilter::Everywhere,
                            };
                        })
                        .build(kit),
                ),
        );

    let mut list_col = col().w_full().px(16.0).py(12.0).gap(12.0);

    if let Some(banner) = degraded_banner(window, kit) {
        list_col = list_col.child(banner);
    }

    if p.filters_popover_open {
        list_col = list_col.child(inline_filters_drawer(window, styles));
    }
    if p.saved_views_popover_open {
        list_col = list_col.child(inline_saved_views_drawer(window, kit));
    }

    // Group visible issues by tracker host (T3's signature tracker-grouped inbox)
    let visible = p.filtered_issues();
    let tracker_counts = p.grouped_tracker_counts();
    let mut grouped: BTreeMap<String, Vec<&MockIssue>> = BTreeMap::new();
    for issue in &visible {
        grouped
            .entry(issue.tracker_host.clone())
            .or_default()
            .push(*issue);
    }

    if grouped.is_empty() {
        list_col = list_col.child(empty_issues_box(kit));
    } else {
        for (host, rows) in grouped {
            let ws_count = tracker_counts.get(&host).copied().unwrap_or(1);
            let host_title = if host == "github.com" {
                format!("GitHub · {ws_count} workspaces")
            } else {
                format!("GitHub Enterprise · {host} · {ws_count} workspace")
            };
            let mut section = col().w_full().gap(4.0);
            section = section.child(
                row()
                    .w_full()
                    .px(6.0)
                    .py(3.0)
                    .gap(6.0)
                    .center_y()
                    .child(icon(&ISSUES_ICON, 12.0).color(c.icon_muted))
                    .child(
                        text(host_title)
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    )
                    .child(
                        text(format!("· {} shown", rows.len()))
                            .font(kit.ty.small)
                            .color(c.text_faint),
                    ),
            );
            for issue in rows {
                let selected = p.selected_issue_id == issue.id;
                section = section.child(issue_list_row(window, issue, selected, styles, false));
            }
            list_col = list_col.child(section);
        }
    }

    if !p.loaded_more {
        list_col = list_col.child(
            Button::new("Load more")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.issues_proto.load_more_issues();
                })
                .build(kit),
        );
    }
    list_col = list_col.pb(56.0);

    let left_inbox = col()
        .key("proto-a-inbox")
        .grow(1.0)
        .min_w(300.0)
        .h_full()
        .min_h(0.0)
        .child(toolbar)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list_col),
        );

    if !p.t3_drawer_open {
        return left_inbox;
    }

    // T3-style tabbed right slide-over detail drawer
    let mut tab_strip = row()
        .key("proto-a-tabs")
        .w_full()
        .h(36.0)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .fill(c.layer_01)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base);

    for tab_id in &p.t3_open_tabs {
        if let Some(iss) = p.issues.iter().find(|i| &i.id == tab_id) {
            let active = iss.id == p.selected_issue_id;
            let select_id = iss.id.clone();
            let close_id = iss.id.clone();
            tab_strip = tab_strip.child(
                row()
                    .px(8.0)
                    .py(4.0)
                    .gap(6.0)
                    .center_y()
                    .radius(5.0)
                    .fill(if active { c.bg_base } else { c.layer_01 })
                    .border(1.0, if active { c.border_base } else { c.layer_01 })
                    .cursor(Cursor::Pointer)
                    .on_press(move |w: &mut Window| {
                        w.issues_proto.selected_issue_id = select_id.clone();
                        w.issues_proto.editing = false;
                        w.issues_proto.open_popover = None;
                    })
                    .child(
                        el().size(6.0, 6.0)
                            .radius(999.0)
                            .fill(state_color(iss.state_category, kit)),
                    )
                    .child(
                        text(format!("{} {}", iss.display_key, iss.workspace_name))
                            .font(kit.ty.small_medium)
                            .color(if active { c.text_base } else { c.text_muted }),
                    )
                    .child(
                        row()
                            .cursor(Cursor::Pointer)
                            .on_press(move |w: &mut Window| {
                                w.issues_proto.t3_open_tabs.retain(|t| t != &close_id);
                                if w.issues_proto.t3_open_tabs.is_empty() {
                                    w.issues_proto.t3_drawer_open = false;
                                } else if w.issues_proto.selected_issue_id == close_id {
                                    w.issues_proto.selected_issue_id =
                                        w.issues_proto.t3_open_tabs[0].clone();
                                }
                            })
                            .child(text("×").font(kit.ty.small).color(c.text_faint)),
                    ),
            );
        }
    }
    tab_strip = tab_strip.child(row().grow(1.0)).child(
        IconButton::new(kit.glyph.close)
            .variant(IconButtonVariant::GhostMuted)
            .label("Close drawer")
            .on_press(|w: &mut Window| {
                w.issues_proto.t3_drawer_open = false;
            })
            .build(kit),
    );

    let drawer_w = ((window.layout_width - 260.0) * 0.52).clamp(360.0, 560.0);
    let right_drawer = col()
        .key("proto-a-drawer")
        .w(drawer_w)
        .h_full()
        .min_h(0.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], c.border_base)
        .fill(c.bg_base)
        .child(tab_strip)
        .child(issue_detail_view(window, styles, true, None, None));

    row()
        .key("proto-a-split")
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .child(left_inbox)
        .child(right_drawer)
}

// ============================================================================
// VARIANT B — Workbench Split (Metrics-style 3-pane: Views Rail + Inbox/Reader + Aside)
// ============================================================================

pub(crate) fn view_workbench_main(window: &Window, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let p = &window.issues_proto;

    // When an issue is opened in Workbench Split, Main becomes a wide distraction-free Reader
    // while Shaman's native right Aside displays metadata, pickers, PRs, and Session links.
    if p.workbench_reading_detail {
        let visible = p.filtered_issues();
        let idx = visible
            .iter()
            .position(|i| i.id == p.selected_issue_id)
            .unwrap_or(0);
        let nav_strip = row()
            .w_full()
            .px(16.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .justify_between()
            .fill(c.layer_01)
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
            .child(
                Button::new("← Back to inbox")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| {
                        w.issues_proto.workbench_reading_detail = false;
                    })
                    .build(kit),
            )
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        text(format!("{} of {}", idx + 1, visible.len().max(1)))
                            .font(kit.ty.small)
                            .color(c.text_muted),
                    )
                    .child(
                        Button::new("Prev")
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Mini)
                            .on_press(|w: &mut Window| w.issues_proto.step_selection(-1))
                            .build(kit),
                    )
                    .child(
                        Button::new("Next")
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Mini)
                            .on_press(|w: &mut Window| w.issues_proto.step_selection(1))
                            .build(kit),
                    ),
            );

        return col()
            .key("proto-b-reader")
            .w_full()
            .h_full()
            .min_h(0.0)
            .min_w(0.0)
            .child(nav_strip)
            .child(issue_detail_view(window, styles, false, None, None));
    }

    let collapse_rail = window.layout_width < 1040.0;

    // Inbox top bar (2 clean rows so controls never clip beside the Views rail)
    let top_bar = col()
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    row().min_w(0.0).grow(1.0).child(
                        text_input(&p.search, kit.ty.ui)
                            .key("proto-b-search")
                            .label("Filter issues")
                            .placeholder(
                                "Filter issues by title, key, label, or repo…",
                                c.text_faint,
                            )
                            .color(c.text_base)
                            .caret(c.text_base, kit.selection())
                            .w_full()
                            .px(10.0)
                            .py(5.0)
                            .radius(6.0)
                            .fill(c.layer_01)
                            .border(1.0, c.border_base)
                            .on_edit(|w: &mut Window| &mut w.issues_proto.search),
                    ),
                )
                .child(
                    Button::new("+ New issue")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.open_create_issue();
                        })
                        .build(kit),
                ),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .gap(8.0)
                .child(state_segmented(window, kit))
                .child(
                    Button::new(p.sort_order.label())
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.sort_order = w.issues_proto.sort_order.toggle();
                        })
                        .build(kit),
                ),
        );

    let mut list_body = col().w_full().px(16.0).py(12.0).gap(6.0);
    if let Some(banner) = degraded_banner(window, kit) {
        list_body = list_body.child(banner);
    }
    if collapse_rail {
        list_body = list_body.child(compact_views_strip(window, kit));
    }

    let visible = p.filtered_issues();
    if visible.is_empty() {
        list_body = list_body.child(empty_issues_box(kit));
    } else {
        for issue in visible {
            let selected = issue.id == p.selected_issue_id;
            list_body = list_body.child(issue_list_row(window, issue, selected, styles, true));
        }
    }

    if !p.loaded_more {
        list_body = list_body.child(
            Button::new("Load more")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.issues_proto.load_more_issues();
                })
                .build(kit),
        );
    }
    list_body = list_body.pb(56.0);

    let inbox_pane = col()
        .key("proto-b-inbox")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(top_bar)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list_body),
        );

    if collapse_rail {
        return inbox_pane;
    }

    row()
        .key("proto-b-workbench")
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .child(views_and_workspaces_rail(window, kit))
        .child(inbox_pane)
}

/// 192 pt left rail inside Variant B's Main pane: Built-in presets, user Saved Views, Origins, and
/// Workspaces exclusion checklist (`hide_workspaces`).
fn views_and_workspaces_rail(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let p = &window.issues_proto;

    let mut rail = col()
        .key("proto-b-views-rail")
        .w(192.0)
        .h_full()
        .min_h(0.0)
        .padding(10.0)
        .gap(14.0)
        .fill(c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], c.border_muted)
        .scroll(ScrollSpec::default());

    // Built-in presets
    let mut presets = col()
        .w_full()
        .gap(2.0)
        .child(text("VIEWS").font(kit.ty.small_medium).color(c.text_faint));
    for preset in BuiltInPreset::ALL {
        let on = p.active_view == ActiveView::BuiltIn(preset);
        presets = presets.child(
            row()
                .w_full()
                .px(8.0)
                .py(5.0)
                .radius(6.0)
                .fill(if on { c.layer_02 } else { c.layer_01 })
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.apply_builtin(preset))
                .child(
                    text(preset.label())
                        .font(if on {
                            kit.ty.small_medium
                        } else {
                            kit.ty.small
                        })
                        .color(if on { c.text_base } else { c.text_muted }),
                ),
        );
    }
    rail = rail.child(presets);

    // User Saved Views
    let mut saved = col().w_full().gap(3.0).child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .child(
                text("SAVED VIEWS")
                    .font(kit.ty.small_medium)
                    .color(c.text_faint),
            )
            .child(
                Button::new("+ Save")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        w.issues_proto.creating_saved_view = !w.issues_proto.creating_saved_view;
                    })
                    .build(kit),
            ),
    );
    if p.creating_saved_view {
        saved = saved.child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text_input(&p.new_view_name, kit.ty.small)
                        .key("proto-new-view-name")
                        .placeholder("View name…", c.text_faint)
                        .color(c.text_base)
                        .caret(c.text_base, kit.selection())
                        .w_full()
                        .px(7.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(c.bg_base)
                        .border(1.0, c.border_base)
                        .on_edit(|w: &mut Window| &mut w.issues_proto.new_view_name),
                )
                .child(
                    Button::new("Save view")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| w.issues_proto.save_current_view())
                        .build(kit),
                ),
        );
    }
    for v in &p.saved_views {
        let on = matches!(&p.active_view, ActiveView::Saved(id) if id == &v.id);
        let vid = v.id.clone();
        let del_id = v.id.clone();
        saved = saved.child(
            row()
                .w_full()
                .px(8.0)
                .py(5.0)
                .gap(4.0)
                .center_y()
                .justify_between()
                .radius(6.0)
                .fill(if on { c.layer_02 } else { c.layer_01 })
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.apply_saved_view(&vid))
                .child(
                    text(v.name.clone())
                        .font(if on {
                            kit.ty.small_medium
                        } else {
                            kit.ty.small
                        })
                        .color(if on { c.text_base } else { c.text_muted })
                        .truncate(),
                )
                .child(
                    row()
                        .cursor(Cursor::Pointer)
                        .on_press(move |w: &mut Window| w.issues_proto.delete_saved_view(&del_id))
                        .child(text("×").font(kit.ty.small).color(c.text_faint)),
                ),
        );
    }
    rail = rail.child(saved);

    // Origin filter
    let mut origins = col()
        .w_full()
        .gap(2.0)
        .child(text("ORIGIN").font(kit.ty.small_medium).color(c.text_faint));
    for orig in OriginFilter::ALL {
        let on = p.origin_filter == orig;
        origins = origins.child(
            row()
                .w_full()
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .fill(if on { c.layer_02 } else { c.layer_01 })
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.origin_filter = orig)
                .child(
                    text(orig.label())
                        .font(if on {
                            kit.ty.small_medium
                        } else {
                            kit.ty.small
                        })
                        .color(if on { c.text_base } else { c.text_muted }),
                ),
        );
    }
    rail = rail.child(origins);

    // Workspaces (`hide_workspaces` exclusion toggles)
    let mut ws_col = col().w_full().gap(2.0).child(
        text("WORKSPACES")
            .font(kit.ty.small_medium)
            .color(c.text_faint),
    );
    for ws in &p.scopes {
        if !ws.has_issues_enabled {
            continue;
        }
        let shown = !p.hide_workspaces.contains(&ws.id);
        let wid = ws.id.clone();
        ws_col = ws_col.child(
            row()
                .w_full()
                .px(6.0)
                .py(4.0)
                .gap(6.0)
                .center_y()
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.toggle_hide_workspace(&wid))
                .child(
                    text(if shown { "☑" } else { "☐" })
                        .font(kit.ty.small)
                        .color(if shown { c.text_base } else { c.text_faint }),
                )
                .child(
                    col()
                        .min_w(0.0)
                        .grow(1.0)
                        .child(
                            text(ws.name.clone())
                                .font(kit.ty.small)
                                .color(if shown { c.text_base } else { c.text_faint })
                                .truncate(),
                        )
                        .child(
                            text(ws.host.clone())
                                .font(TextStyle {
                                    size: 10.0,
                                    line_height: 12.0,
                                    ..kit.ty.small
                                })
                                .color(c.text_faint)
                                .truncate(),
                        ),
                ),
        );
    }
    rail = rail.child(ws_col).pb(56.0);
    rail
}

// ============================================================================
// VARIANT C — Sidebar Inbox + Footer Toggle + Top-Left `← Sessions` Back Button
// ============================================================================

pub(crate) fn view_sidebar_mode_sidebar(
    window: &Window,
    styles: &Styles,
    _layer: &mut Vec<El>,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let p = &window.issues_proto;

    let active_filter_count = usize::from(p.state_filter != IssueStateFilter::Open)
        + usize::from(p.involvement_filter != InvolvementFilter::Everyone)
        + usize::from(p.label_filter.is_some())
        + usize::from(!p.hide_workspaces.is_empty());

    // Top-left back bar (`← Sessions`) + Refresh & New issue icon actions.
    let top_bar = row()
        .key("proto-c-back-bar")
        .w_full()
        .px(8.0)
        .pt(4.0)
        .pb(6.0)
        .gap(4.0)
        .center_y()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(
            Button::new("← Sessions")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.issues_proto.sidebar_mode = SidebarMode::Sessions;
                })
                .build(kit)
                .key("proto-c-back-sessions"),
        )
        .child(
            row()
                .gap(2.0)
                .center_y()
                .child(
                    IconButton::new(&REFRESH_ICON)
                        .variant(IconButtonVariant::GhostMuted)
                        .label("Refresh issues")
                        .on_press(|w: &mut Window| {
                            w.issues_proto.status_toast = Some(
                                "Refreshed issues (304 Not Modified — 0 GraphQL points)".into(),
                            );
                        })
                        .build(kit)
                        .help("Refresh issues"),
                )
                .child(
                    IconButton::new(&rune_kit::glyphs::PLUS)
                        .variant(IconButtonVariant::GhostMuted)
                        .label("New issue")
                        .on_press(|w: &mut Window| w.issues_proto.open_create_issue())
                        .build(kit)
                        .help("New issue"),
                ),
        );

    // Compact Sidebar inbox head: search + Views / Origin / Filters pills.
    let head = col()
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(
            text_input(&p.search, kit.ty.small)
                .key("proto-c-search")
                .label("Search issues")
                .placeholder("Search issues…", c.text_faint)
                .color(c.text_base)
                .caret(c.text_base, kit.selection())
                .w_full()
                .px(8.0)
                .py(5.0)
                .radius(6.0)
                .fill(c.bg_base)
                .border(1.0, c.border_base)
                .on_edit(|w: &mut Window| &mut w.issues_proto.search),
        )
        .child(
            row()
                .w_full()
                .gap(4.0)
                .wrap()
                .child(small_toggle_pill(
                    format!("{} ▾", active_view_label(window)),
                    p.saved_views_popover_open,
                    |w: &mut Window| {
                        w.issues_proto.saved_views_popover_open =
                            !w.issues_proto.saved_views_popover_open;
                        w.issues_proto.filters_popover_open = false;
                    },
                    kit,
                ))
                .child(small_toggle_pill(
                    p.origin_filter.label(),
                    p.origin_filter != OriginFilter::Everywhere,
                    |w: &mut Window| {
                        w.issues_proto.origin_filter = match w.issues_proto.origin_filter {
                            OriginFilter::Everywhere => OriginFilter::Local,
                            OriginFilter::Local => OriginFilter::Studio,
                            OriginFilter::Studio => OriginFilter::Everywhere,
                        };
                    },
                    kit,
                ))
                .child(small_toggle_pill(
                    if active_filter_count > 0 {
                        format!("Filters ({active_filter_count})")
                    } else {
                        "Filters".to_owned()
                    },
                    p.filters_popover_open || active_filter_count > 0,
                    |w: &mut Window| {
                        w.issues_proto.filters_popover_open = !w.issues_proto.filters_popover_open;
                        w.issues_proto.saved_views_popover_open = false;
                    },
                    kit,
                )),
        );

    let mut list = col().w_full().px(8.0).py(6.0).gap(4.0);
    if p.saved_views_popover_open {
        list = list.child(inline_saved_views_drawer(window, kit));
    }
    if p.filters_popover_open {
        list = list.child(inline_filters_drawer(window, styles));
    }

    let visible = p.filtered_issues();
    if visible.is_empty() {
        list = list.child(
            col().w_full().py(20.0).center().child(
                text("No matching issues")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            ),
        );
    } else {
        for issue in visible {
            let selected = issue.id == p.selected_issue_id;
            let id = issue.id.clone();
            list = list.child(
                col()
                    .key(format!("proto-c-row-{id}"))
                    .w_full()
                    .px(8.0)
                    .py(7.0)
                    .gap(3.0)
                    .radius(6.0)
                    .fill(if selected { c.layer_02 } else { c.layer_01 })
                    .border(
                        1.0,
                        if selected {
                            c.border_strong
                        } else {
                            c.layer_01
                        },
                    )
                    .cursor(Cursor::Pointer)
                    .on_press(move |w: &mut Window| {
                        w.issues_proto.selected_issue_id = id.clone();
                        w.issues_proto.editing = false;
                        w.issues_proto.open_popover = None;
                    })
                    .child(
                        row()
                            .w_full()
                            .gap(5.0)
                            .center_y()
                            .justify_between()
                            .child(
                                row()
                                    .gap(5.0)
                                    .center_y()
                                    .min_w(0.0)
                                    .grow(1.0)
                                    .child(
                                        el().size(6.0, 6.0)
                                            .radius(999.0)
                                            .fill(state_color(issue.state_category, kit)),
                                    )
                                    .child(
                                        text(format!(
                                            "{} · {}",
                                            issue.display_key, issue.workspace_name
                                        ))
                                        .font(kit.ty.small)
                                        .color(c.text_muted)
                                        .truncate(),
                                    ),
                            )
                            .child(
                                text(issue.updated_label.clone())
                                    .font(kit.ty.small)
                                    .color(c.text_faint),
                            ),
                    )
                    .child(
                        text(issue.title.clone())
                            .font(if selected {
                                kit.ty.small_medium
                            } else {
                                kit.ty.small
                            })
                            .color(c.text_base)
                            .truncate()
                            .min_w(0.0),
                    )
                    .child({
                        let mut meta = row().gap(4.0).center_y().wrap();
                        if !issue.writable {
                            meta = meta
                                .child(text("read-only").font(kit.ty.small).color(c.text_faint));
                        }
                        if let Some(b) = origin_badge(&issue.origin, kit) {
                            meta = meta.child(b);
                        }
                        for l in issue.labels.iter().take(2) {
                            meta = meta.child(
                                el().size(6.0, 6.0)
                                    .radius(999.0)
                                    .fill(styles.charts.series_color(p.label_color_index(l))),
                            );
                        }
                        meta
                    }),
            );
        }
    }

    if !p.loaded_more {
        list = list.child(
            Button::new("Load more")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(|w: &mut Window| w.issues_proto.load_more_issues())
                .build(kit),
        );
    }

    col()
        .key("proto-c-sidebar")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(top_bar)
        .child(head)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
        .child(sessions::footer_view(window, kit))
}

pub(crate) fn view_sidebar_mode_main(window: &Window, styles: &Styles) -> El {
    let kit = &styles.kit;
    let mut main = col()
        .key("proto-c-main")
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0);
    if let Some(banner) = degraded_banner(window, kit) {
        main = main.child(row().w_full().px(16.0).pt(10.0).child(banner));
    }
    main.child(issue_detail_view(window, styles, false, None, None))
}

// ============================================================================
// SHARED NATIVE ASIDE INSPECTOR (for Variants B and C)
// ============================================================================

pub(crate) fn view_inspector_aside(window: &Window, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let Some(issue) = window.issues_proto.selected_issue() else {
        return col().w_full().h_full().padding(16.0).child(
            text("No issue selected")
                .font(kit.ty.small)
                .color(c.text_muted),
        );
    };

    let start_id = issue.id.clone();
    let mut body = col()
        .key("proto-aside-inspector")
        .w_full()
        .padding(14.0)
        .gap(14.0);

    // Primary Session CTA at top of Aside
    body = body.child(
        col()
            .w_full()
            .gap(6.0)
            .child(
                Button::new("Start a session")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Regular)
                    .label_with(|font, ink| {
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(icon(&PLAY_ICON, 11.0).color(ink))
                            .child(text("Start a session").font(font).color(ink))
                    })
                    .on_press(move |w: &mut Window| {
                        w.issues_proto.open_start_session(&start_id);
                    })
                    .build(kit)
                    .w_full(),
            )
            .child(
                Button::new("Link to existing session…")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| {
                        w.issues_proto.open_popover =
                            if w.issues_proto.open_popover == Some(DetailPopover::LinkSession) {
                                None
                            } else {
                                Some(DetailPopover::LinkSession)
                            };
                    })
                    .build(kit)
                    .w_full(),
            ),
    );

    if window.issues_proto.open_popover == Some(DetailPopover::LinkSession) {
        body = body.child(active_popover_body(
            window,
            issue,
            DetailPopover::LinkSession,
            styles,
        ));
    }

    if !issue.writable {
        body = body.child(read_only_badge(kit));
    }

    // State section
    body = body.child(aside_section(
        "STATE",
        if issue.writable { Some("Change") } else { None },
        Some(|w: &mut Window| {
            w.issues_proto.open_popover =
                if w.issues_proto.open_popover == Some(DetailPopover::State) {
                    None
                } else {
                    Some(DetailPopover::State)
                };
        }),
        col()
            .w_full()
            .items_start()
            .gap(6.0)
            .child(state_pill(&issue.state_name, issue.state_category, kit))
            .child(
                text(if issue.supports_planning_statuses {
                    "github.com planning statuses active"
                } else {
                    "Standard Open / Closed states"
                })
                .font(kit.ty.small)
                .color(c.text_faint),
            ),
        kit,
    ));
    if window.issues_proto.open_popover == Some(DetailPopover::State) {
        body = body.child(active_popover_body(
            window,
            issue,
            DetailPopover::State,
            styles,
        ));
    }

    // Labels section
    let mut labels_wrap = row().w_full().gap(4.0).wrap();
    if issue.labels.is_empty() {
        labels_wrap = labels_wrap.child(text("None").font(kit.ty.small).color(c.text_faint));
    } else {
        for l in &issue.labels {
            labels_wrap = labels_wrap.child(label_chip(
                l,
                window.issues_proto.label_color_index(l),
                styles,
            ));
        }
    }
    body = body.child(aside_section(
        "LABELS",
        if issue.writable { Some("Edit") } else { None },
        Some(|w: &mut Window| {
            w.issues_proto.open_popover =
                if w.issues_proto.open_popover == Some(DetailPopover::Labels) {
                    None
                } else {
                    Some(DetailPopover::Labels)
                };
        }),
        labels_wrap,
        kit,
    ));
    if window.issues_proto.open_popover == Some(DetailPopover::Labels) {
        body = body.child(active_popover_body(
            window,
            issue,
            DetailPopover::Labels,
            styles,
        ));
    }

    // Assignees section
    let assignees_content = if issue.assignees.is_empty() {
        text("Unassigned").font(kit.ty.small).color(c.text_faint)
    } else {
        text(
            issue
                .assignees
                .iter()
                .map(|a| format!("@{a}"))
                .collect::<Vec<_>>()
                .join(", "),
        )
        .font(kit.ty.small_medium)
        .color(c.text_base)
    };
    body = body.child(aside_section(
        "ASSIGNEES",
        if issue.writable { Some("Edit") } else { None },
        Some(|w: &mut Window| {
            w.issues_proto.open_popover =
                if w.issues_proto.open_popover == Some(DetailPopover::Assignees) {
                    None
                } else {
                    Some(DetailPopover::Assignees)
                };
        }),
        assignees_content,
        kit,
    ));
    if window.issues_proto.open_popover == Some(DetailPopover::Assignees) {
        body = body.child(active_popover_body(
            window,
            issue,
            DetailPopover::Assignees,
            styles,
        ));
    }

    // Linked PRs
    let mut prs_col = col().w_full().gap(5.0);
    if issue.linked_prs.is_empty() {
        prs_col = prs_col.child(
            text("No linked pull requests")
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    } else {
        for pr in &issue.linked_prs {
            let pr_color = match pr.state {
                MockPrState::Open => c.success.icon,
                MockPrState::Merged => styles.charts.series_color(4),
                MockPrState::Draft => c.text_muted,
            };
            prs_col = prs_col.child(
                col()
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(2.0)
                    .radius(6.0)
                    .fill(c.bg_base)
                    .border(1.0, c.border_muted)
                    .child(
                        row()
                            .gap(5.0)
                            .center_y()
                            .child(icon(&PR_ICON, 11.0).color(pr_color))
                            .child(
                                text(format!(
                                    "#{} · {}",
                                    pr.number,
                                    if pr.closes_issue {
                                        "Closes issue"
                                    } else {
                                        "Referenced"
                                    }
                                ))
                                .font(kit.ty.small_medium)
                                .color(c.text_base),
                            ),
                    )
                    .child(
                        text(pr.title.clone())
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .truncate(),
                    )
                    .child(
                        text(pr.checks_summary.clone())
                            .font(kit.ty.small)
                            .color(c.text_faint),
                    ),
            );
        }
    }
    body = body.child(aside_section(
        "LINKED PULL REQUESTS",
        None,
        None,
        prs_col,
        kit,
    ));

    // Linked Sessions
    let mut sess_col = col().w_full().gap(5.0);
    if issue.linked_sessions.is_empty() {
        sess_col = sess_col.child(
            text("No linked sessions yet")
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    } else {
        for s in &issue.linked_sessions {
            let sid = s.id.clone();
            sess_col = sess_col.child(
                row()
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(6.0)
                    .center_y()
                    .justify_between()
                    .radius(6.0)
                    .fill(c.bg_base)
                    .border(1.0, c.border_muted)
                    .child(
                        col()
                            .min_w(0.0)
                            .grow(1.0)
                            .cursor(Cursor::Pointer)
                            .on_press(|w: &mut Window| {
                                w.issues_proto.sidebar_mode = SidebarMode::Sessions;
                            })
                            .child(
                                row()
                                    .gap(4.0)
                                    .center_y()
                                    .child(icon(&LINK_ICON, 11.0).color(c.info.icon))
                                    .child(
                                        text(s.title.clone())
                                            .font(kit.ty.small_medium)
                                            .color(c.text_base)
                                            .truncate(),
                                    ),
                            )
                            .child(
                                text(format!("{} · {} · {}", s.origin, s.standing, s.source))
                                    .font(kit.ty.small)
                                    .color(c.text_faint),
                            ),
                    )
                    .child(
                        row()
                            .cursor(Cursor::Pointer)
                            .on_press(move |w: &mut Window| {
                                w.issues_proto.toggle_link_session(&sid);
                            })
                            .child(text("×").font(kit.ty.small).color(c.text_muted)),
                    ),
            );
        }
    }
    body = body.child(aside_section("LINKED SESSIONS", None, None, sess_col, kit));

    // Workspace & Scope footer info
    body = body.child(aside_section(
        "SCOPE",
        None,
        None,
        col()
            .gap(2.0)
            .child(
                text(issue.scope.clone())
                    .font(kit.ty.mono)
                    .color(c.text_base),
            )
            .child(
                text(format!("{} · {}", issue.tracker_host, issue.origin))
                    .font(kit.ty.small)
                    .color(c.text_muted),
            ),
        kit,
    ));

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(body.pb(56.0))
}

fn aside_section(
    heading: &'static str,
    action: Option<&'static str>,
    on_action: Option<fn(&mut Window)>,
    content: El,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut head = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(text(heading).font(kit.ty.small_medium).color(c.text_faint));
    if let (Some(lbl), Some(cb)) = (action, on_action) {
        head = head.child(
            Button::new(lbl)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(cb)
                .build(kit),
        );
    }
    col().w_full().gap(5.0).child(head).child(content)
}

// ============================================================================
// VARIANT D — Command-Center Overlay Sheet (Settings/DiffSheet-style Modal)
// ============================================================================

pub(crate) fn view_overlay_sheet(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    let kit = &styles.kit;
    let c = &kit.c;
    let p = &window.issues_proto;

    let sheet_w = (window.layout_width - 48.0).clamp(340.0, 1080.0);
    let sheet_h = (window.viewport[1] - 72.0).clamp(360.0, 740.0);
    let narrow = sheet_w < 760.0;

    // Sheet header: Title + Origin + Saved Views pills + New Issue + Close
    let mut view_pills = row().gap(4.0).center_y().wrap();
    for preset in BuiltInPreset::ALL {
        let on = p.active_view == ActiveView::BuiltIn(preset);
        view_pills = view_pills.child(
            row()
                .px(8.0)
                .py(3.0)
                .radius(999.0)
                .fill(if on { c.bg_accent } else { c.bg_base })
                .border(1.0, if on { c.bg_accent } else { c.border_base })
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.apply_builtin(preset))
                .child(text(preset.label()).font(kit.ty.small_medium).color(if on {
                    c.text_contrast
                } else {
                    c.text_muted
                })),
        );
    }
    for sv in &p.saved_views {
        let on = matches!(&p.active_view, ActiveView::Saved(id) if id == &sv.id);
        let id = sv.id.clone();
        view_pills = view_pills.child(
            row()
                .px(8.0)
                .py(3.0)
                .radius(999.0)
                .fill(if on { c.bg_accent } else { c.bg_base })
                .border(1.0, if on { c.bg_accent } else { c.border_base })
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.apply_saved_view(&id))
                .child(
                    text(sv.name.clone())
                        .font(kit.ty.small_medium)
                        .color(if on { c.text_contrast } else { c.text_muted }),
                ),
        );
    }

    let header = row()
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(10.0)
        .center_y()
        .justify_between()
        .wrap()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            row()
                .gap(10.0)
                .center_y()
                .wrap()
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(icon(&ISSUES_ICON, 15.0).color(c.text_base))
                        .child(text("Issues").font(kit.ty.ui_medium).color(c.text_base)),
                )
                .child(view_pills),
        )
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    Button::new(p.origin_filter.label())
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.origin_filter = match w.issues_proto.origin_filter {
                                OriginFilter::Everywhere => OriginFilter::Local,
                                OriginFilter::Local => OriginFilter::Studio,
                                OriginFilter::Studio => OriginFilter::Everywhere,
                            };
                        })
                        .build(kit),
                )
                .child(
                    Button::new("+ New issue")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| w.issues_proto.open_create_issue())
                        .build(kit),
                )
                .child(
                    IconButton::new(kit.glyph.close)
                        .variant(IconButtonVariant::Ghost)
                        .label("Close issues")
                        .on_press(|w: &mut Window| {
                            super::set_variant(w, IssuesVariant::T3SplitCanvas);
                        })
                        .build(kit),
                ),
        );

    // Master list pane inside the sheet
    let mut master_rows = col().w_full().padding(10.0).gap(5.0);
    if let Some(banner) = degraded_banner(window, kit) {
        master_rows = master_rows.child(banner);
    }
    let visible = p.filtered_issues();
    if visible.is_empty() {
        master_rows = master_rows.child(empty_issues_box(kit));
    } else {
        for issue in visible {
            let selected = issue.id == p.selected_issue_id;
            master_rows = master_rows.child(issue_list_row(window, issue, selected, styles, false));
        }
    }
    if !p.loaded_more {
        master_rows = master_rows.child(
            Button::new("Load more")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| w.issues_proto.load_more_issues())
                .build(kit),
        );
    }

    let master_pane = col()
        .w(if narrow { sheet_w } else { 350.0 })
        .h_full()
        .min_h(0.0)
        .border_sides(
            [0.0, if narrow { 0.0 } else { 1.0 }, 0.0, 0.0],
            c.border_muted,
        )
        .child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(6.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
                .child(
                    row().grow(1.0).min_w(0.0).child(
                        text_input(&p.search, kit.ty.small)
                            .key("proto-d-search")
                            .label("Search issues")
                            .placeholder("Search issues…", c.text_faint)
                            .color(c.text_base)
                            .caret(c.text_base, kit.selection())
                            .w_full()
                            .px(8.0)
                            .py(5.0)
                            .radius(6.0)
                            .fill(c.bg_base)
                            .border(1.0, c.border_base)
                            .on_edit(|w: &mut Window| &mut w.issues_proto.search),
                    ),
                )
                .child(
                    Button::new(p.state_filter.label())
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.state_filter = match w.issues_proto.state_filter {
                                IssueStateFilter::Open => IssueStateFilter::Closed,
                                IssueStateFilter::Closed => IssueStateFilter::All,
                                IssueStateFilter::All => IssueStateFilter::Open,
                            };
                        })
                        .build(kit),
                ),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(master_rows),
        );

    let body = if narrow {
        if p.sheet_mobile_detail {
            issue_detail_view(
                window,
                styles,
                true,
                Some("← Inbox"),
                Some(|w: &mut Window| w.issues_proto.sheet_mobile_detail = false),
            )
        } else {
            master_pane
        }
    } else {
        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .child(master_pane)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .h_full()
                    .min_h(0.0)
                    .fill(c.bg_base)
                    .child(issue_detail_view(window, styles, true, None, None)),
            )
    };

    let sheet = kit.elevate(
        col()
            .key("proto-d-sheet")
            .role("dialog")
            .label("Issues browser sheet")
            .w(sheet_w)
            .h(sheet_h)
            .radius(12.0)
            .clip_rounded(12.0)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .child(header)
            .child(body),
        &kit.elevation.overlay,
    );

    layer.push(
        el().key("proto-d-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("proto-d-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .pb(56.0)
            .center()
            .child(sheet),
    );
}

// ============================================================================
// SHARED LIST / FILTER HELPERS
// ============================================================================

fn issue_list_row(
    window: &Window,
    issue: &MockIssue,
    selected: bool,
    styles: &Styles,
    wide_table: bool,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let id = issue.id.clone();

    let mut labels = row().gap(4.0).center_y().wrap();
    for l in issue.labels.iter().take(if wide_table { 3 } else { 2 }) {
        labels = labels.child(label_chip(
            l,
            window.issues_proto.label_color_index(l),
            styles,
        ));
    }

    let mut top = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .justify_between()
        .child(
            row()
                .gap(7.0)
                .center_y()
                .min_w(0.0)
                .grow(1.0)
                .child(
                    el().size(8.0, 8.0)
                        .radius(999.0)
                        .fill(state_color(issue.state_category, kit)),
                )
                .child(
                    text(issue.display_key.clone())
                        .font(kit.ty.mono)
                        .color(c.text_muted),
                )
                .child(
                    text(issue.title.clone())
                        .font(kit.ty.ui_medium)
                        .color(c.text_base)
                        .truncate()
                        .min_w(0.0),
                ),
        )
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(state_pill(&issue.state_name, issue.state_category, kit))
                .child(
                    text(issue.updated_label.clone())
                        .font(kit.ty.small)
                        .color(c.text_faint),
                ),
        );
    if !issue.writable {
        top = top.child(icon(&LOCK_ICON, 11.0).color(c.text_faint));
    }

    let mut sub = row().w_full().gap(6.0).center_y().wrap().child(
        text(issue.scope.clone())
            .font(kit.ty.small)
            .color(c.text_muted),
    );
    if let Some(badge) = origin_badge(&issue.origin, kit) {
        sub = sub.child(badge);
    }
    if !issue.assignees.is_empty() {
        sub = sub.child(
            text(format!("· @{}", issue.assignees[0]))
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    }
    if !issue.linked_prs.is_empty() {
        sub = sub.child(
            text(format!("· {} PR", issue.linked_prs.len()))
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    }
    if !issue.linked_sessions.is_empty() {
        sub = sub.child(
            text(format!("· {} session", issue.linked_sessions.len()))
                .font(kit.ty.small)
                .color(c.info.fg),
        );
    }
    let mut card = col()
        .key(format!("proto-issue-row-{id}"))
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(5.0)
        .radius(8.0)
        .fill(if selected { c.layer_02 } else { c.layer_01 })
        .border(
            1.0,
            if selected {
                c.border_strong
            } else {
                c.border_muted
            },
        )
        .cursor(Cursor::Pointer)
        .on_press(move |w: &mut Window| {
            w.issues_proto.select_issue(id.clone());
        })
        .child(top)
        .child(sub);
    if !issue.labels.is_empty() {
        card = card.child(labels);
    }
    card
}

fn state_segmented(window: &Window, kit: &Kit) -> El {
    let labels = ["Open", "Closed", "All"];
    let idx = IssueStateFilter::ALL
        .iter()
        .position(|s| *s == window.issues_proto.state_filter)
        .unwrap_or(0);
    SegmentedControl::new(&labels, Some(idx))
        .label("Issue state filter")
        .fit()
        .on_pick(|w: &mut Window, i, _| {
            if let Some(&st) = IssueStateFilter::ALL.get(i) {
                w.issues_proto.state_filter = st;
            }
        })
        .build(kit)
}

fn inline_filters_drawer(window: &Window, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let p = &window.issues_proto;

    let mut inv_row = row().gap(5.0).wrap().center_y();
    inv_row = inv_row.child(text("Involvement:").font(kit.ty.small).color(c.text_faint));
    for inv in InvolvementFilter::ALL {
        let on = p.involvement_filter == inv;
        inv_row = inv_row.child(
            row()
                .px(7.0)
                .py(2.0)
                .radius(999.0)
                .fill(if on { c.info.bg } else { c.bg_base })
                .border(1.0, if on { c.info.border } else { c.border_base })
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.involvement_filter = inv)
                .child(text(inv.label()).font(kit.ty.small).color(if on {
                    c.info.fg
                } else {
                    c.text_muted
                })),
        );
    }

    let mut lbl_row = row().gap(5.0).wrap().center_y();
    lbl_row = lbl_row.child(text("Label:").font(kit.ty.small).color(c.text_faint));
    for lbl in &p.available_labels {
        let on = p.label_filter.as_deref() == Some(lbl.name.as_str());
        let name = lbl.name.clone();
        lbl_row = lbl_row.child(
            row()
                .px(7.0)
                .py(2.0)
                .radius(999.0)
                .fill(if on { c.info.bg } else { c.bg_base })
                .border(1.0, if on { c.info.border } else { c.border_base })
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| {
                    w.issues_proto.label_filter =
                        if w.issues_proto.label_filter.as_deref() == Some(name.as_str()) {
                            None
                        } else {
                            Some(name.clone())
                        };
                })
                .child(text(lbl.name.clone()).font(kit.ty.small).color(if on {
                    c.info.fg
                } else {
                    c.text_muted
                })),
        );
    }

    let mut ws_row = row().gap(5.0).wrap().center_y();
    ws_row = ws_row.child(text("Workspaces:").font(kit.ty.small).color(c.text_faint));
    for ws in &p.scopes {
        if !ws.has_issues_enabled {
            continue;
        }
        let shown = !p.hide_workspaces.contains(&ws.id);
        let wid = ws.id.clone();
        ws_row = ws_row.child(
            row()
                .px(7.0)
                .py(2.0)
                .radius(6.0)
                .fill(if shown { c.layer_02 } else { c.bg_base })
                .border(1.0, c.border_base)
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.toggle_hide_workspace(&wid))
                .child(
                    text(format!("{} {}", if shown { "✓" } else { "○" }, ws.name))
                        .font(kit.ty.small)
                        .color(if shown { c.text_base } else { c.text_faint }),
                ),
        );
    }

    col()
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(state_segmented(window, kit))
                .child(
                    Button::new("Clear filters")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.apply_builtin(BuiltInPreset::AllOpen);
                            w.issues_proto.search = rune::TextEdit::new("");
                        })
                        .build(kit),
                ),
        )
        .child(inv_row)
        .child(lbl_row)
        .child(ws_row)
}

fn inline_saved_views_drawer(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let p = &window.issues_proto;

    let mut box_el = col()
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .radius(8.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base);

    let mut builtins = row().gap(5.0).wrap();
    for preset in BuiltInPreset::ALL {
        let on = p.active_view == ActiveView::BuiltIn(preset);
        builtins = builtins.child(
            Button::new(preset.label())
                .variant(if on {
                    ButtonVariant::Neutral
                } else {
                    ButtonVariant::Outline
                })
                .control_size(ControlSize::Mini)
                .on_press(move |w: &mut Window| w.issues_proto.apply_builtin(preset))
                .build(kit),
        );
    }
    box_el = box_el.child(builtins);

    for v in &p.saved_views {
        let on = matches!(&p.active_view, ActiveView::Saved(id) if id == &v.id);
        let vid = v.id.clone();
        let del = v.id.clone();
        box_el = box_el.child(
            row()
                .w_full()
                .px(8.0)
                .py(5.0)
                .radius(6.0)
                .fill(if on { c.layer_02 } else { c.bg_base })
                .justify_between()
                .center_y()
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.apply_saved_view(&vid))
                .child(
                    text(v.name.clone())
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                )
                .child(
                    Button::new("Delete")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Mini)
                        .on_press(move |w: &mut Window| w.issues_proto.delete_saved_view(&del))
                        .build(kit),
                ),
        );
    }

    box_el = box_el.child(
        row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                row().grow(1.0).min_w(0.0).child(
                    text_input(&p.new_view_name, kit.ty.small)
                        .placeholder("Name current filters to save view…", c.text_faint)
                        .color(c.text_base)
                        .caret(c.text_base, kit.selection())
                        .w_full()
                        .px(8.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(c.bg_base)
                        .border(1.0, c.border_base)
                        .on_edit(|w: &mut Window| &mut w.issues_proto.new_view_name),
                ),
            )
            .child(
                Button::new("Save view")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| w.issues_proto.save_current_view())
                    .build(kit),
            ),
    );
    box_el
}

fn compact_views_strip(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let p = &window.issues_proto;
    let mut strip = row().w_full().gap(5.0).wrap().center_y();
    for preset in BuiltInPreset::ALL {
        let on = p.active_view == ActiveView::BuiltIn(preset);
        strip = strip.child(
            row()
                .px(8.0)
                .py(3.0)
                .radius(999.0)
                .fill(if on { c.bg_accent } else { c.layer_01 })
                .border(1.0, c.border_base)
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.apply_builtin(preset))
                .child(text(preset.label()).font(kit.ty.small_medium).color(if on {
                    c.text_contrast
                } else {
                    c.text_muted
                })),
        );
    }
    for v in &p.saved_views {
        let on = matches!(&p.active_view, ActiveView::Saved(id) if id == &v.id);
        let id = v.id.clone();
        strip = strip.child(
            row()
                .px(8.0)
                .py(3.0)
                .radius(999.0)
                .fill(if on { c.bg_accent } else { c.layer_01 })
                .border(1.0, c.border_base)
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.issues_proto.apply_saved_view(&id))
                .child(text(v.name.clone()).font(kit.ty.small_medium).color(if on {
                    c.text_contrast
                } else {
                    c.text_muted
                })),
        );
    }
    strip
}

fn small_toggle_pill(
    label: impl Into<String>,
    active: bool,
    on_press: fn(&mut Window),
    kit: &Kit,
) -> El {
    let c = &kit.c;
    row()
        .px(7.0)
        .py(2.0)
        .radius(999.0)
        .fill(if active { c.info.bg } else { c.bg_base })
        .border(1.0, if active { c.info.border } else { c.border_base })
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(
            text(label.into())
                .font(if active {
                    kit.ty.small_medium
                } else {
                    kit.ty.small
                })
                .color(if active { c.info.fg } else { c.text_muted }),
        )
}

fn active_view_label(window: &Window) -> String {
    match &window.issues_proto.active_view {
        ActiveView::BuiltIn(p) => p.label().to_owned(),
        ActiveView::Saved(id) => window
            .issues_proto
            .saved_views
            .iter()
            .find(|v| &v.id == id)
            .map_or_else(|| "Saved view".to_owned(), |v| v.name.clone()),
    }
}

fn empty_issues_box(kit: &Kit) -> El {
    let c = &kit.c;
    col()
        .w_full()
        .py(36.0)
        .gap(8.0)
        .center()
        .child(icon(&ISSUES_ICON, 22.0).color(c.icon_muted))
        .child(
            text("No issues match these filters")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            Button::new("Reset filters")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.issues_proto.apply_builtin(BuiltInPreset::AllOpen);
                    w.issues_proto.search = rune::TextEdit::new("");
                    w.issues_proto.origin_filter = OriginFilter::Everywhere;
                })
                .build(kit),
        )
}
