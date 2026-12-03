//! Throwaway UI prototype for the desktop app's Usage Metrics view (compiled in debug/test only).
//!
//! Plan: Four radically different variants of the desktop Metrics view, mounted inside the real
//! desktop window (Sub-shape A) and switchable via the floating bottom bar or `←`/`→` keys
//! (`--scene prototype-metrics`, or directly `--scene prototype-metrics-a` / `b` / `c` / `d`).

pub(crate) mod charts;
pub(crate) mod data;
mod variant_a;
mod variant_b;
mod variant_c;
mod variant_d;

use rune::{Cursor, El, Icon, Key as RuneKey, KeyEvent, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};

use crate::composer::bare;
use crate::theme::Styles;
use crate::window::Window;

use data::{
    MetricsBreakdown, MetricsDataset, MetricsMeasure, MetricsRange, ModelViewMode, ToolsSort,
};

/// Bar-chart icon for the debug-only Sidebar footer entry point.
pub(crate) static METRICS_ICON: Icon = Icon {
    name: "shaman-prototype-metrics",
    view: 16.0,
    body: r#"<path d="M2.5 13.5h11M4.25 13.5V8.5M8 13.5V4.5M11.75 13.5V6.75" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

/// Left / right chevron icons for the floating prototype switcher bar.
static PREV_ICON: Icon = Icon {
    name: "shaman-proto-prev",
    view: 16.0,
    body: r#"<path d="M10 3.5L5.5 8l4.5 4.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

static NEXT_ICON: Icon = Icon {
    name: "shaman-proto-next",
    view: 16.0,
    body: r#"<path d="M6 3.5L10.5 8 6 12.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// The four structurally distinct UI variants being evaluated.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MetricsVariant {
    /// Flat continuous scroll in the main pane (no heavy cards, hairline dividers).
    #[default]
    A,
    /// Three-pane analytical workbench: lens tabs in main pane + live drill-down Inspector in Aside.
    B,
    /// Elevated modal command sheet over dimmed session with a left section rail.
    C,
    /// Visual-first Bento dashboard: hero chart + GPU donut ring + sparkline tiles + tabbed leaderboard.
    D,
}

impl MetricsVariant {
    pub(crate) const ALL: [Self; 4] = [Self::A, Self::B, Self::C, Self::D];

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::A => "Workspace canvas",
            Self::B => "Workbench split",
            Self::C => "Command sheet",
            Self::D => "Executive pulse",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|v| *v == self).unwrap_or(0)
    }

    pub(crate) fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub(crate) fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// Whether this variant takes over the main pane (as opposed to opening as a modal overlay).
    pub(crate) const fn uses_main_pane(self) -> bool {
        matches!(self, Self::A | Self::B | Self::D)
    }

    /// Whether this variant uses the Aside pane as its live drill-down Inspector.
    pub(crate) const fn uses_aside_inspector(self) -> bool {
        matches!(self, Self::B)
    }
}

/// Analytical lens tabs for Variant B (Workbench split).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum WorkbenchLens {
    #[default]
    Spending,
    Cadence,
    Reliability,
}

impl WorkbenchLens {
    pub(crate) const ALL: [Self; 3] = [Self::Spending, Self::Cadence, Self::Reliability];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Spending => "Spending",
            Self::Cadence => "Cadence",
            Self::Reliability => "Reliability",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|l| *l == self).unwrap_or(0)
    }
}

/// Left-rail section choices for Variant C (Command sheet).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SheetSection {
    #[default]
    Overview,
    Models,
    Workspaces,
    Schedule,
    Efficiency,
}

impl SheetSection {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Models => "Models",
            Self::Workspaces => "Workspaces",
            Self::Schedule => "Schedule",
            Self::Efficiency => "Tools & cache",
        }
    }
}

/// Composition ring dimension for Variant D (Executive pulse).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum RingDimension {
    #[default]
    Model,
    Provider,
    Workspace,
    Delegation,
}

impl RingDimension {
    pub(crate) const ALL: [Self; 4] = [
        Self::Model,
        Self::Provider,
        Self::Workspace,
        Self::Delegation,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Model => "Model",
            Self::Provider => "Provider",
            Self::Workspace => "Workspace",
            Self::Delegation => "Role",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|d| *d == self).unwrap_or(0)
    }
}

/// Leaderboard tab for Variant D (Executive pulse).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum LeaderboardTab {
    #[default]
    Sessions,
    Workspaces,
    Tools,
}

impl LeaderboardTab {
    pub(crate) const ALL: [Self; 3] = [Self::Sessions, Self::Workspaces, Self::Tools];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Sessions => "Top sessions",
            Self::Workspaces => "Workspaces",
            Self::Tools => "Tools",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }
}

/// Chart style toggle for Variant B.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ChartStyle {
    #[default]
    Area,
    Bars,
}

/// In-memory prototype state held on `Window`.
#[derive(Clone, Debug, Default)]
pub(crate) struct PrototypeMetricsState {
    pub(crate) open: bool,
    pub(crate) variant: MetricsVariant,
    pub(crate) range: MetricsRange,
    pub(crate) measure: MetricsMeasure,
    pub(crate) breakdown: MetricsBreakdown,
    pub(crate) model_view: ModelViewMode,
    pub(crate) tools_sort: ToolsSort,
    pub(crate) hidden_series: Vec<usize>,
    pub(crate) selected_bucket: Option<usize>,
    pub(crate) selected_heatmap: Option<(usize, usize)>,
    pub(crate) selected_duration_bin: Option<usize>,
    pub(crate) workbench_lens: WorkbenchLens,
    pub(crate) workbench_chart: ChartStyle,
    pub(crate) workbench_ring_delegation: bool,
    pub(crate) sheet_section: SheetSection,
    pub(crate) ring_dim: RingDimension,
    pub(crate) leaderboard_tab: LeaderboardTab,
    pub(crate) refresh_count: u32,
}

impl PrototypeMetricsState {
    pub(crate) fn open_variant(&mut self, variant: MetricsVariant) {
        self.open = true;
        self.variant = variant;
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
    }

    pub(crate) fn set_variant(&mut self, variant: MetricsVariant) {
        self.variant = variant;
    }

    pub(crate) fn set_range(&mut self, range: MetricsRange) {
        if self.range != range {
            self.range = range;
            self.selected_bucket = None;
            self.selected_heatmap = None;
            self.selected_duration_bin = None;
        }
    }

    pub(crate) fn set_measure(&mut self, measure: MetricsMeasure) {
        self.measure = measure;
    }

    pub(crate) fn set_breakdown(&mut self, breakdown: MetricsBreakdown) {
        if self.breakdown != breakdown {
            self.breakdown = breakdown;
            self.hidden_series.clear();
        }
    }

    pub(crate) fn set_model_view(&mut self, view: ModelViewMode) {
        if self.model_view != view {
            self.model_view = view;
            self.hidden_series.clear();
        }
    }

    pub(crate) fn toggle_series(&mut self, idx: usize) {
        if let Some(pos) = self.hidden_series.iter().position(|&i| i == idx) {
            self.hidden_series.remove(pos);
        } else {
            self.hidden_series.push(idx);
        }
    }

    pub(crate) fn toggle_bucket(&mut self, idx: usize) {
        self.selected_bucket = if self.selected_bucket == Some(idx) {
            None
        } else {
            Some(idx)
        };
    }

    pub(crate) fn toggle_heatmap_cell(&mut self, day: usize, hour: usize) {
        self.selected_heatmap = if self.selected_heatmap == Some((day, hour)) {
            None
        } else {
            Some((day, hour))
        };
    }

    pub(crate) fn toggle_tools_sort(&mut self) {
        self.tools_sort = match self.tools_sort {
            ToolsSort::Uses => ToolsSort::Failures,
            ToolsSort::Failures => ToolsSort::Uses,
        };
    }

    pub(crate) fn dataset(&self) -> MetricsDataset {
        data::dataset(self.range, self.measure, self.breakdown, self.model_view)
    }

    pub(crate) fn is_main_active(&self) -> bool {
        self.open && self.variant.uses_main_pane()
    }

    pub(crate) fn is_aside_active(&self) -> bool {
        self.open && self.variant.uses_aside_inspector()
    }

    pub(crate) fn is_overlay_active(&self) -> bool {
        self.open && !self.variant.uses_main_pane()
    }
}

/// Syncs Aside pane openness when switching variants so Variant B always reveals its live
/// Inspector while Variants A and D reclaim the full main width.
pub(crate) fn sync_panes_for_variant(window: &mut Window) {
    if !window.prototype_metrics.open {
        return;
    }
    match window.prototype_metrics.variant {
        MetricsVariant::A | MetricsVariant::D => {
            window.panes.aside.set_open(false);
        }
        MetricsVariant::B => {
            window.panes.aside.set_open(true);
        }
        MetricsVariant::C => {
            // Keep the underlying Session's Aside visible behind the modal scrim.
            window.panes.aside.set_open(true);
        }
    }
}

/// Sidebar footer icon button to open/close the metrics prototype interactively.
pub(crate) fn sidebar_button(window: &Window, kit: &Kit) -> El {
    let active = window.prototype_metrics.open;
    IconButton::new(&METRICS_ICON)
        .variant(if active {
            IconButtonVariant::Ghost
        } else {
            IconButtonVariant::GhostMuted
        })
        .control_size(ControlSize::Small)
        .label("Metrics prototype")
        .on_press(|w: &mut Window| {
            if w.prototype_metrics.open {
                w.prototype_metrics.close();
            } else {
                w.prototype_metrics
                    .open_variant(w.prototype_metrics.variant);
                sync_panes_for_variant(w);
            }
        })
        .build(kit)
        .key("sidebar-prototype-metrics")
        .help("Toggle metrics view prototype")
        .preserve_focus_on_press(true)
}

/// Handles `←` / `→` variant cycling and `Esc` closing while the metrics prototype is open
/// and no text field is focused.
pub(crate) fn handle_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !window.prototype_metrics.open {
        return false;
    }
    // Never steal arrows while typing in the sidebar search or composer.
    if window.sidebar.search.focused || window.composer.focused {
        return false;
    }
    if !bare(ev.mods) {
        return false;
    }
    match ev.key {
        RuneKey::Left => {
            if !tx.key_repeat() {
                let prev = window.prototype_metrics.variant.prev();
                window.prototype_metrics.set_variant(prev);
                sync_panes_for_variant(window);
            }
            true
        }
        RuneKey::Right => {
            if !tx.key_repeat() {
                let next = window.prototype_metrics.variant.next();
                window.prototype_metrics.set_variant(next);
                sync_panes_for_variant(window);
            }
            true
        }
        RuneKey::Escape => {
            if !tx.key_repeat() {
                if window.prototype_metrics.selected_bucket.is_some()
                    || window.prototype_metrics.selected_heatmap.is_some()
                    || window.prototype_metrics.selected_duration_bin.is_some()
                {
                    window.prototype_metrics.selected_bucket = None;
                    window.prototype_metrics.selected_heatmap = None;
                    window.prototype_metrics.selected_duration_bin = None;
                } else {
                    window.prototype_metrics.close();
                }
            }
            true
        }
        _ => false,
    }
}

/// Renders the active main-pane variant (`A`, `B`, or `D`) in place of the Transcript.
pub(crate) fn view_main(window: &Window, styles: &Styles) -> El {
    let data = window.prototype_metrics.dataset();
    match window.prototype_metrics.variant {
        MetricsVariant::A => variant_a::view(window, &data, styles),
        MetricsVariant::B => variant_b::view_main(window, &data, styles),
        MetricsVariant::D => variant_d::view(window, &data, styles),
        MetricsVariant::C => col().w_full().h_full(),
    }
}

/// Renders the live drill-down Inspector in the Aside pane for Variant B.
pub(crate) fn view_aside(window: &Window, styles: &Styles) -> El {
    let data = window.prototype_metrics.dataset();
    variant_b::view_inspector(window, &data, styles)
}

/// Renders the modal overlay sheet (Variant C) and the floating bottom-center Prototype Switcher
/// pill bar above every variant.
pub(crate) fn view_overlays(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    if !window.prototype_metrics.open {
        return;
    }
    let data = window.prototype_metrics.dataset();
    if window.prototype_metrics.variant == MetricsVariant::C {
        variant_c::view_overlay(window, &data, styles, layer);
    }
    layer.push(floating_switcher(window, &styles.kit));
}

/// High-contrast floating bottom-center prototype switcher bar (`← | A · Workspace canvas | →`).
/// Visually distinct from the app chrome so it is unmistakably a prototype evaluation harness.
fn floating_switcher(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let state = &window.prototype_metrics;
    let current = state.variant;

    let mut dots = row().gap(5.0).center_y();
    for v in MetricsVariant::ALL {
        let active = v == current;
        dots = dots.child(
            el().size(if active { 14.0 } else { 6.0 }, 6.0)
                .radius(999.0)
                .fill(if active {
                    c.text_inverse
                } else {
                    c.text_inverse.alpha(0.32)
                })
                .cursor(Cursor::Pointer)
                .help(format!("{} ({})", v.key(), v.name()))
                .on_press(move |w: &mut Window| {
                    w.prototype_metrics.set_variant(v);
                    sync_panes_for_variant(w);
                }),
        );
    }

    let arrow_btn =
        |glyph: &'static Icon, label: &'static str, step: fn(MetricsVariant) -> MetricsVariant| {
            el().size(26.0, 26.0)
                .radius(999.0)
                .center()
                .cursor(Cursor::Pointer)
                .role("button")
                .label(label)
                .help(label)
                .fill(c.text_inverse.alpha(0.10))
                .child(icon(glyph, 13.0).color(c.text_inverse))
                .on_press(move |w: &mut Window| {
                    let target = step(w.prototype_metrics.variant);
                    w.prototype_metrics.set_variant(target);
                    sync_panes_for_variant(w);
                })
        };

    let mut pill = row()
        .key("prototype-switcher")
        .gap(10.0)
        .px(10.0)
        .py(6.0)
        .center_y()
        .radius(999.0)
        .fill(c.bg_inverse)
        .border(1.0, c.text_inverse.alpha(0.18))
        .child(arrow_btn(
            &PREV_ICON,
            "Previous variant (←)",
            MetricsVariant::prev,
        ))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .px(4.0)
                .child(
                    text("PROTOTYPE")
                        .font(kit.ty.small_medium)
                        .color(c.text_inverse.alpha(0.55))
                        .nowrap(),
                )
                .child(
                    text(format!("{} ({})", current.key(), current.name()))
                        .key("prototype-switcher-label")
                        .font(kit.ty.ui_medium)
                        .color(c.text_inverse)
                        .nowrap(),
                )
                .child(dots),
        )
        .child(arrow_btn(
            &NEXT_ICON,
            "Next variant (→)",
            MetricsVariant::next,
        ));

    for shadow in kit.shadow_layers(&kit.elevation.overlay) {
        pill = pill.box_shadow(shadow);
    }

    // Floating bottom-center container: no `.hit()`, so clicks beside the pill pass through.
    row()
        .key("prototype-switcher-host")
        .pin(Some(0.0), None, Some(0.0), Some(16.0))
        .justify_center()
        .child(pill)
}

/// Helper for larger tabular-numeral display figures derived from a kit `TextStyle`.
pub(crate) fn display_font(base: TextStyle, size: f32, line_height: f32) -> TextStyle {
    TextStyle {
        size,
        line_height,
        features: "'tnum' 1",
        ..base
    }
}

/// Shared helper: formats the current Outlook label (e.g. "Local" or "studio").
pub(crate) fn outlook_label(window: &Window) -> String {
    match window.model.outlook().remote_name() {
        Some(remote) => remote.to_owned(),
        None => "Local".to_owned(),
    }
}
