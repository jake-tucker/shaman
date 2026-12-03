//! Throwaway in-memory fixture data for the desktop metrics view prototype.
//!
//! Mirrors the real `UsageMetricsReport` + `InsightsReport` data model available from the Server
//! (as consumed by `src/tui/metrics/`), with realistic multi-range numbers, Selected vs Actual
//! model routing differences, 7×24 weekday-hour activity heatmaps, turn latency histograms,
//! cache savings, compactions, approvals, delegation splits, tool tallies, top sessions, and
//! workspaces by cost.

use crate::theme::ChartPalette;
use rune::Color;

/// Time range shared across Overview and Insights figures.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MetricsRange {
    Today,
    SevenDays,
    #[default]
    ThirtyDays,
    AllTime,
}

impl MetricsRange {
    pub(crate) const ALL: [Self; 4] = [
        Self::Today,
        Self::SevenDays,
        Self::ThirtyDays,
        Self::AllTime,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::SevenDays => "7 days",
            Self::ThirtyDays => "30 days",
            Self::AllTime => "All time",
        }
    }

    pub(crate) const fn short_label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::SevenDays => "7d",
            Self::ThirtyDays => "30d",
            Self::AllTime => "All",
        }
    }

    pub(crate) const fn date_span(self) -> &'static str {
        match self {
            Self::Today => "Dec 2 · hourly",
            Self::SevenDays => "Nov 26 – Dec 2 · daily",
            Self::ThirtyDays => "Nov 3 – Dec 2 · daily",
            Self::AllTime => "Apr – Dec 2026 · monthly",
        }
    }

    pub(crate) const fn compared_with(self) -> Option<&'static str> {
        match self {
            Self::Today => Some("vs yesterday"),
            Self::SevenDays => Some("vs prior 7d"),
            Self::ThirtyDays => Some("vs prior 30d"),
            Self::AllTime => None,
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|r| *r == self).unwrap_or(2)
    }
}

/// Primary quantitative measure plotted by time-series charts and series legends.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MetricsMeasure {
    #[default]
    Cost,
    Tokens,
    Sessions,
}

impl MetricsMeasure {
    pub(crate) const ALL: [Self; 3] = [Self::Cost, Self::Tokens, Self::Sessions];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Cost => "Cost",
            Self::Tokens => "Tokens",
            Self::Sessions => "Sessions",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }
}

/// Grouping dimension for stacked series and composition charts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MetricsBreakdown {
    #[default]
    Model,
    Provider,
    Workspace,
}

impl MetricsBreakdown {
    pub(crate) const ALL: [Self; 3] = [Self::Model, Self::Provider, Self::Workspace];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Model => "Model",
            Self::Provider => "Provider",
            Self::Workspace => "Workspace",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|b| *b == self).unwrap_or(0)
    }
}

/// Under the Model breakdown, whether routed selections stay grouped or split to actual models.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ModelViewMode {
    #[default]
    Selected,
    Actual,
}

impl ModelViewMode {
    pub(crate) const ALL: [Self; 2] = [Self::Selected, Self::Actual];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Selected => "Selected",
            Self::Actual => "Actual",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|v| *v == self).unwrap_or(0)
    }
}

/// Sort order for the Tools used table.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ToolsSort {
    #[default]
    Uses,
    Failures,
}

/// Color kind for a series, resolved against `ChartPalette`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SeriesTone {
    Palette(usize),
    Errands,
    Other,
}

impl SeriesTone {
    pub(crate) fn color(self, palette: &ChartPalette) -> Color {
        match self {
            Self::Palette(i) => palette.series_color(i),
            Self::Errands => palette.errands,
            Self::Other => palette.other,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SeriesInfo {
    pub(crate) label: &'static str,
    pub(crate) sublabel: Option<&'static str>,
    pub(crate) tone: SeriesTone,
    /// Per-bucket values matching `Dataset::buckets.len()` (USD for Cost, millions for Tokens, count for Sessions).
    pub(crate) values: Vec<f32>,
    pub(crate) total: f32,
    pub(crate) share_pct: f32,
    pub(crate) is_partial: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct BucketInfo {
    pub(crate) short_label: String,
    pub(crate) full_label: String,
    pub(crate) cost_usd: f32,
    pub(crate) tokens_m: f32,
    pub(crate) sessions: u32,
    pub(crate) turns: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HeadlineStats {
    pub(crate) cost_usd: f32,
    pub(crate) cost_delta_pct: Option<i32>,
    pub(crate) estimated_usd: f32,
    pub(crate) cost_partial: bool,
    pub(crate) tokens_m: f32,
    pub(crate) tokens_delta_pct: Option<i32>,
    pub(crate) sessions: u32,
    pub(crate) sessions_delta_pct: Option<i32>,
    pub(crate) subagents: u32,
    pub(crate) turns: u32,
    pub(crate) turns_delta_pct: Option<i32>,
    pub(crate) failed_turns: u32,
    pub(crate) interrupted_turns: u32,
    pub(crate) cache_share_pct: u32,
    pub(crate) cache_delta_pts: Option<i32>,
    pub(crate) cache_saved_usd: f32,
    pub(crate) untimed_note: Option<&'static str>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TokenMix {
    pub(crate) fresh_input_pct: f32,
    pub(crate) cache_read_pct: f32,
    pub(crate) cache_write_pct: f32,
    pub(crate) output_pct: f32,
    pub(crate) reasoning_of_output_pct: f32,
    pub(crate) cache_read_m: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct TopSessionRow {
    pub(crate) title: &'static str,
    pub(crate) workspace: &'static str,
    pub(crate) model: &'static str,
    pub(crate) cost_usd: f32,
    pub(crate) is_partial: bool,
    pub(crate) turns: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct WorkspaceCostRow {
    pub(crate) name: &'static str,
    pub(crate) cost_usd: f32,
    pub(crate) sessions: u32,
    pub(crate) tone: SeriesTone,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HeatCell {
    pub(crate) turns: u32,
    pub(crate) tokens_k: u32,
    pub(crate) cost_usd: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TurnDurationStats {
    pub(crate) median: &'static str,
    pub(crate) p90: &'static str,
    pub(crate) longest: &'static str,
    pub(crate) bins: [u32; 8],
    pub(crate) completed: u32,
    pub(crate) failed: u32,
    pub(crate) interrupted: u32,
}

pub(crate) const DURATION_BIN_LABELS: [&str; 8] = [
    "<10s", "10–30s", "30s–1m", "1–2m", "2–5m", "5–15m", "15–30m", "30m+",
];

pub(crate) const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

#[derive(Clone, Copy, Debug)]
pub(crate) struct CompactionStats {
    pub(crate) total: u32,
    pub(crate) automatic: u32,
    pub(crate) manual: u32,
    pub(crate) scheduled: u32,
    pub(crate) failed: u32,
    pub(crate) freed_pct: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ApprovalStats {
    pub(crate) asked: u32,
    pub(crate) accepted: u32,
    pub(crate) accepted_for_session: u32,
    pub(crate) declined: u32,
    pub(crate) declined_and_interrupted: u32,
    pub(crate) waiting_or_expired: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DelegationRow {
    pub(crate) label: &'static str,
    pub(crate) share_pct: f32,
    pub(crate) cost_usd: f32,
    pub(crate) note: Option<&'static str>,
    pub(crate) tone: SeriesTone,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ToolRow {
    pub(crate) name: &'static str,
    pub(crate) server: Option<&'static str>,
    pub(crate) uses: u32,
    pub(crate) failed: u32,
}

/// Complete resolved dataset for the current range / measure / breakdown / model view.
#[derive(Clone, Debug)]
pub(crate) struct MetricsDataset {
    pub(crate) range: MetricsRange,
    pub(crate) measure: MetricsMeasure,
    pub(crate) breakdown: MetricsBreakdown,
    pub(crate) headline: HeadlineStats,
    pub(crate) buckets: Vec<BucketInfo>,
    pub(crate) series: Vec<SeriesInfo>,
    pub(crate) token_mix: TokenMix,
    pub(crate) top_sessions: Vec<TopSessionRow>,
    pub(crate) workspaces: Vec<WorkspaceCostRow>,
    pub(crate) heatmap: [[HeatCell; 24]; 7],
    pub(crate) heatmap_peak: (usize, usize, u32),
    pub(crate) turns: TurnDurationStats,
    pub(crate) compactions: CompactionStats,
    pub(crate) approvals: ApprovalStats,
    pub(crate) delegation: [DelegationRow; 5],
    pub(crate) tools: Vec<ToolRow>,
}

/// Formats a USD figure cleanly (`$142.80`, `$6.40`, `$0.48`, `$1,240`).
pub(crate) fn format_usd(amount: f32) -> String {
    if amount >= 1000.0 {
        format!("${}", format_count(amount.round() as u32))
    } else {
        format!("${amount:.2}")
    }
}

/// Formats a token volume given in millions (`48.6M`, `940K`).
pub(crate) fn format_tokens_m(millions: f32) -> String {
    if millions >= 100.0 {
        format!("{:.0}M", millions)
    } else if millions >= 1.0 {
        format!("{:.1}M", millions)
    } else {
        format!("{:.0}K", (millions * 1000.0).round())
    }
}

/// Formats a value according to `measure`.
pub(crate) fn format_measure(measure: MetricsMeasure, value: f32, partial: bool) -> String {
    let mut out = match measure {
        MetricsMeasure::Cost => format_usd(value),
        MetricsMeasure::Tokens => format_tokens_m(value),
        MetricsMeasure::Sessions => {
            let n = value.round() as u32;
            if n == 1 {
                "1 session".to_owned()
            } else {
                format!("{} sessions", format_count(n))
            }
        }
    };
    if partial && measure == MetricsMeasure::Cost {
        out.push('+');
    }
    out
}

/// Short figure for chart Y-axis ticks and dense tables.
pub(crate) fn format_measure_compact(measure: MetricsMeasure, value: f32) -> String {
    match measure {
        MetricsMeasure::Cost => {
            if value >= 10.0 {
                format!("${:.0}", value)
            } else if value >= 1.0 {
                format!("${:.1}", value)
            } else {
                format!("${:.2}", value)
            }
        }
        MetricsMeasure::Tokens => format_tokens_m(value),
        MetricsMeasure::Sessions => format!("{}", value.round() as u32),
    }
}

/// Formats an integer with thousands commas (`1,248`).
pub(crate) fn format_count(n: u32) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Formats a signed percentage delta (`▲ 18%`, `▼ 6%`, `± 0%`).
pub(crate) fn format_delta_pct(delta: i32) -> String {
    if delta > 0 {
        format!("▲ {delta}%")
    } else if delta < 0 {
        format!("▼ {}%", delta.unsigned_abs())
    } else {
        "± 0%".to_owned()
    }
}

/// Formats a signed percentage-point delta (`▲ 4 pts`, `▼ 2 pts`).
pub(crate) fn format_delta_pts(delta: i32) -> String {
    let unit = if delta.abs() == 1 { "pt" } else { "pts" };
    if delta > 0 {
        format!("▲ {delta} {unit}")
    } else if delta < 0 {
        format!("▼ {} {unit}", delta.unsigned_abs())
    } else {
        "± 0 pts".to_owned()
    }
}

/// Builds a rich, deterministic, internally consistent fixture dataset for the selected controls.
pub(crate) fn dataset(
    range: MetricsRange,
    measure: MetricsMeasure,
    breakdown: MetricsBreakdown,
    model_view: ModelViewMode,
) -> MetricsDataset {
    let scale: f32 = match range {
        MetricsRange::Today => 0.055,
        MetricsRange::SevenDays => 0.27,
        MetricsRange::ThirtyDays => 1.0,
        MetricsRange::AllTime => 4.35,
    };

    let headline = match range {
        MetricsRange::Today => HeadlineStats {
            cost_usd: 7.84,
            cost_delta_pct: Some(-11),
            estimated_usd: 0.92,
            cost_partial: false,
            tokens_m: 2.7,
            tokens_delta_pct: Some(-8),
            sessions: 5,
            sessions_delta_pct: Some(25),
            subagents: 3,
            turns: 71,
            turns_delta_pct: Some(-4),
            failed_turns: 1,
            interrupted_turns: 2,
            cache_share_pct: 81,
            cache_delta_pts: Some(3),
            cache_saved_usd: 11.40,
            untimed_note: None,
        },
        MetricsRange::SevenDays => HeadlineStats {
            cost_usd: 38.60,
            cost_delta_pct: Some(14),
            estimated_usd: 3.85,
            cost_partial: false,
            tokens_m: 13.4,
            tokens_delta_pct: Some(9),
            sessions: 19,
            sessions_delta_pct: Some(6),
            subagents: 7,
            turns: 342,
            turns_delta_pct: Some(11),
            failed_turns: 4,
            interrupted_turns: 6,
            cache_share_pct: 79,
            cache_delta_pts: Some(2),
            cache_saved_usd: 51.20,
            untimed_note: None,
        },
        MetricsRange::ThirtyDays => HeadlineStats {
            cost_usd: 142.80,
            cost_delta_pct: Some(18),
            estimated_usd: 14.20,
            cost_partial: false,
            tokens_m: 48.6,
            tokens_delta_pct: Some(12),
            sessions: 64,
            sessions_delta_pct: Some(-6),
            subagents: 18,
            turns: 1248,
            turns_delta_pct: Some(9),
            failed_turns: 14,
            interrupted_turns: 23,
            cache_share_pct: 78,
            cache_delta_pts: Some(4),
            cache_saved_usd: 184.50,
            untimed_note: None,
        },
        MetricsRange::AllTime => HeadlineStats {
            cost_usd: 621.40,
            cost_delta_pct: None,
            estimated_usd: 68.10,
            cost_partial: true,
            tokens_m: 214.0,
            tokens_delta_pct: None,
            sessions: 286,
            sessions_delta_pct: None,
            subagents: 74,
            turns: 5410,
            turns_delta_pct: None,
            failed_turns: 61,
            interrupted_turns: 98,
            cache_share_pct: 75,
            cache_delta_pts: None,
            cache_saved_usd: 748.00,
            untimed_note: Some(
                "Turns recorded before Shaman timed turns are included in totals only.",
            ),
        },
    };

    // Build realistic time buckets.
    let (bucket_labels, weights): (Vec<(String, String)>, Vec<f32>) = match range {
        MetricsRange::Today => {
            let w = [
                0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.01, 0.04, 0.09, 0.12, 0.10, 0.05, 0.07, 0.14,
                0.11, 0.08, 0.06, 0.02, 0.01, 0.04, 0.04, 0.02, 0.0,
            ];
            let labels = (0..24)
                .map(|h| {
                    let short = if h % 4 == 0 {
                        format!("{h:02}")
                    } else {
                        String::new()
                    };
                    (short, format!("Dec 2 · {h:02}:00–{:02}:00", h + 1))
                })
                .collect();
            (labels, w.to_vec())
        }
        MetricsRange::SevenDays => {
            let days = [
                ("Wed", "Wed Nov 26"),
                ("Thu", "Thu Nov 27"),
                ("Fri", "Fri Nov 28"),
                ("Sat", "Sat Nov 29"),
                ("Sun", "Sun Nov 30"),
                ("Mon", "Mon Dec 1"),
                ("Tue", "Tue Dec 2"),
            ];
            let w = [0.16, 0.19, 0.14, 0.05, 0.07, 0.21, 0.18];
            (
                days.iter()
                    .map(|(s, f)| ((*s).to_owned(), (*f).to_owned()))
                    .collect(),
                w.to_vec(),
            )
        }
        MetricsRange::ThirtyDays => {
            // 30 daily points with realistic weekday peaks, weekend dips, and two sprint spikes.
            let raw = [
                0.028, 0.036, 0.041, 0.033, 0.012, 0.014, 0.039, 0.046, 0.054, 0.042, 0.037, 0.011,
                0.015, 0.035, 0.044, 0.049, 0.061, 0.038, 0.013, 0.010, 0.041, 0.048, 0.052, 0.045,
                0.032, 0.012, 0.016, 0.047, 0.053, 0.036,
            ];
            let sum: f32 = raw.iter().sum();
            let labels = (0..30)
                .map(|i| {
                    let (mon, day) = if i < 28 {
                        ("Nov", i + 3)
                    } else {
                        ("Dec", i - 27)
                    };
                    let short = if i == 0 || i == 7 || i == 14 || i == 21 || i == 29 {
                        format!("{mon} {day}")
                    } else {
                        String::new()
                    };
                    (short, format!("{mon} {day}, 2026"))
                })
                .collect();
            (labels, raw.iter().map(|v| v / sum).collect())
        }
        MetricsRange::AllTime => {
            let months = [
                ("Apr", "April 2026"),
                ("May", "May 2026"),
                ("Jun", "June 2026"),
                ("Jul", "July 2026"),
                ("Aug", "August 2026"),
                ("Sep", "September 2026"),
                ("Oct", "October 2026"),
                ("Nov", "November 2026"),
                ("Dec", "December 2026 (so far)"),
            ];
            let raw = [0.05, 0.08, 0.11, 0.10, 0.13, 0.15, 0.16, 0.19, 0.03];
            (
                months
                    .iter()
                    .map(|(s, f)| ((*s).to_owned(), (*f).to_owned()))
                    .collect(),
                raw.to_vec(),
            )
        }
    };

    let buckets: Vec<BucketInfo> = bucket_labels
        .into_iter()
        .zip(&weights)
        .map(|((short_label, full_label), &w)| BucketInfo {
            short_label,
            full_label,
            cost_usd: headline.cost_usd * w,
            tokens_m: headline.tokens_m * w,
            sessions: ((headline.sessions as f32 * w * 1.45).round() as u32)
                .max(u32::from(w > 0.005)),
            turns: (headline.turns as f32 * w).round() as u32,
        })
        .collect();

    // Series specs by breakdown (+ Selected vs Actual under Model).
    type Spec = (
        &'static str,
        Option<&'static str>,
        SeriesTone,
        f32,
        f32,
        bool,
    );
    let specs: Vec<Spec> = match (breakdown, model_view) {
        (MetricsBreakdown::Model, ModelViewMode::Selected) => vec![
            (
                "Claude Opus 4",
                Some("Claude"),
                SeriesTone::Palette(0),
                0.36,
                0.15,
                false,
            ),
            (
                "Auto (routed)",
                Some("Copilot"),
                SeriesTone::Palette(1),
                0.24,
                -0.18,
                false,
            ),
            (
                "GPT-5.3 Codex",
                Some("Codex"),
                SeriesTone::Palette(2),
                0.20,
                0.22,
                false,
            ),
            (
                "Claude Sonnet 4",
                Some("Claude"),
                SeriesTone::Palette(3),
                0.11,
                -0.10,
                false,
            ),
            (
                "Errands",
                Some("Shaman"),
                SeriesTone::Errands,
                0.04,
                0.04,
                false,
            ),
            (
                "Other",
                Some("2 models"),
                SeriesTone::Other,
                0.05,
                -0.05,
                range == MetricsRange::AllTime,
            ),
        ],
        (MetricsBreakdown::Model, ModelViewMode::Actual) => vec![
            (
                "Claude Opus 4",
                Some("Claude + Copilot"),
                SeriesTone::Palette(0),
                0.44,
                0.14,
                false,
            ),
            (
                "Claude Sonnet 4",
                Some("Claude + Copilot"),
                SeriesTone::Palette(3),
                0.24,
                -0.14,
                false,
            ),
            (
                "GPT-5.3 Codex",
                Some("Codex"),
                SeriesTone::Palette(2),
                0.21,
                0.20,
                false,
            ),
            (
                "Gemini 2.5 Pro",
                Some("Copilot"),
                SeriesTone::Palette(5),
                0.05,
                0.08,
                false,
            ),
            (
                "Errands",
                Some("Shaman"),
                SeriesTone::Errands,
                0.04,
                0.04,
                false,
            ),
            (
                "Other",
                Some("1 model"),
                SeriesTone::Other,
                0.02,
                -0.05,
                range == MetricsRange::AllTime,
            ),
        ],
        (MetricsBreakdown::Provider, _) => vec![
            (
                "Claude",
                Some("3 models"),
                SeriesTone::Palette(0),
                0.47,
                0.12,
                false,
            ),
            (
                "Copilot",
                Some("Auto + 2"),
                SeriesTone::Palette(1),
                0.27,
                -0.15,
                false,
            ),
            (
                "Codex",
                Some("2 models"),
                SeriesTone::Palette(2),
                0.22,
                0.18,
                false,
            ),
            (
                "Errands",
                Some("Shaman"),
                SeriesTone::Errands,
                0.04,
                0.02,
                false,
            ),
        ],
        (MetricsBreakdown::Workspace, _) => vec![
            (
                "shaman",
                Some("~/Projects/shaman"),
                SeriesTone::Palette(0),
                0.49,
                0.16,
                false,
            ),
            (
                "rune",
                Some("~/Projects/rune"),
                SeriesTone::Palette(1),
                0.22,
                -0.18,
                false,
            ),
            (
                "infra-k8s",
                Some("~/work/infra-k8s"),
                SeriesTone::Palette(2),
                0.13,
                0.24,
                false,
            ),
            (
                "docs-site",
                Some("~/work/docs-site"),
                SeriesTone::Palette(3),
                0.08,
                -0.12,
                false,
            ),
            (
                "Errands",
                Some("Shaman"),
                SeriesTone::Errands,
                0.04,
                0.03,
                false,
            ),
            (
                "Other",
                Some("3 workspaces"),
                SeriesTone::Other,
                0.04,
                -0.08,
                false,
            ),
        ],
    };

    let whole_measure = match measure {
        MetricsMeasure::Cost => headline.cost_usd,
        MetricsMeasure::Tokens => headline.tokens_m,
        MetricsMeasure::Sessions => headline.sessions as f32,
    };

    let n_buckets = buckets.len();
    let series: Vec<SeriesInfo> = specs
        .into_iter()
        .enumerate()
        .map(
            |(s_idx, (label, sublabel, tone, share, phase, is_partial))| {
                let mut values = Vec::with_capacity(n_buckets);
                for (b_idx, bucket) in buckets.iter().enumerate() {
                    let base = match measure {
                        MetricsMeasure::Cost => bucket.cost_usd,
                        MetricsMeasure::Tokens => bucket.tokens_m,
                        MetricsMeasure::Sessions => bucket.sessions as f32,
                    };
                    // Deterministic gentle variation across time so stacked series look organic.
                    let t = (b_idx as f32 * 0.65 + s_idx as f32 * 1.3).sin();
                    let mod_share = (share * (1.0 + phase * t)).max(0.01);
                    values.push(base * mod_share);
                }
                // Rescale so series sum matches target share of whole cleanly.
                let target_total = whole_measure * share;
                let raw_sum: f32 = values.iter().sum();
                if raw_sum > 0.0001 {
                    let factor = target_total / raw_sum;
                    for v in &mut values {
                        *v *= factor;
                    }
                }
                SeriesInfo {
                    label,
                    sublabel,
                    tone,
                    values,
                    total: target_total,
                    share_pct: share * 100.0,
                    is_partial,
                }
            },
        )
        .collect();

    let total_mix_m = headline.tokens_m * 3.1;
    let token_mix = TokenMix {
        fresh_input_pct: 14.0,
        cache_read_pct: 71.0,
        cache_write_pct: 8.0,
        output_pct: 7.0,
        reasoning_of_output_pct: 42.0,
        cache_read_m: total_mix_m * 0.71,
    };

    let top_sessions = vec![
        TopSessionRow {
            title: "Desktop app split-pane layout and keyboard focus audit",
            workspace: "shaman",
            model: "Claude Opus 4",
            cost_usd: 18.42 * scale.max(0.14),
            is_partial: false,
            turns: (64.0 * scale.max(0.18)) as u32,
        },
        TopSessionRow {
            title: "Refactor pairing wire schema fallback & roundtrip tests",
            workspace: "shaman",
            model: "GPT-5.3 Codex",
            cost_usd: 14.15 * scale.max(0.12),
            is_partial: false,
            turns: (48.0 * scale.max(0.16)) as u32,
        },
        TopSessionRow {
            title: "Investigate Metal glyph atlas eviction on rapid zoom",
            workspace: "rune",
            model: "Claude Opus 4",
            cost_usd: 11.86 * scale.max(0.11),
            is_partial: range == MetricsRange::AllTime,
            turns: (39.0 * scale.max(0.15)) as u32,
        },
        TopSessionRow {
            title: "Upgrade staging ingress controller & cert-manager CRDs",
            workspace: "infra-k8s",
            model: "Auto (routed)",
            cost_usd: 9.24 * scale.max(0.10),
            is_partial: false,
            turns: (31.0 * scale.max(0.14)) as u32,
        },
        TopSessionRow {
            title: "Implement brokered subagent continuation & reports",
            workspace: "shaman",
            model: "Claude Sonnet 4",
            cost_usd: 7.95 * scale.max(0.09),
            is_partial: false,
            turns: (42.0 * scale.max(0.15)) as u32,
        },
        TopSessionRow {
            title: "Write migration notes for ACP provider registry",
            workspace: "docs-site",
            model: "Claude Sonnet 4",
            cost_usd: 5.18 * scale.max(0.08),
            is_partial: false,
            turns: (24.0 * scale.max(0.12)) as u32,
        },
    ];

    let workspaces = vec![
        WorkspaceCostRow {
            name: "shaman",
            cost_usd: headline.cost_usd * 0.51,
            sessions: (headline.sessions as f32 * 0.48).round().max(1.0) as u32,
            tone: SeriesTone::Palette(0),
        },
        WorkspaceCostRow {
            name: "rune",
            cost_usd: headline.cost_usd * 0.23,
            sessions: (headline.sessions as f32 * 0.22).round().max(1.0) as u32,
            tone: SeriesTone::Palette(1),
        },
        WorkspaceCostRow {
            name: "infra-k8s",
            cost_usd: headline.cost_usd * 0.13,
            sessions: (headline.sessions as f32 * 0.14).round().max(1.0) as u32,
            tone: SeriesTone::Palette(2),
        },
        WorkspaceCostRow {
            name: "docs-site",
            cost_usd: headline.cost_usd * 0.08,
            sessions: (headline.sessions as f32 * 0.09).round().max(1.0) as u32,
            tone: SeriesTone::Palette(3),
        },
        WorkspaceCostRow {
            name: "dotfiles",
            cost_usd: headline.cost_usd * 0.03,
            sessions: (headline.sessions as f32 * 0.04).round().max(1.0) as u32,
            tone: SeriesTone::Palette(4),
        },
        WorkspaceCostRow {
            name: "scratch",
            cost_usd: headline.cost_usd * 0.02,
            sessions: (headline.sessions as f32 * 0.03).round().max(1.0) as u32,
            tone: SeriesTone::Other,
        },
    ];

    // 7×24 weekday × hour activity heatmap with organic work rhythm.
    let mut heatmap = [[HeatCell {
        turns: 0,
        tokens_k: 0,
        cost_usd: 0.0,
    }; 24]; 7];
    let mut peak = (1usize, 14usize, 0u32);
    // Base intensity pattern (0..=42) for 30 days.
    let day_factor = [1.00f32, 1.15, 1.05, 0.96, 0.82, 0.28, 0.34];
    let hour_curve: [f32; 24] = [
        0.04, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.06, 0.25, 0.62, 0.85, 0.78, 0.35, 0.58, 1.00, 0.92,
        0.74, 0.54, 0.22, 0.14, 0.36, 0.44, 0.26, 0.10,
    ];
    for (d, row) in heatmap.iter_mut().enumerate() {
        for (h, cell) in row.iter_mut().enumerate() {
            // For Today, only Tuesday (day 1) has activity.
            if range == MetricsRange::Today && d != 1 {
                continue;
            }
            let jitter = 0.82 + 0.36 * (((d * 7 + h * 13) % 11) as f32 / 10.0);
            let raw = 38.0 * day_factor[d] * hour_curve[h] * jitter * scale.max(0.18);
            let turns = if raw < 0.8 { 0 } else { raw.round() as u32 };
            if turns > 0 {
                cell.turns = turns;
                cell.tokens_k = turns * 42;
                cell.cost_usd = turns as f32 * 0.14;
                if turns > peak.2 {
                    peak = (d, h, turns);
                }
            }
        }
    }

    let turns = TurnDurationStats {
        median: match range {
            MetricsRange::Today => "16s",
            MetricsRange::SevenDays => "19s",
            MetricsRange::ThirtyDays => "18s",
            MetricsRange::AllTime => "21s",
        },
        p90: match range {
            MetricsRange::Today => "1m 24s",
            MetricsRange::SevenDays => "1m 48s",
            MetricsRange::ThirtyDays => "1m 42s",
            MetricsRange::AllTime => "2m 05s",
        },
        longest: match range {
            MetricsRange::Today => "6m 12s",
            MetricsRange::SevenDays => "9m 44s",
            MetricsRange::ThirtyDays => "14m 20s",
            MetricsRange::AllTime => "26m 08s",
        },
        bins: [
            (284.0 * scale).round().max(4.0) as u32,
            (412.0 * scale).round().max(8.0) as u32,
            (256.0 * scale).round().max(5.0) as u32,
            (148.0 * scale).round().max(3.0) as u32,
            (92.0 * scale).round().max(2.0) as u32,
            (41.0 * scale).round().max(1.0) as u32,
            (12.0 * scale).round() as u32,
            (3.0 * scale).round() as u32,
        ],
        completed: headline
            .turns
            .saturating_sub(headline.failed_turns + headline.interrupted_turns),
        failed: headline.failed_turns,
        interrupted: headline.interrupted_turns,
    };

    let compactions = CompactionStats {
        total: (28.0 * scale).round().max(2.0) as u32,
        automatic: (19.0 * scale).round().max(1.0) as u32,
        manual: (6.0 * scale).round().max(1.0) as u32,
        scheduled: (3.0 * scale).round() as u32,
        failed: u32::from(range != MetricsRange::Today) * (1.0 * scale).round().max(1.0) as u32,
        freed_pct: 64,
    };

    let approvals = ApprovalStats {
        asked: (94.0 * scale).round().max(6.0) as u32,
        accepted: (59.0 * scale).round().max(4.0) as u32,
        accepted_for_session: (22.0 * scale).round().max(1.0) as u32,
        declined: (5.0 * scale).round() as u32,
        declined_and_interrupted: ((4.0 * scale).round() as u32)
            .max(u32::from(range != MetricsRange::Today)),
        waiting_or_expired: (4.0 * scale).round() as u32,
    };

    let delegation = [
        DelegationRow {
            label: "Own sessions",
            share_pct: 58.0,
            cost_usd: headline.cost_usd * 0.58,
            note: None,
            tone: SeriesTone::Palette(0),
        },
        DelegationRow {
            label: "Subagents",
            share_pct: 24.0,
            cost_usd: headline.cost_usd * 0.24,
            note: Some("brokered 11%"),
            tone: SeriesTone::Palette(1),
        },
        DelegationRow {
            label: "Sidekicks",
            share_pct: 10.0,
            cost_usd: headline.cost_usd * 0.10,
            note: None,
            tone: SeriesTone::Palette(2),
        },
        DelegationRow {
            label: "Subsessions",
            share_pct: 5.0,
            cost_usd: headline.cost_usd * 0.05,
            note: None,
            tone: SeriesTone::Palette(3),
        },
        DelegationRow {
            label: "Errands",
            share_pct: 3.0,
            cost_usd: headline.cost_usd * 0.03,
            note: None,
            tone: SeriesTone::Errands,
        },
    ];

    let tools = vec![
        ToolRow {
            name: "Command",
            server: None,
            uses: (1420.0 * scale).round().max(18.0) as u32,
            failed: (47.0 * scale).round().max(1.0) as u32,
        },
        ToolRow {
            name: "File change",
            server: None,
            uses: (896.0 * scale).round().max(12.0) as u32,
            failed: (11.0 * scale).round() as u32,
        },
        ToolRow {
            name: "read_file",
            server: None,
            uses: (742.0 * scale).round().max(10.0) as u32,
            failed: (6.0 * scale).round() as u32,
        },
        ToolRow {
            name: "search_grep",
            server: None,
            uses: (518.0 * scale).round().max(8.0) as u32,
            failed: (2.0 * scale).round() as u32,
        },
        ToolRow {
            name: "Subagent",
            server: None,
            uses: (134.0 * scale).round().max(3.0) as u32,
            failed: (9.0 * scale).round() as u32,
        },
        ToolRow {
            name: "get_pull_request",
            server: Some("github"),
            uses: (88.0 * scale).round().max(2.0) as u32,
            failed: (14.0 * scale).round().max(1.0) as u32,
        },
        ToolRow {
            name: "spawn_subagent",
            server: Some("shaman"),
            uses: (62.0 * scale).round().max(1.0) as u32,
            failed: (3.0 * scale).round() as u32,
        },
        ToolRow {
            name: "web_search",
            server: None,
            uses: (49.0 * scale).round().max(1.0) as u32,
            failed: (0.0 * scale) as u32,
        },
    ];

    MetricsDataset {
        range,
        measure,
        breakdown,
        headline,
        buckets,
        series,
        token_mix,
        top_sessions,
        workspaces,
        heatmap,
        heatmap_peak: peak,
        turns,
        compactions,
        approvals,
        delegation,
        tools,
    }
}
