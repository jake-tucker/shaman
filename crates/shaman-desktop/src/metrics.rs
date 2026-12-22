//! The desktop app's Usage Metrics view ("Workbench split").
//!
//! Uses the app's native three-pane architecture: the Sidebar remains on the left, the main pane
//! hosts three analytical lenses (`Spending`, `Cadence`, `Reliability`), and the right Aside pane
//! becomes a live Context & Drill-Down Inspector showing the period summary, interactive Share
//! donut (`Model`/`Provider`/`Workspace` vs `Role`), and Token mix — pivoting immediately to
//! inspect any clicked chart bucket or heatmap hour.
//!
//! Nothing updates live; opening, changing range/breakdown, or pressing Refresh reads fresh
//! reports from the machine chosen in the view itself via `RuntimeRequest::{ReadUsageMetrics,
//! ReadInsightsAndWorkspaces}`.

pub(crate) mod calendar;
pub(crate) mod charts;
pub(crate) mod report;
#[cfg(test)]
mod tests;
pub(crate) mod view;

use std::collections::{HashMap, HashSet};

use jiff::tz::TimeZone;
use rune::{El, Icon, Key as RuneKey, KeyEvent, Mods, Tx};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::metrics::{
    MetricsMachine, MetricsMeasure, MetricsRange, MetricsReadRefusal,
};
use shaman_client_model::remotes::{KnownRemotes, RemoteRenames};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{
    InsightsQuery, InsightsReport, Origin, SessionReference, SessionTimestamp,
    UsageMetricsBreakdown, UsageMetricsKey, UsageMetricsModelView, UsageMetricsQuery,
    UsageMetricsReport,
};
use uuid::Uuid;

use crate::composer::bare;
use crate::run::Ask;
use crate::window::Window;

use calendar::RangeBuckets;
use report::{Heatmap, SeriesId, WorkspaceRow};

/// How many top-cost sessions the desktop view requests from the Server.
const TOP_SESSIONS: usize = 8;

/// Element key for the Sidebar footer's Metrics toggle button.
pub(crate) const METRICS_BUTTON_KEY: &str = "sidebar-metrics";

/// Bar-chart icon drawn in the Sidebar footer beside the Settings gear (1pt stroke).
pub(crate) static METRICS_ICON: Icon = Icon {
    name: "shaman-metrics",
    view: 16.0,
    body: r#"<path d="M2.5 13.5h11M4.25 13.5V8.5M8 13.5V4.5M11.75 13.5V6.75" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

/// The three analytical lenses in the main pane's top bar.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MetricsLens {
    #[default]
    Spending,
    Cadence,
    Reliability,
}

impl MetricsLens {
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

/// Chart style toggle on the Spending lens.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ChartStyle {
    #[default]
    Area,
    Bars,
}

/// Sort order for the Tools used table on the Reliability lens.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ToolsSort {
    #[default]
    Uses,
    Failures,
}

/// What the Spending / Usage report slot currently holds for the view's machine.
pub(crate) enum UsageContent<'a> {
    Reading,
    Refused(&'a MetricsReadRefusal),
    Report {
        buckets: &'a RangeBuckets,
        report: &'a UsageMetricsReport,
    },
}

/// What the Insights report slot currently holds for the view's machine and range.
pub(crate) enum InsightsContent<'a> {
    Reading,
    Refused(&'a MetricsReadRefusal),
    Report(&'a KeptInsights),
}

/// What the Workspaces-by-cost slot currently holds for the view's machine and range.
pub(crate) enum WorkspacesContent<'a> {
    Reading,
    Refused(&'a MetricsReadRefusal),
    Rows(&'a [WorkspaceRow]),
}

/// Pre-loaded reports bundle handed to [`MetricsView::pose_reports`] by scenes and tests.
#[cfg(any(debug_assertions, test))]
pub(crate) struct PosedMetricsReports {
    pub(crate) origin: Origin,
    pub(crate) range: MetricsRange,
    pub(crate) buckets: RangeBuckets,
    pub(crate) usage: UsageMetricsReport,
    pub(crate) insights: InsightsReport,
    pub(crate) workspaces: Vec<WorkspaceRow>,
}

/// Cached Insights report with its UTC quarter-hours already folded into the reader's local week.
#[derive(Clone, Debug)]
pub(crate) struct KeptInsights {
    pub(crate) report: InsightsReport,
    pub(crate) heatmap: Heatmap,
}

#[derive(Clone, Debug)]
struct KeptWorkspaces {
    rows: Vec<WorkspaceRow>,
    holds_untimed: bool,
}

#[derive(Clone, Debug)]
enum AskedUsage {
    /// Zero-bucket probe asking the Server for `earliest_at` before cutting `AllTime` buckets.
    EarliestWork,
    Range(RangeBuckets),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum EarliestWork {
    #[default]
    Unknown,
    Untimed,
    At(SessionTimestamp),
}

impl From<Option<SessionTimestamp>> for EarliestWork {
    fn from(earliest: Option<SessionTimestamp>) -> Self {
        earliest.map_or(Self::Untimed, Self::At)
    }
}

#[derive(Clone, Debug)]
struct AskedRange<C> {
    request_id: Uuid,
    origin: Origin,
    range: MetricsRange,
    context: C,
}

#[derive(Clone, Debug)]
struct RangeReads<T, C = ()> {
    asked: Option<AskedRange<C>>,
    kept: HashMap<MetricsRange, (Origin, T)>,
    refused: Option<(Origin, MetricsRange, MetricsReadRefusal)>,
}

impl<T, C> Default for RangeReads<T, C> {
    fn default() -> Self {
        Self {
            asked: None,
            kept: HashMap::new(),
            refused: None,
        }
    }
}

impl<T, C> RangeReads<T, C> {
    fn kept(&self, origin: &Origin, range: MetricsRange) -> Option<&T> {
        self.kept
            .get(&range)
            .filter(|(read_from, _)| read_from == origin)
            .map(|(_, value)| value)
    }

    fn is_reading(&self, origin: &Origin, range: MetricsRange) -> bool {
        self.asked
            .as_ref()
            .is_some_and(|a| a.origin == *origin && a.range == range)
    }

    fn refusal(&self, origin: &Origin, range: MetricsRange) -> Option<&MetricsReadRefusal> {
        self.refused
            .as_ref()
            .filter(|(o, r, _)| o == origin && *r == range)
            .map(|(_, _, refusal)| refusal)
    }

    fn ask(&mut self, origin: Origin, range: MetricsRange, context: C) -> Uuid {
        let request_id = Uuid::new_v4();
        self.asked = Some(AskedRange {
            request_id,
            origin,
            range,
            context,
        });
        self.refused = None;
        request_id
    }

    fn awaits(&self, request_id: Uuid) -> bool {
        self.asked
            .as_ref()
            .is_some_and(|a| a.request_id == request_id)
    }

    fn receive<A>(
        &mut self,
        request_id: Uuid,
        result: Result<A, MetricsReadRefusal>,
        keep: impl FnOnce(A, C) -> T,
    ) -> bool {
        if !self.awaits(request_id) {
            return false;
        }
        let asked = self.asked.take().expect("awaited read");
        match result {
            Ok(answer) => {
                let value = keep(answer, asked.context);
                self.kept.insert(asked.range, (asked.origin, value));
            }
            Err(refusal) => {
                self.refused = Some((asked.origin, asked.range, refusal));
            }
        }
        true
    }

    fn stop_awaiting(&mut self) {
        self.asked = None;
    }

    fn forget_all(&mut self) {
        self.kept.clear();
        self.refused = None;
    }

    /// Drops every cached range except `keep`, leaving `keep` visible while a refresh is in flight.
    fn forget_all_but(&mut self, keep: MetricsRange) {
        self.kept.retain(|&range, _| range == keep);
        self.refused = None;
    }

    fn rename_origins(&mut self, renames: &RemoteRenames) {
        for (origin, _) in self.kept.values_mut() {
            renames.apply_origin(origin);
        }
        if let Some(asked) = &mut self.asked {
            renames.apply_origin(&mut asked.origin);
        }
        if let Some((origin, _, _)) = &mut self.refused {
            renames.apply_origin(origin);
        }
    }
}

/// Complete per-window state for the desktop Usage Metrics view.
#[derive(Clone, Debug, Default)]
pub(crate) struct MetricsView {
    pub(crate) open: bool,
    /// The machine whose figures alone the view holds.
    machine: MetricsMachine,
    /// Whether the menu of machines stands open.
    pub(crate) choosing_machine: bool,
    pub(crate) lens: MetricsLens,
    pub(crate) range: MetricsRange,
    pub(crate) measure: MetricsMeasure,
    pub(crate) breakdown: UsageMetricsBreakdown,
    pub(crate) model_view: UsageMetricsModelView,
    pub(crate) chart_style: ChartStyle,
    /// When true, the Inspector's Share donut displays Delegation by role instead of the active
    /// breakdown (`Model` / `Provider` / `Workspace`).
    pub(crate) ring_delegation: bool,
    pub(crate) tools_sort: ToolsSort,

    // Usage report read state.
    asked_usage: Option<(Uuid, Origin, AskedUsage)>,
    shown_usage: Option<(Origin, RangeBuckets, UsageMetricsReport)>,
    usage_refusal: Option<(Origin, MetricsReadRefusal)>,
    earliest: EarliestWork,

    // Insights + Workspaces cached per range.
    insights: RangeReads<KeptInsights, TimeZone>,
    workspaces: RangeReads<KeptWorkspaces>,

    // Interactive selections & filters.
    pub(crate) hidden_series: HashSet<SeriesId>,
    pub(crate) kept_apart: Option<UsageMetricsKey>,
    solo_on_land: Option<SeriesId>,
    pub(crate) selected_bucket: Option<usize>,
    pub(crate) selected_heatmap: Option<(usize, usize)>,
    pub(crate) selected_duration_bin: Option<usize>,

    /// Optional timezone override used by scenes and deterministic tests; defaults to system tz.
    #[cfg(any(debug_assertions, test))]
    pub(crate) zone_override: Option<TimeZone>,
}

impl MetricsView {
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn time_zone(&self) -> TimeZone {
        #[cfg(any(debug_assertions, test))]
        if let Some(zone) = &self.zone_override {
            return zone.clone();
        }
        TimeZone::system()
    }

    /// Whether nothing of its machine's usage is held, refused or on its way.
    fn holds_nothing(&self) -> bool {
        !self.is_reading_usage(self.machine())
            && matches!(self.usage_content(self.machine()), UsageContent::Reading)
    }

    /// Current Usage report standing for `machine`.
    pub(crate) fn usage_content(&self, machine: &Origin) -> UsageContent<'_> {
        if let Some((origin, buckets, report)) = &self.shown_usage
            && origin == machine
        {
            return UsageContent::Report { buckets, report };
        }
        if let Some((origin, refusal)) = &self.usage_refusal
            && origin == machine
        {
            return UsageContent::Refused(refusal);
        }
        UsageContent::Reading
    }

    /// Refusal of a refresh while an older Usage report is still displayed.
    pub(crate) fn stale_usage_refusal(&self, machine: &Origin) -> Option<&MetricsReadRefusal> {
        matches!(self.usage_content(machine), UsageContent::Report { .. })
            .then(|| {
                self.usage_refusal
                    .as_ref()
                    .filter(|(origin, _)| origin == machine)
                    .map(|(_, refusal)| refusal)
            })
            .flatten()
    }

    pub(crate) fn is_reading_usage(&self, machine: &Origin) -> bool {
        self.asked_usage
            .as_ref()
            .is_some_and(|(_, origin, _)| origin == machine)
    }

    /// Current Insights standing for `machine` and the active range.
    pub(crate) fn insights_content(&self, machine: &Origin) -> InsightsContent<'_> {
        if let Some(kept) = self.insights.kept(machine, self.range) {
            return InsightsContent::Report(kept);
        }
        if let Some(refusal) = self.insights.refusal(machine, self.range) {
            return InsightsContent::Refused(refusal);
        }
        InsightsContent::Reading
    }

    pub(crate) fn stale_insights_refusal(&self, machine: &Origin) -> Option<&MetricsReadRefusal> {
        self.insights
            .kept(machine, self.range)
            .and_then(|_| self.insights.refusal(machine, self.range))
    }

    pub(crate) fn is_reading_insights(&self, machine: &Origin) -> bool {
        self.insights.is_reading(machine, self.range)
    }

    /// Current Workspaces-by-cost standing for `machine` and the active range.
    pub(crate) fn workspaces_content(&self, machine: &Origin) -> WorkspacesContent<'_> {
        if let Some(kept) = self.workspaces.kept(machine, self.range) {
            return WorkspacesContent::Rows(&kept.rows);
        }
        if let Some(refusal) = self.workspaces.refusal(machine, self.range) {
            return WorkspacesContent::Refused(refusal);
        }
        WorkspacesContent::Reading
    }

    /// Whether `AllTime` holds turns stored before Shaman timed turns (shown as a note).
    pub(crate) fn has_untimed_turns(&self, machine: &Origin) -> bool {
        if self.range != MetricsRange::AllTime {
            return false;
        }
        let from_usage = self
            .shown_usage
            .as_ref()
            .filter(|(o, _, _)| o == machine)
            .is_some_and(|(_, _, r)| report::holds_anything(&r.untimed.total));
        let from_ws = self
            .workspaces
            .kept(machine, self.range)
            .is_some_and(|w| w.holds_untimed);
        from_usage || from_ws
    }

    /// Poses a pre-loaded report bundle for scenes and tests with no Server behind them.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_reports(&mut self, posed: PosedMetricsReports, zone: &TimeZone) {
        self.open = true;
        self.range = posed.range;
        self.asked_usage = None;
        self.usage_refusal = None;
        self.earliest = EarliestWork::from(posed.usage.earliest_at);
        self.shown_usage = Some((posed.origin.clone(), posed.buckets, posed.usage));
        let heatmap = Heatmap::fold(&posed.insights.quarter_hours, zone);
        self.insights.kept.insert(
            posed.range,
            (
                posed.origin.clone(),
                KeptInsights {
                    report: posed.insights,
                    heatmap,
                },
            ),
        );
        self.workspaces.kept.insert(
            posed.range,
            (
                posed.origin,
                KeptWorkspaces {
                    rows: posed.workspaces,
                    holds_untimed: false,
                },
            ),
        );
    }

    /// Poses a refused/failed usage read for error-state scenes and tests.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_refusal(
        &mut self,
        origin: Origin,
        range: MetricsRange,
        refusal: MetricsReadRefusal,
    ) {
        self.open = true;
        self.range = range;
        self.asked_usage = None;
        self.shown_usage = None;
        self.usage_refusal = Some((origin, refusal));
    }

    fn forget_usage(&mut self) {
        self.asked_usage = None;
        self.shown_usage = None;
        self.usage_refusal = None;
        self.selected_bucket = None;
        self.hidden_series.clear();
        self.kept_apart = None;
        self.solo_on_land = None;
    }

    pub(crate) fn toggle_bucket(&mut self, idx: usize) {
        self.selected_heatmap = None;
        self.selected_bucket = if self.selected_bucket == Some(idx) {
            None
        } else {
            Some(idx)
        };
    }

    pub(crate) fn toggle_heatmap(&mut self, day: usize, hour: usize) {
        self.selected_bucket = None;
        self.selected_heatmap = if self.selected_heatmap == Some((day, hour)) {
            None
        } else {
            Some((day, hour))
        };
    }

    pub(crate) fn toggle_duration_bin(&mut self, idx: usize) {
        self.selected_duration_bin = if self.selected_duration_bin == Some(idx) {
            None
        } else {
            Some(idx)
        };
    }

    pub(crate) fn clear_selections(&mut self) {
        self.selected_bucket = None;
        self.selected_heatmap = None;
        self.selected_duration_bin = None;
    }

    pub(crate) fn clear_in_flight(&mut self) {
        self.asked_usage = None;
        self.insights.stop_awaiting();
        self.workspaces.stop_awaiting();
    }

    /// The machine whose Server the view reads.
    pub(crate) fn machine(&self) -> &Origin {
        self.machine.origin()
    }

    /// Reads `machine` from now on where it is offered, answering whether that changed it, so that it must be read anew.
    fn choose_machine(&mut self, machine: Origin, remotes: &KnownRemotes) -> bool {
        let moved = self.machine.choose(machine, remotes);
        if moved {
            self.leave_machine_figures();
        }
        moved
    }

    /// Falls back to this machine where the view read `origin`, whose Pairing ended, and closes the menu offering it.
    pub(crate) fn leave_machine(&mut self, origin: &Origin) {
        self.choosing_machine = false;
        if self.machine.leave(origin) {
            self.leave_machine_figures();
        }
    }

    /// Lets go of every figure, and every read awaited, of the machine just left, which must not stand under another's
    /// name. When All time begins is the machine's now read to say.
    fn leave_machine_figures(&mut self) {
        self.forget_usage();
        self.clear_selections();
        self.clear_in_flight();
        self.earliest = EarliestWork::Unknown;
        self.insights.forget_all();
        self.workspaces.forget_all();
    }

    /// Says why the view's machine could not be read, beside any figures of its already shown.
    fn refuse(&mut self, refusal: MetricsReadRefusal) {
        self.clear_in_flight();
        let machine = self.machine().clone();
        self.insights.refused = Some((machine.clone(), self.range, refusal.clone()));
        self.workspaces.refused = Some((machine.clone(), self.range, refusal.clone()));
        self.usage_refusal = Some((machine, refusal));
    }

    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        self.machine.rename_origins(renames);
        if let Some((_, origin, _)) = &mut self.asked_usage {
            renames.apply_origin(origin);
        }
        if let Some((origin, _, _)) = &mut self.shown_usage {
            renames.apply_origin(origin);
        }
        if let Some((origin, _)) = &mut self.usage_refusal {
            renames.apply_origin(origin);
        }
        self.insights.rename_origins(renames);
        self.workspaces.rename_origins(renames);
    }

    /// Builds a `ReadUsageMetrics` request for the current choices, updating awaited state.
    fn ask_usage(&mut self, origin: Origin, now: SessionTimestamp, zone: &TimeZone) -> Option<Ask> {
        let earliest = match self.earliest {
            EarliestWork::Unknown if self.range == MetricsRange::AllTime => {
                let request_id = Uuid::new_v4();
                self.asked_usage = Some((request_id, origin.clone(), AskedUsage::EarliestWork));
                self.usage_refusal = None;
                return Some(Ask::Runtime(RuntimeRequest::ReadUsageMetrics {
                    request_id,
                    origin,
                    query: UsageMetricsQuery {
                        buckets: Vec::new(),
                        breakdown: self.breakdown,
                        model_view: self.model_view,
                        comparison: None,
                        top_sessions: 0,
                    },
                }));
            }
            EarliestWork::At(ts) => Some(ts),
            EarliestWork::Unknown | EarliestWork::Untimed => None,
        };

        let Some(buckets) = calendar::resolve(self.range, now, zone, earliest) else {
            self.usage_refusal = Some((
                origin,
                MetricsReadRefusal::Failed(
                    "The clock reads a moment the calendar cannot place".to_owned(),
                ),
            ));
            return None;
        };

        let query = UsageMetricsQuery {
            buckets: buckets.buckets.iter().map(|b| b.interval).collect(),
            breakdown: self.breakdown,
            model_view: self.model_view,
            comparison: buckets.comparison,
            top_sessions: TOP_SESSIONS,
        };
        let request_id = Uuid::new_v4();
        self.asked_usage = Some((request_id, origin.clone(), AskedUsage::Range(buckets)));
        self.usage_refusal = None;
        Some(Ask::Runtime(RuntimeRequest::ReadUsageMetrics {
            request_id,
            origin,
            query,
        }))
    }

    /// Builds a `ReadInsightsAndWorkspaces` request for the current range when missing or forced.
    fn ask_insights_and_workspaces(
        &mut self,
        origin: Origin,
        now: SessionTimestamp,
        zone: &TimeZone,
        force: bool,
    ) -> Option<Ask> {
        if !force
            && self.insights.kept(&origin, self.range).is_some()
            && self.workspaces.kept(&origin, self.range).is_some()
        {
            return None;
        }
        let Some(interval) = calendar::span(self.range, now, zone) else {
            let refusal = MetricsReadRefusal::Failed(
                "The clock reads a moment the calendar cannot place".to_owned(),
            );
            self.insights.refused = Some((origin.clone(), self.range, refusal.clone()));
            self.workspaces.refused = Some((origin, self.range, refusal));
            return None;
        };
        let request_id = self.insights.ask(origin.clone(), self.range, zone.clone());
        let workspaces_request_id = self.workspaces.ask(origin.clone(), self.range, ());
        Some(Ask::Runtime(RuntimeRequest::ReadInsightsAndWorkspaces {
            request_id,
            origin,
            query: InsightsQuery { interval },
            workspaces_request_id,
            workspaces: UsageMetricsQuery {
                buckets: vec![interval],
                breakdown: UsageMetricsBreakdown::Workspace,
                model_view: UsageMetricsModelView::default(),
                comparison: None,
                top_sessions: 0,
            },
        }))
    }
}

/// Sidebar footer icon button opening or closing the Metrics view.
pub(crate) fn sidebar_button(window: &Window, kit: &Kit) -> El {
    let active = window.metrics.is_open();
    IconButton::new(&METRICS_ICON)
        .variant(if active {
            IconButtonVariant::Ghost
        } else {
            IconButtonVariant::GhostMuted
        })
        .control_size(ControlSize::Small)
        .label("Show metrics")
        .on_press(|w: &mut Window, tx: &mut Tx| {
            if w.metrics.is_open() {
                w.close_metrics(tx);
            } else {
                w.open_metrics();
            }
        })
        .build(kit)
        .key(METRICS_BUTTON_KEY)
        .help(if active {
            "Close metrics"
        } else {
            "Show usage metrics"
        })
        .preserve_focus_on_press(true)
}

impl Window {
    /// Opens the Metrics view on the machine it was left on, reveals the Aside inspector pane, and asks
    /// the Server for both the Usage Metrics report and the Insights + Workspaces reports.
    pub(crate) fn open_metrics(&mut self) {
        self.close_issues_quietly();
        self.close_network_map_quietly();
        self.metrics.open = true;
        self.metrics.lens = MetricsLens::Spending;
        self.metrics.forget_usage();
        self.metrics.insights.forget_all();
        self.metrics.workspaces.forget_all();
        self.metrics.clear_selections();
        self.metrics.earliest = EarliestWork::Unknown;
        self.composer.focused = false;
        self.sidebar.search.focused = false;
        self.panes.lend_aside_whatever_the_room();

        let asks = self.ask_metrics_reads(true);
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Closes the Metrics view and restores the Aside pane without moving keyboard focus.
    pub(crate) fn close_metrics_quietly(&mut self) {
        if !self.metrics.open {
            return;
        }
        self.metrics.open = false;
        self.metrics.choosing_machine = false;
        self.metrics.clear_in_flight();
        self.panes.return_aside();
    }

    /// Closes the Metrics view, restores the Aside pane to its prior open/closed state, and
    /// returns focus to the main view's foot.
    pub(crate) fn close_metrics(&mut self, tx: &mut Tx) {
        if !self.metrics.open {
            return;
        }
        self.close_metrics_quietly();
        self.focus_main_foot(tx);
    }

    /// Re-reads all metrics reports for the current range and breakdown (keeping existing figures
    /// visible until fresh answers arrive).
    pub(crate) fn refresh_metrics(&mut self) {
        if !self.metrics.open {
            return;
        }
        let range = self.metrics.range;
        self.metrics.insights.forget_all_but(range);
        self.metrics.workspaces.forget_all_but(range);
        let asks = self.ask_metrics_reads(true);
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Reads `machine` where the view offers it and that changed the one it reads.
    pub(crate) fn choose_metrics_machine(&mut self, machine: Origin) {
        self.metrics.choosing_machine = false;
        if !self.metrics.choose_machine(machine, self.model.remotes()) {
            return;
        }
        let asks = self.ask_metrics_reads(true);
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Reads the machine after the view's, the last turning back to the first.
    pub(crate) fn choose_next_metrics_machine(&mut self) {
        let next = self.metrics.machine.next(self.model.remotes());
        self.choose_metrics_machine(next);
    }

    /// Changes the active time range across both main lenses and the Inspector, reading fresh data.
    pub(crate) fn choose_metrics_range(&mut self, range: MetricsRange) {
        if self.metrics.range == range {
            return;
        }
        self.metrics.range = range;
        self.metrics.forget_usage();
        self.metrics.clear_selections();
        let asks = self.ask_metrics_reads(false);
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Changes the plotted measure (`Cost` / `Tokens` / `Sessions`) without re-querying the Server.
    pub(crate) fn choose_metrics_measure(&mut self, measure: MetricsMeasure) {
        self.metrics.measure = measure;
    }

    /// Changes the breakdown (`Model` / `Provider` / `Workspace`) and reads a fresh Usage report.
    pub(crate) fn choose_metrics_breakdown(&mut self, breakdown: UsageMetricsBreakdown) {
        if self.metrics.breakdown == breakdown {
            return;
        }
        self.metrics.breakdown = breakdown;
        self.metrics.forget_usage();
        let asks = self.ask_usage_only();
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Switches `Selected` vs `Actual` model attribution under the `Model` breakdown.
    pub(crate) fn choose_metrics_model_view(&mut self, view: UsageMetricsModelView) {
        if self.metrics.breakdown != UsageMetricsBreakdown::Model || self.metrics.model_view == view
        {
            return;
        }
        self.metrics.model_view = view;
        self.metrics.forget_usage();
        let asks = self.ask_usage_only();
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Switches the main-pane lens (`Spending` / `Cadence` / `Reliability`), requesting Insights
    /// if missing.
    pub(crate) fn choose_metrics_lens(&mut self, lens: MetricsLens) {
        if self.metrics.lens != lens {
            self.metrics.lens = lens;
            self.metrics.clear_selections();
        }
        let asks = self.ask_insights_only(false);
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Toggles visibility of a series in the Spending chart.
    pub(crate) fn toggle_metrics_series(&mut self, id: SeriesId) {
        if !self.metrics.hidden_series.remove(&id) {
            self.metrics.hidden_series.insert(id);
        }
    }

    /// Drills into a single Workspace from Cadence -> Spending, showing that Workspace alone.
    pub(crate) fn drill_metrics_workspace(&mut self, key: UsageMetricsKey) {
        let need_read = self.metrics.breakdown != UsageMetricsBreakdown::Workspace
            || self.metrics.shown_usage.is_none();
        self.metrics.lens = MetricsLens::Spending;
        self.metrics.breakdown = UsageMetricsBreakdown::Workspace;
        self.metrics.ring_delegation = false;
        if need_read {
            self.metrics.forget_usage();
            self.metrics.kept_apart = Some(key.clone());
            self.metrics.solo_on_land = Some(SeriesId::Key(key));
            let asks = self.ask_usage_only();
            if !asks.is_empty() {
                self.reply(asks);
            }
        } else {
            self.metrics.kept_apart = Some(key.clone());
            self.solo_series_now(SeriesId::Key(key));
        }
    }

    fn solo_series_now(&mut self, target: SeriesId) {
        let Some((_, _, report)) = &self.metrics.shown_usage else {
            return;
        };
        let series = report::build_series(
            report,
            self.metrics.measure,
            self.metrics.kept_apart.as_ref(),
        );
        if series.iter().any(|s| s.id == target) {
            self.metrics.hidden_series = series
                .into_iter()
                .map(|s| s.id)
                .filter(|id| *id != target)
                .collect();
        }
    }

    /// Opens one of the top-cost sessions from the Spending ledger and closes Metrics.
    pub(crate) fn open_metrics_session(
        &mut self,
        session_id: shaman_protocol::SessionId,
        tx: &mut Tx,
    ) {
        let origin = self.metrics.machine().clone();
        self.close_metrics(tx);
        self.open_session(SessionReference::new(origin, session_id));
    }

    /// Handles a `RuntimeEvent::UsageMetricsRead` answer (either overview or Workspaces panel).
    pub(crate) fn take_usage_metrics_read(
        &mut self,
        request_id: Uuid,
        result: Result<UsageMetricsReport, MetricsReadRefusal>,
    ) -> Vec<Ask> {
        if self.metrics.workspaces.awaits(request_id) {
            self.metrics
                .workspaces
                .receive(request_id, result, |report, ()| {
                    let holds_untimed = report::holds_anything(&report.untimed.total);
                    KeptWorkspaces {
                        rows: report::workspace_rows(&report),
                        holds_untimed,
                    }
                });
            return Vec::new();
        }
        let awaits = self
            .metrics
            .asked_usage
            .as_ref()
            .is_some_and(|(id, _, _)| *id == request_id);
        if !awaits {
            return Vec::new();
        }
        let (_, origin, asked) = self.metrics.asked_usage.take().expect("awaited usage read");
        match result {
            Ok(report) => {
                self.metrics.earliest = EarliestWork::from(report.earliest_at);
                self.metrics.usage_refusal = None;
                match asked {
                    AskedUsage::EarliestWork => {
                        return self.ask_usage_only();
                    }
                    AskedUsage::Range(buckets) => {
                        self.metrics.shown_usage = Some((origin, buckets, report));
                        if let Some(target) = self.metrics.solo_on_land.take() {
                            self.solo_series_now(target);
                        }
                    }
                }
            }
            Err(refusal) => {
                self.metrics.usage_refusal = Some((origin, refusal));
            }
        }
        Vec::new()
    }

    /// Handles a `RuntimeEvent::InsightsRead` answer.
    pub(crate) fn take_insights_read(
        &mut self,
        request_id: Uuid,
        result: Result<InsightsReport, MetricsReadRefusal>,
    ) {
        self.metrics
            .insights
            .receive(request_id, result, |report, zone| {
                let heatmap = Heatmap::fold(&report.quarter_hours, &zone);
                KeptInsights { report, heatmap }
            });
    }

    /// Handles keyboard input while Metrics is open (`Esc` clears active selection or closes;
    /// `r` refreshes and `O` reads the next machine when no input field is focused).
    pub(crate) fn handle_metrics_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.metrics.open || self.window_covered() {
            return false;
        }
        if self.sidebar.search.focused {
            return false;
        }
        let unshifted = Mods {
            shift: false,
            ..ev.mods
        };
        if bare(unshifted) && matches!(&ev.key, RuneKey::Text(t) if t == "O") {
            if !tx.key_repeat() {
                self.run_command(SemanticCommandId::MetricsMachineNext, tx);
            }
            return true;
        }
        if !bare(ev.mods) {
            return false;
        }
        match &ev.key {
            RuneKey::Escape => {
                if !tx.key_repeat() {
                    if self.metrics.selected_bucket.is_some()
                        || self.metrics.selected_heatmap.is_some()
                        || self.metrics.selected_duration_bin.is_some()
                    {
                        self.metrics.clear_selections();
                    } else {
                        self.close_metrics(tx);
                    }
                }
                true
            }
            RuneKey::Text(t) if t == "r" => {
                if !tx.key_repeat() {
                    self.refresh_metrics();
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn ask_metrics_reads(&mut self, force_insights: bool) -> Vec<Ask> {
        let origin = self.metrics.machine().clone();
        if !self.may_read_metrics() {
            return Vec::new();
        }
        let now = self.session_clock.now();
        let zone = self.metrics.time_zone();
        let mut asks = Vec::new();
        if let Some(ask) = self.metrics.ask_usage(origin.clone(), now, &zone) {
            asks.push(ask);
        }
        if let Some(ask) =
            self.metrics
                .ask_insights_and_workspaces(origin, now, &zone, force_insights)
        {
            asks.push(ask);
        }
        asks
    }

    /// Whether the view's machine can be read now: one that does not let this side read its metrics says so itself as
    /// it is drawn, and one out of reach is refused here.
    fn may_read_metrics(&mut self) -> bool {
        let machine = self.metrics.machine();
        if self.model.why_metrics_not_allowed(machine).is_some() {
            return false;
        }
        let Some(refusal) = self.model.connection().unreachable_refusal(machine) else {
            return true;
        };
        self.metrics.refuse(MetricsReadRefusal::Failed(refusal));
        false
    }

    /// The reads the open view needs where it holds nothing of its machine and awaits none: as the machine it read
    /// gave way to this one, or came to allow them.
    pub(crate) fn owed_metrics_reads(&mut self) -> Vec<Ask> {
        if self.metrics.is_open() && self.metrics.holds_nothing() {
            self.ask_metrics_reads(true)
        } else {
            Vec::new()
        }
    }

    /// The machine the open view reads, where it is out of reach.
    pub(crate) fn metrics_machine_out_of_reach(&self) -> Option<Origin> {
        let machine = self.metrics.machine();
        (self.metrics.is_open() && self.model.connection().is_unreachable(machine))
            .then(|| machine.clone())
    }

    /// The reads the open view makes again where its machine was `out_of_reach` before the event just taken and answers
    /// since it, whatever it holds or was refused.
    pub(crate) fn metrics_reads_of_one_answering(
        &mut self,
        out_of_reach: Option<Origin>,
    ) -> Vec<Ask> {
        let Some(machine) = out_of_reach else {
            return Vec::new();
        };
        if self.metrics.is_open()
            && *self.metrics.machine() == machine
            && !self.model.connection().is_unreachable(&machine)
        {
            self.ask_metrics_reads(true)
        } else {
            Vec::new()
        }
    }

    fn ask_usage_only(&mut self) -> Vec<Ask> {
        if !self.may_read_metrics() {
            return Vec::new();
        }
        let origin = self.metrics.machine().clone();
        let now = self.session_clock.now();
        let zone = self.metrics.time_zone();
        self.metrics
            .ask_usage(origin, now, &zone)
            .into_iter()
            .collect()
    }

    fn ask_insights_only(&mut self, force: bool) -> Vec<Ask> {
        if !self.may_read_metrics() {
            return Vec::new();
        }
        let origin = self.metrics.machine().clone();
        let now = self.session_clock.now();
        let zone = self.metrics.time_zone();
        self.metrics
            .ask_insights_and_workspaces(origin, now, &zone, force)
            .into_iter()
            .collect()
    }
}
