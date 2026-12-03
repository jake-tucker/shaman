//! Pure data reduction and formatting over `UsageMetricsReport` and `InsightsReport` for the
//! desktop Metrics view.
//!
//! Turns raw Server reports into ranked stacked series (keeping the top `KEYED_SERIES` keys and
//! folding the tail into `Other`, with a reserved tone for `Errands`), local-timezone 7×24
//! heatmaps, ranked workspace rows, and consistent compact human-readable figures.

use std::cmp::Reverse;
use std::collections::HashMap;

use jiff::{Timestamp, tz::TimeZone};
use rune::Color;
use shaman_client_model::metrics::MetricsMeasure;
use shaman_client_model::transcript::humanized_duration;
use shaman_protocol::{
    Cost, CountedCost, EstimatedSaving, FreedShare, InsightsTool, QuarterHourTurns,
    UsageMetricsAggregate, UsageMetricsBucket, UsageMetricsKey, UsageMetricsKeyLabel,
    UsageMetricsReport,
};

use crate::theme::ChartPalette;

/// Maximum number of individual keys stacked before the tail folds into [`OTHER_LABEL`].
pub(crate) const KEYED_SERIES: usize = 6;

/// Label for the folded tail series.
pub(crate) const OTHER_LABEL: &str = "Other";

/// Weekday abbreviations, Monday first.
pub(crate) const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Turn-duration histogram bin labels, matching `TURN_DURATION_BIN_ENDS_MS`.
pub(crate) const DURATION_BIN_LABELS: [&str; 8] = [
    "<10s", "10–30s", "30s–1m", "1–2m", "2–5m", "5–15m", "15–30m", "30m+",
];

/// Stable identity for a stacked series so toggling visibility survives measure changes or refreshes.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum SeriesId {
    Key(UsageMetricsKey),
    Other,
}

/// Colour assignment resolved against [`ChartPalette`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SeriesTone {
    Palette(usize),
    Errands,
    Other,
}

impl SeriesTone {
    pub(crate) fn color(self, palette: &ChartPalette) -> Color {
        match self {
            Self::Palette(idx) => palette.series_color(idx),
            Self::Errands => palette.errands,
            Self::Other => palette.other,
        }
    }
}

/// A measured value in the current measure's native unit (nano-USD for Cost, raw count for Tokens
/// and Sessions), preserving whether anything was measured and whether the figure is partial.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Figure {
    pub(crate) value: u64,
    pub(crate) is_measured: bool,
    pub(crate) is_partial: bool,
}

impl Figure {
    pub(crate) const fn measured(value: u64) -> Self {
        Self {
            value,
            is_measured: true,
            is_partial: false,
        }
    }

    pub(crate) fn add(self, other: Self) -> Self {
        Self {
            value: self.value.saturating_add(other.value),
            is_measured: self.is_measured || other.is_measured,
            is_partial: self.is_partial || other.is_partial,
        }
    }
}

impl From<CountedCost> for Figure {
    fn from(cost: CountedCost) -> Self {
        Self {
            value: cost.amount.map_or(0, Cost::nano_usd),
            is_measured: cost.amount.is_some(),
            is_partial: cost.is_partial,
        }
    }
}

impl From<shaman_protocol::CostTotal> for Figure {
    fn from(total: shaman_protocol::CostTotal) -> Self {
        Self {
            value: total.cost.nano_usd(),
            is_measured: true,
            is_partial: total.is_partial,
        }
    }
}

/// One ranked series extracted from a [`UsageMetricsReport`].
#[derive(Clone, Debug)]
pub(crate) struct Series {
    pub(crate) id: SeriesId,
    pub(crate) label: String,
    pub(crate) tone: SeriesTone,
    pub(crate) figures: Vec<Figure>,
    pub(crate) total: Figure,
}

/// Whether `aggregate` holds any measurable usage, cost, or turns at all.
pub(crate) fn holds_anything(aggregate: &UsageMetricsAggregate) -> bool {
    holds_usage(aggregate) || aggregate.cost.is_partial || aggregate.turns > 0
}

/// Whether `aggregate` holds any token usage or known cost (used to gate period comparisons).
pub(crate) fn holds_usage(aggregate: &UsageMetricsAggregate) -> bool {
    [
        aggregate.fresh_input_tokens,
        aggregate.cache_read_tokens,
        aggregate.cache_write_tokens,
        aggregate.output_tokens,
        aggregate.reasoning_tokens,
    ]
    .into_iter()
    .flatten()
    .any(|part| part > 0)
        || aggregate.cost.amount.is_some()
}

/// Whether `report`'s buckets hold nothing at all to chart.
pub(crate) fn report_is_empty(report: &UsageMetricsReport) -> bool {
    !holds_anything(&report.across_buckets.total)
}

/// Extracts `aggregate`'s figure in `measure` for a specific breakdown `key`.
/// `UsageMetricsKey::Errands` is never a Session, so under `Sessions` it reads as unmeasured (`"—"`).
pub(crate) fn figure_of_key(
    measure: MetricsMeasure,
    key: &UsageMetricsKey,
    aggregate: &UsageMetricsAggregate,
) -> Figure {
    if measure == MetricsMeasure::Sessions && *key == UsageMetricsKey::Errands {
        return Figure::default();
    }
    figure_of(measure, aggregate)
}

/// Extracts `aggregate`'s figure in `measure`.
pub(crate) fn figure_of(measure: MetricsMeasure, aggregate: &UsageMetricsAggregate) -> Figure {
    match measure {
        MetricsMeasure::Cost => Figure::from(aggregate.cost),
        MetricsMeasure::Tokens => Figure::measured(aggregate.blended_tokens().unwrap_or(0)),
        MetricsMeasure::Sessions => Figure::measured(aggregate.sessions),
    }
}

/// Extracts `aggregate`'s raw numeric value in `measure` (0 when unmeasured).
pub(crate) fn value_of(measure: MetricsMeasure, aggregate: &UsageMetricsAggregate) -> u64 {
    figure_of(measure, aggregate).value
}

/// Ranks a report's breakdown keys deterministically across all measures: by Cost, then blended
/// tokens, then Sessions, with ties broken by label.
pub(crate) fn ranked_keys(
    report: &UsageMetricsReport,
) -> Vec<(&UsageMetricsKeyLabel, UsageMetricsAggregate)> {
    let totals: HashMap<&UsageMetricsKey, UsageMetricsAggregate> = report
        .across_buckets
        .by_key
        .iter()
        .map(|entry| (&entry.key, entry.aggregate))
        .collect();
    let mut ranked: Vec<(&UsageMetricsKeyLabel, UsageMetricsAggregate)> = report
        .keys
        .iter()
        .filter_map(|label| totals.get(&label.key).map(|&agg| (label, agg)))
        .collect();
    ranked.sort_by(|(a_lbl, a_agg), (b_lbl, b_agg)| {
        let key = |agg: &UsageMetricsAggregate| {
            (
                Reverse(agg.cost.amount.map_or(0, Cost::nano_usd)),
                Reverse(agg.blended_tokens().unwrap_or(0)),
                Reverse(agg.sessions),
                Reverse(agg.turns),
            )
        };
        key(a_agg)
            .cmp(&key(b_agg))
            .then_with(|| a_lbl.label.cmp(&b_lbl.label))
    });
    ranked
}

/// Reduces `report` into up to `KEYED_SERIES` ranked series, keeping `UsageMetricsKey::Errands`
/// apart (never folded into `Other` since Errands are Shaman's own work apart from Sessions), plus
/// an optional folded `Other` series for tail keys past `KEYED_SERIES`. When `kept_apart` names a
/// key in the tail, it replaces the last kept key so drilling into a workspace from Cadence always
/// shows that workspace on its own rather than inside `Other`.
pub(crate) fn build_series(
    report: &UsageMetricsReport,
    measure: MetricsMeasure,
    kept_apart: Option<&UsageMetricsKey>,
) -> Vec<Series> {
    let ranked = ranked_keys(report);
    if ranked.is_empty() {
        return Vec::new();
    }

    let mut errands: Option<(&UsageMetricsKeyLabel, UsageMetricsAggregate)> = None;
    let mut regular: Vec<(&UsageMetricsKeyLabel, UsageMetricsAggregate)> =
        Vec::with_capacity(ranked.len());
    for entry in ranked {
        if entry.0.key == UsageMetricsKey::Errands {
            errands = Some(entry);
        } else {
            regular.push(entry);
        }
    }

    if let Some(apart) = kept_apart
        && regular.len() > KEYED_SERIES
        && let Some(pos) = regular.iter().position(|(l, _)| &l.key == apart)
        && pos >= KEYED_SERIES
    {
        let item = regular.remove(pos);
        regular.insert(KEYED_SERIES - 1, item);
    }

    let kept_len = regular.len().min(KEYED_SERIES);
    let kept = &regular[..kept_len];
    let folded = &regular[kept_len..];

    let mut out = Vec::with_capacity(
        kept_len + usize::from(!folded.is_empty()) + usize::from(errands.is_some()),
    );
    for (slot, (label, total_agg)) in kept.iter().enumerate() {
        let figures = report
            .buckets
            .iter()
            .map(|bucket| bucket_figure_for_key(bucket, &label.key, measure))
            .collect();
        out.push(Series {
            id: SeriesId::Key(label.key.clone()),
            label: label.label.clone(),
            tone: SeriesTone::Palette(slot),
            figures,
            total: figure_of_key(measure, &label.key, total_agg),
        });
    }

    if !folded.is_empty() {
        let folded_keys: Vec<&UsageMetricsKey> = folded.iter().map(|(l, _)| &l.key).collect();
        let figures = report
            .buckets
            .iter()
            .map(|bucket| {
                folded_keys.iter().fold(Figure::default(), |acc, key| {
                    acc.add(bucket_figure_for_key(bucket, key, measure))
                })
            })
            .collect();
        let total = folded.iter().fold(Figure::default(), |acc, (label, agg)| {
            acc.add(figure_of_key(measure, &label.key, agg))
        });
        out.push(Series {
            id: SeriesId::Other,
            label: OTHER_LABEL.to_owned(),
            tone: SeriesTone::Other,
            figures,
            total,
        });
    }

    if let Some((label, total_agg)) = errands {
        let figures = report
            .buckets
            .iter()
            .map(|bucket| bucket_figure_for_key(bucket, &label.key, measure))
            .collect();
        out.push(Series {
            id: SeriesId::Key(label.key.clone()),
            label: label.label.clone(),
            tone: SeriesTone::Errands,
            figures,
            total: figure_of_key(measure, &label.key, &total_agg),
        });
    }

    out
}

fn bucket_figure_for_key(
    bucket: &UsageMetricsBucket,
    key: &UsageMetricsKey,
    measure: MetricsMeasure,
) -> Figure {
    bucket
        .by_key
        .iter()
        .find(|entry| &entry.key == key)
        .map(|entry| figure_of_key(measure, key, &entry.aggregate))
        .unwrap_or_default()
}

/// One ranked Workspace row derived from a one-bucket Workspace `UsageMetricsReport`.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceRow {
    pub(crate) key: UsageMetricsKey,
    pub(crate) label: String,
    pub(crate) aggregate: UsageMetricsAggregate,
}

/// Extracts ranked Workspace rows (excluding `Errands` and `Unknown`).
pub(crate) fn workspace_rows(report: &UsageMetricsReport) -> Vec<WorkspaceRow> {
    ranked_keys(report)
        .into_iter()
        .filter(|(label, _)| matches!(label.key, UsageMetricsKey::Workspace { .. }))
        .map(|(label, aggregate)| WorkspaceRow {
            key: label.key.clone(),
            label: label.label.clone(),
            aggregate,
        })
        .collect()
}

/// Activity folded into one local weekday × hour cell of the week.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HourCell {
    pub(crate) turns: u64,
    pub(crate) tokens: Option<u64>,
    pub(crate) cost: CountedCost,
}

impl HourCell {
    fn add(&mut self, quarter: &QuarterHourTurns) {
        self.turns = self.turns.saturating_add(quarter.turns);
        if let Some(tokens) = quarter.tokens {
            self.tokens = Some(self.tokens.unwrap_or(0).saturating_add(tokens));
        }
        self.cost.add(quarter.cost);
    }
}

/// Weekday (Monday=0..Sunday=6) × local hour (0..23) heatmap folded from UTC quarter-hours.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Heatmap {
    pub(crate) cells: [[HourCell; 24]; 7],
}

impl Heatmap {
    /// Folds UTC `quarter_hours` into local weekday × hour cells in `zone` (exact across DST).
    pub(crate) fn fold(quarter_hours: &[QuarterHourTurns], zone: &TimeZone) -> Self {
        let mut heatmap = Self::default();
        for quarter in quarter_hours {
            let Ok(ms) = i64::try_from(quarter.start.0) else {
                continue;
            };
            let Ok(ts) = Timestamp::from_millisecond(ms) else {
                continue;
            };
            let local = zone.to_datetime(ts);
            let Ok(day) = usize::try_from(local.weekday().to_monday_zero_offset()) else {
                continue;
            };
            let Ok(hour) = usize::try_from(local.hour()) else {
                continue;
            };
            if day < 7 && hour < 24 {
                heatmap.cells[day][hour].add(quarter);
            }
        }
        heatmap
    }

    /// Returns `(day, hour, turns)` of the busiest cell, or `(0, 0, 0)` when empty.
    pub(crate) fn peak(&self) -> (usize, usize, u64) {
        let mut best = (0usize, 0usize, 0u64);
        for (d, row) in self.cells.iter().enumerate() {
            for (h, cell) in row.iter().enumerate() {
                if cell.turns > best.2 {
                    best = (d, h, cell.turns);
                }
            }
        }
        best
    }
}

pub(crate) use shaman_client_model::figures::{
    compact_cost, compact_count, compact_dollars, grouped_count,
};

/// Formats a [`Figure`] according to `measure` (`"$142.80"`, `"$142.80+"`, `"unpriced"`, `"—"`).
pub(crate) fn format_figure(measure: MetricsMeasure, figure: Figure) -> String {
    match (figure.is_measured, figure.is_partial) {
        (true, is_partial) => {
            let mut s = match measure {
                MetricsMeasure::Cost => compact_dollars(figure.value),
                MetricsMeasure::Tokens => compact_count(figure.value),
                MetricsMeasure::Sessions => grouped_count(figure.value),
            };
            if is_partial && measure == MetricsMeasure::Cost {
                s.push('+');
            }
            s
        }
        (false, true) => "unpriced".to_owned(),
        (false, false) => "—".to_owned(),
    }
}

/// Compact y-axis tick formatting for `value` in `measure`.
pub(crate) fn format_axis_tick(measure: MetricsMeasure, value: f64) -> String {
    if value <= 0.0 {
        return "0".to_owned();
    }
    match measure {
        MetricsMeasure::Cost => {
            let dollars = value / 1_000_000_000.0;
            if dollars >= 1_000.0 {
                format!("${:.1}K", dollars / 1_000.0)
            } else if dollars >= 10.0 {
                format!("${dollars:.0}")
            } else if dollars >= 1.0 {
                format!("${dollars:.1}")
            } else {
                format!("${dollars:.2}")
            }
        }
        MetricsMeasure::Tokens | MetricsMeasure::Sessions => compact_count(value.round() as u64),
    }
}

/// Formats a `CountedCost` for display (`"$142.80"`, `"$142.80+"`, `"unpriced"`, `"—"`).
pub(crate) fn stated_cost(cost: CountedCost) -> String {
    format_figure(MetricsMeasure::Cost, Figure::from(cost))
}

/// Formats an [`EstimatedSaving`] (`"≈ $184.50 saved (est.)"`), or `None` when no rates exist.
pub(crate) fn format_estimated_saving(saving: EstimatedSaving) -> Option<String> {
    let nano_usd = saving.nano_usd?;
    let amount = compact_dollars(nano_usd.unsigned_abs());
    let sign = if nano_usd < 0 { "−" } else { "" };
    let partial = if saving.is_partial { "+" } else { "" };
    Some(format!("≈ {sign}{amount}{partial} saved (est.)"))
}

/// Formats a [`FreedShare`] average (`"64% freed"`, `"4% larger"`).
pub(crate) fn format_freed_share(freed: FreedShare) -> String {
    let pct = (freed.average_millionths.unsigned_abs() + 5_000) / 10_000;
    if freed.average_millionths < 0 && pct > 0 {
        format!("{pct}% more context on average")
    } else {
        format!("{pct}% freed on average")
    }
}

/// Formats a duration in milliseconds (`"18s"`, `"1m 42s"`).
pub(crate) fn format_duration_ms(ms: u64) -> String {
    humanized_duration(ms)
}

/// Display name for an [`InsightsTool`].
pub(crate) fn tool_label(tool: &InsightsTool) -> String {
    match tool {
        InsightsTool::Command => "Command".to_owned(),
        InsightsTool::FileChange => "File change".to_owned(),
        InsightsTool::Subagent => "Subagent".to_owned(),
        InsightsTool::Named { name, server: None } => name.clone(),
        InsightsTool::Named {
            name,
            server: Some(server),
        } => format!("{server} · {name}"),
        InsightsTool::Unknown => "Other".to_owned(),
    }
}

/// Whole percentage change between `now` and `before` (rounded half away from zero); `None` when
/// `before == 0`.
pub(crate) fn percent_change(now: u64, before: u64) -> Option<(String, i64)> {
    if before == 0 {
        return None;
    }
    let (now, before) = (i128::from(now), i128::from(before));
    let change = now - before;
    let pct = (change * 200 + change.signum() * before) / (before * 2);
    let pct = i64::try_from(pct).unwrap_or(i64::MAX);
    Some((arrowed(pct, "%"), pct))
}

/// Whole percentage-point change between two basis-point shares (`now` and `before`, 0..=10_000).
pub(crate) fn points_change(now: u16, before: u16) -> (String, i64) {
    let change = i64::from(now) - i64::from(before);
    let pts = (change * 2 + change.signum() * 100) / 200;
    let unit = if pts.abs() == 1 { " pt" } else { " pts" };
    (arrowed(pts, unit), pts)
}

fn arrowed(change: i64, unit: &str) -> String {
    match change.signum() {
        1 => format!("▲ {change}{unit}"),
        -1 => format!("▼ {}{unit}", change.unsigned_abs()),
        _ => format!("± 0{unit}"),
    }
}

/// Whole percentage share of `part` in `whole` (`"36%"`, `"<1%"`, `"0%"`).
pub(crate) fn share_label(part: u64, whole: u64) -> String {
    if part == 0 || whole == 0 {
        return "0%".to_owned();
    }
    let pct = (u128::from(part) * 100 + u128::from(whole) / 2) / u128::from(whole);
    if pct == 0 {
        "<1%".to_owned()
    } else {
        format!("{pct}%")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;
    use shaman_protocol::{KeyedUsageMetrics, ModelId, ProviderId, SessionTimestamp};

    fn agg(cost_usd: f64, tokens: u64, sessions: u64) -> UsageMetricsAggregate {
        UsageMetricsAggregate {
            fresh_input_tokens: Some(tokens),
            cost: CountedCost {
                amount: Some(Cost::from_nano_usd((cost_usd * 1_000_000_000.0) as u64)),
                is_partial: false,
            },
            sessions,
            turns: sessions * 4,
            ..Default::default()
        }
    }

    #[test]
    fn series_ranks_by_cost_and_folds_tail_past_six_into_other() {
        let mut keys = Vec::new();
        let mut by_key = Vec::new();
        for i in 1..=8u64 {
            let key = UsageMetricsKey::Model {
                provider: ProviderId::new("claude"),
                model: ModelId::new(format!("model-{i}")),
            };
            keys.push(UsageMetricsKeyLabel {
                key: key.clone(),
                label: format!("Model {i}"),
            });
            by_key.push(KeyedUsageMetrics {
                key,
                aggregate: agg(i as f64, i * 1_000, i),
            });
        }
        let report = UsageMetricsReport {
            buckets: vec![UsageMetricsBucket {
                total: agg(36.0, 36_000, 36),
                by_key: by_key.clone(),
            }],
            across_buckets: UsageMetricsBucket {
                total: agg(36.0, 36_000, 36),
                by_key,
            },
            untimed: UsageMetricsBucket::default(),
            across_buckets_and_untimed: agg(36.0, 36_000, 36),
            comparison: None,
            earliest_at: None,
            keys,
            top_sessions: Vec::new(),
        };

        let series = build_series(&report, MetricsMeasure::Cost, None);
        assert_eq!(series.len(), KEYED_SERIES + 1);
        assert_eq!(series[0].label, "Model 8");
        assert_eq!(series[5].label, "Model 3");
        assert_eq!(series[6].id, SeriesId::Other);
        assert_eq!(series[6].total.value, 3_000_000_000); // Model 1 ($1) + Model 2 ($2)
    }

    #[test]
    fn errands_stays_apart_past_six_keys_and_is_unmeasured_under_sessions() {
        let mut keys = Vec::new();
        let mut by_key = Vec::new();
        for i in 1..=7u64 {
            let key = UsageMetricsKey::Model {
                provider: ProviderId::new("claude"),
                model: ModelId::new(format!("model-{i}")),
            };
            keys.push(UsageMetricsKeyLabel {
                key: key.clone(),
                label: format!("Model {i}"),
            });
            by_key.push(KeyedUsageMetrics {
                key,
                aggregate: agg((i + 1) as f64, i * 1_000, i),
            });
        }
        keys.push(UsageMetricsKeyLabel {
            key: UsageMetricsKey::Errands,
            label: "Errands".to_owned(),
        });
        by_key.push(KeyedUsageMetrics {
            key: UsageMetricsKey::Errands,
            aggregate: agg(0.5, 500, 0),
        });
        let report = UsageMetricsReport {
            buckets: vec![UsageMetricsBucket {
                total: agg(35.5, 28_500, 28),
                by_key: by_key.clone(),
            }],
            across_buckets: UsageMetricsBucket {
                total: agg(35.5, 28_500, 28),
                by_key,
            },
            untimed: UsageMetricsBucket::default(),
            across_buckets_and_untimed: agg(35.5, 28_500, 28),
            comparison: None,
            earliest_at: None,
            keys,
            top_sessions: Vec::new(),
        };

        let cost_series = build_series(&report, MetricsMeasure::Cost, None);
        assert_eq!(cost_series.len(), KEYED_SERIES + 2);
        assert_eq!(cost_series[6].id, SeriesId::Other);
        assert_eq!(cost_series[7].id, SeriesId::Key(UsageMetricsKey::Errands));
        assert_eq!(cost_series[7].tone, SeriesTone::Errands);

        let session_series = build_series(&report, MetricsMeasure::Sessions, None);
        let errands = session_series
            .iter()
            .find(|s| s.id == SeriesId::Key(UsageMetricsKey::Errands))
            .expect("errands series");
        assert!(!errands.total.is_measured);
        assert_eq!(format_figure(MetricsMeasure::Sessions, errands.total), "—");
    }

    #[test]
    fn heatmap_folds_utc_quarter_hours_into_local_weekday_and_hour() {
        // Kolkata is UTC+05:30: 2026-10-26 18:45 UTC -> Tuesday 2026-10-27 00:15 local.
        let kolkata = TimeZone::get("Asia/Kolkata").expect("tz");
        let utc_ts = date(2026, 10, 26)
            .at(18, 45, 0, 0)
            .to_zoned(TimeZone::UTC)
            .unwrap()
            .timestamp()
            .as_millisecond() as u64;
        let q = QuarterHourTurns {
            start: SessionTimestamp(utc_ts),
            turns: 5,
            tokens: Some(12_000),
            cost: CountedCost {
                amount: Some(Cost::from_nano_usd(2_500_000_000)),
                is_partial: false,
            },
        };
        let hm = Heatmap::fold(&[q], &kolkata);
        assert_eq!(hm.cells[1][0].turns, 5); // Tuesday 00:00
        assert_eq!(hm.peak(), (1, 0, 5));
    }

    #[test]
    fn percent_and_point_deltas_round_half_away_from_zero() {
        assert_eq!(percent_change(118, 100), Some(("▲ 18%".to_owned(), 18)));
        assert_eq!(percent_change(90, 100), Some(("▼ 10%".to_owned(), -10)));
        assert_eq!(percent_change(5, 0), None);
        assert_eq!(points_change(7_140, 7_060), ("▲ 1 pt".to_owned(), 1));
        assert_eq!(points_change(6_000, 7_150), ("▼ 12 pts".to_owned(), -12));
    }
}
