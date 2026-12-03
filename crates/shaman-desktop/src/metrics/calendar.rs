//! Local-calendar bucket and comparison-interval resolution for the desktop Metrics view (ADR-0055).
//!
//! The Server knows nothing of calendars or time zones: the desktop app cuts each range at the
//! reader's own local boundaries (handling 23- and 25-hour DST days cleanly) and formats bucket
//! axis ticks and full drill-down labels from those local datetimes.

use jiff::{
    Span, Timestamp, ToSpan, Zoned,
    civil::{Date, DateTime},
    tz::TimeZone,
};
use shaman_client_model::metrics::MetricsRange;
use shaman_protocol::{MAX_USAGE_METRICS_BUCKETS, SessionTimestamp, UsageMetricsInterval};

/// The most months All time shows one bar each.
const ALL_TIME_MONTHS: i64 = 36;
/// The most months All time shows by the quarter (twelve years' worth).
const ALL_TIME_QUARTERS: i64 = 12 * 12;

/// Short month abbreviations, 1-indexed via `(month - 1)`.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Short weekday abbreviations, Monday-first.
use super::report::DAY_NAMES as WEEKDAYS;

/// How long a bounded range is in the reader's calendar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RangeLength {
    Days(i64),
    Months(i64),
}

impl RangeLength {
    fn span(self) -> Span {
        match self {
            Self::Days(days) => days.days(),
            Self::Months(months) => months.months(),
        }
    }
}

/// What one bucket of a resolved range represents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BucketUnit {
    Hour,
    Day,
    Month,
    Quarter,
    Year,
}

/// One bucket cut in the reader's local calendar: the UTC interval sent to the Server and the
/// local wall-clock moment it starts at.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CalendarBucket {
    pub(crate) interval: UsageMetricsInterval,
    pub(crate) begins: DateTime,
}

/// A resolved range: its bucket unit, earliest-first buckets, and comparison interval (where any).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RangeBuckets {
    pub(crate) unit: BucketUnit,
    pub(crate) buckets: Vec<CalendarBucket>,
    pub(crate) comparison: Option<UsageMetricsInterval>,
}

impl RangeBuckets {
    /// Short human-readable span label shown in the chart header (e.g. `"Nov 3 – Dec 2 · daily"`).
    pub(crate) fn span_caption(&self) -> String {
        let unit_word = match self.unit {
            BucketUnit::Hour => "hourly",
            BucketUnit::Day => "daily",
            BucketUnit::Month => "monthly",
            BucketUnit::Quarter => "quarterly",
            BucketUnit::Year => "yearly",
        };
        let (Some(first), Some(last)) = (self.buckets.first(), self.buckets.last()) else {
            return unit_word.to_owned();
        };
        let span = match self.unit {
            BucketUnit::Hour => format_month_day(first.begins.date()),
            BucketUnit::Day => {
                if first.begins.date() == last.begins.date() {
                    format_month_day(first.begins.date())
                } else {
                    format!(
                        "{} – {}",
                        format_month_day(first.begins.date()),
                        format_month_day(last.begins.date())
                    )
                }
            }
            BucketUnit::Month => format!(
                "{} – {}",
                format_month_year(first.begins.date()),
                format_month_year(last.begins.date())
            ),
            BucketUnit::Quarter => format!(
                "{} – {}",
                format_quarter(first.begins.date()),
                format_quarter(last.begins.date())
            ),
            BucketUnit::Year => {
                if first.begins.year() == last.begins.year() {
                    format!("{}", first.begins.year())
                } else {
                    format!("{} – {}", first.begins.year(), last.begins.year())
                }
            }
        };
        format!("{span} · {unit_word}")
    }

    /// Compact x-axis tick label for bucket `index`.
    pub(crate) fn tick_label(&self, index: usize) -> String {
        let Some(bucket) = self.buckets.get(index) else {
            return String::new();
        };
        let d = bucket.begins.date();
        match self.unit {
            BucketUnit::Hour => format!("{:02}:00", bucket.begins.hour()),
            BucketUnit::Day => {
                if self.buckets.len() <= 7 {
                    let wd = usize::try_from(d.weekday().to_monday_zero_offset()).unwrap_or(0);
                    WEEKDAYS[wd].to_owned()
                } else {
                    format_month_day(d)
                }
            }
            BucketUnit::Month => {
                let mon = MONTHS[month_index(d.month())];
                if index == 0 || d.month() == 1 {
                    format!("{mon} {}", d.year() % 100)
                } else {
                    mon.to_owned()
                }
            }
            BucketUnit::Quarter => format_quarter(d),
            BucketUnit::Year => format!("{}", d.year()),
        }
    }

    /// Full drill-down heading for a selected bucket (e.g. `"Tue Nov 18, 2026"` or `"Dec 2 · 14:00–15:00"`).
    pub(crate) fn full_label(&self, index: usize) -> String {
        let Some(bucket) = self.buckets.get(index) else {
            return String::new();
        };
        let d = bucket.begins.date();
        match self.unit {
            BucketUnit::Hour => {
                let h = bucket.begins.hour();
                format!(
                    "{} · {:02}:00–{:02}:00",
                    format_month_day(d),
                    h,
                    (i16::from(h) + 1) % 24
                )
            }
            BucketUnit::Day => {
                let wd = usize::try_from(d.weekday().to_monday_zero_offset()).unwrap_or(0);
                format!("{} {}, {}", WEEKDAYS[wd], format_month_day(d), d.year())
            }
            BucketUnit::Month => format_month_year(d),
            BucketUnit::Quarter => format_quarter(d),
            BucketUnit::Year => format!("{}", d.year()),
        }
    }
}

fn month_index(month: i8) -> usize {
    usize::try_from(month.saturating_sub(1))
        .unwrap_or(0)
        .min(11)
}

fn format_month_day(date: Date) -> String {
    let mon = MONTHS[month_index(date.month())];
    format!("{mon} {}", date.day())
}

fn format_month_year(date: Date) -> String {
    let mon = MONTHS[month_index(date.month())];
    format!("{mon} {}", date.year())
}

fn format_quarter(date: Date) -> String {
    let q = (date.month() - 1) / 3 + 1;
    format!("Q{q} {}", date.year())
}

/// Short label used in the desktop range segmented control.
pub(crate) const fn range_short_label(range: MetricsRange) -> &'static str {
    match range {
        MetricsRange::Today => "Today",
        MetricsRange::SevenDays => "7d",
        MetricsRange::ThirtyDays => "30d",
        MetricsRange::Year => "Year",
        MetricsRange::AllTime => "All",
    }
}

/// Human-readable range phrase used in headings and empty states.
pub(crate) const fn range_label(range: MetricsRange) -> &'static str {
    match range {
        MetricsRange::Today => "Today",
        MetricsRange::SevenDays => "7 days",
        MetricsRange::ThirtyDays => "30 days",
        MetricsRange::Year => "12 months",
        MetricsRange::AllTime => "All time",
    }
}

/// Comparison suffix for period-over-period deltas (`"vs yesterday"`, `"vs prev 30d"`).
pub(crate) fn range_compared_with(range: MetricsRange) -> Option<&'static str> {
    match range {
        MetricsRange::Today => Some("vs yesterday"),
        MetricsRange::SevenDays => Some("vs prev 7d"),
        MetricsRange::ThirtyDays => Some("vs prev 30d"),
        MetricsRange::Year => Some("vs prev 12mo"),
        MetricsRange::AllTime => None,
    }
}

/// Empty-state sentence for a range holding no usage.
pub(crate) const fn range_no_usage(range: MetricsRange) -> &'static str {
    match range {
        MetricsRange::Today => "No usage today.",
        MetricsRange::SevenDays => "No usage in the last 7 days.",
        MetricsRange::ThirtyDays => "No usage in the last 30 days.",
        MetricsRange::Year => "No usage in the last 12 months.",
        MetricsRange::AllTime => "No usage yet.",
    }
}

/// Phrase ending an Insights empty state (`"No turns in the last 30 days"`).
pub(crate) const fn range_within(range: MetricsRange) -> &'static str {
    match range {
        MetricsRange::Today => "today",
        MetricsRange::SevenDays => "in the last 7 days",
        MetricsRange::ThirtyDays => "in the last 30 days",
        MetricsRange::Year => "in the last 12 months",
        MetricsRange::AllTime => "yet",
    }
}

/// Position of `range` in [`MetricsRange::ALL`].
pub(crate) fn range_index(range: MetricsRange) -> usize {
    MetricsRange::ALL
        .iter()
        .position(|r| *r == range)
        .unwrap_or(2)
}

fn range_length(range: MetricsRange) -> Option<RangeLength> {
    match range {
        MetricsRange::Today => Some(RangeLength::Days(1)),
        MetricsRange::SevenDays => Some(RangeLength::Days(7)),
        MetricsRange::ThirtyDays => Some(RangeLength::Days(30)),
        MetricsRange::Year => Some(RangeLength::Months(12)),
        MetricsRange::AllTime => None,
    }
}

/// The single interval `range` spans at `now` in `zone`, as used for Insights and Workspaces reads.
pub(crate) fn span(
    range: MetricsRange,
    now: SessionTimestamp,
    zone: &TimeZone,
) -> Option<UsageMetricsInterval> {
    let cut = resolve(range, now, zone, None)?;
    let start = match range {
        MetricsRange::AllTime => SessionTimestamp(0),
        _ => cut.buckets.first()?.interval.start,
    };
    Some(UsageMetricsInterval {
        start,
        end: cut.buckets.last()?.interval.end,
    })
}

/// Cuts `range` into local calendar buckets at `now` in `zone` (with comparison interval for every
/// bounded range). `AllTime` starts at `earliest`'s month when known, else the current month.
pub(crate) fn resolve(
    range: MetricsRange,
    now: SessionTimestamp,
    zone: &TimeZone,
    earliest: Option<SessionTimestamp>,
) -> Option<RangeBuckets> {
    let now = zoned(now, zone)?;
    let today = now.date();
    let this_month = today.first_of_month();
    let length = range_length(range);
    let (unit, buckets) = match length {
        Some(RangeLength::Days(1)) => (BucketUnit::Hour, hours(&now)?),
        Some(RangeLength::Days(count)) => (BucketUnit::Day, days(today, count, zone)?),
        Some(RangeLength::Months(count)) => (
            BucketUnit::Month,
            periods(
                this_month.checked_sub((count - 1).months()).ok()?,
                count,
                1,
                zone,
            )?,
        ),
        None => {
            let earliest = match earliest {
                Some(earliest) => zoned(earliest, zone)?.date().min(today),
                None => today,
            };
            all_time(earliest, today, zone)?
        }
    };
    let comparison = match (length, buckets.first()) {
        (Some(length), Some(first)) => Some(compared(first, &now, length.span(), zone)?),
        _ => None,
    };
    Some(RangeBuckets {
        unit,
        buckets,
        comparison,
    })
}

fn compared(
    first: &CalendarBucket,
    now: &Zoned,
    length: Span,
    zone: &TimeZone,
) -> Option<UsageMetricsInterval> {
    let begins = first
        .begins
        .date()
        .checked_sub(length)
        .ok()?
        .to_zoned(zone.clone())
        .ok()?
        .start_of_day()
        .ok()?;
    let ends = now.checked_sub(length).ok()?;
    let ends = if ends.timestamp() < begins.timestamp() {
        begins.clone()
    } else {
        ends
    };
    Some(UsageMetricsInterval {
        start: moment(&begins)?,
        end: moment(&ends)?,
    })
}

fn moment(zoned: &Zoned) -> Option<SessionTimestamp> {
    u64::try_from(zoned.timestamp().as_millisecond())
        .ok()
        .map(SessionTimestamp)
}

fn all_time(
    earliest: Date,
    today: Date,
    zone: &TimeZone,
) -> Option<(BucketUnit, Vec<CalendarBucket>)> {
    let months = i64::from(today.year() - earliest.year()) * 12
        + i64::from(today.month() - earliest.month())
        + 1;
    if months <= ALL_TIME_MONTHS {
        let buckets = periods(earliest.first_of_month(), months, 1, zone)?;
        return Some((BucketUnit::Month, buckets));
    }
    if months <= ALL_TIME_QUARTERS {
        let quarter = |date: Date| {
            date.first_of_month()
                .with()
                .month((date.month() - 1) / 3 * 3 + 1)
                .build()
                .ok()
        };
        let first = quarter(earliest)?;
        let last = quarter(today)?;
        let count = i64::from(last.year() - first.year()) * 4
            + i64::from(last.month() - first.month()) / 3
            + 1;
        return Some((BucketUnit::Quarter, periods(first, count, 3, zone)?));
    }
    let most = i16::try_from(MAX_USAGE_METRICS_BUCKETS).unwrap_or(i16::MAX);
    let first = earliest.year().max(today.year() - (most - 1));
    let count = i64::from(today.year() - first) + 1;
    let first = today.first_of_year().with().year(first).build().ok()?;
    Some((BucketUnit::Year, periods(first, count, 12, zone)?))
}

fn zoned(moment: SessionTimestamp, zone: &TimeZone) -> Option<Zoned> {
    let millis = i64::try_from(moment.0).ok()?;
    Some(
        Timestamp::from_millisecond(millis)
            .ok()?
            .to_zoned(zone.clone()),
    )
}

fn hours(now: &Zoned) -> Option<Vec<CalendarBucket>> {
    let begins = now.start_of_day().ok()?;
    let ends = begins.tomorrow().ok()?.start_of_day().ok()?;
    let mut edges = vec![begins];
    loop {
        let last = edges.last()?;
        if last.timestamp() >= ends.timestamp() {
            break;
        }
        let next = last.checked_add(1.hour()).ok()?;
        edges.push(if next.timestamp() < ends.timestamp() {
            next
        } else {
            ends.clone()
        });
    }
    between(&edges)
}

fn days(today: Date, count: i64, zone: &TimeZone) -> Option<Vec<CalendarBucket>> {
    let first = today.checked_sub((count - 1).days()).ok()?;
    edges(first, count, zone, |step| step.days())
}

fn periods(first: Date, count: i64, months: i64, zone: &TimeZone) -> Option<Vec<CalendarBucket>> {
    edges(first, count, zone, |step| (step * months).months())
}

fn edges(
    first: Date,
    count: i64,
    zone: &TimeZone,
    step: impl Fn(i64) -> Span,
) -> Option<Vec<CalendarBucket>> {
    let edges = (0..=count)
        .map(|n| {
            first
                .checked_add(step(n))
                .ok()?
                .to_zoned(zone.clone())
                .ok()?
                .start_of_day()
                .ok()
        })
        .collect::<Option<Vec<Zoned>>>()?;
    between(&edges)
}

fn between(edges: &[Zoned]) -> Option<Vec<CalendarBucket>> {
    edges
        .windows(2)
        .map(|pair| {
            Some(CalendarBucket {
                interval: UsageMetricsInterval {
                    start: moment(&pair[0])?,
                    end: moment(&pair[1])?,
                },
                begins: pair[0].datetime(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn utc() -> TimeZone {
        TimeZone::UTC
    }

    fn ts(wall: DateTime, zone: &TimeZone) -> SessionTimestamp {
        let z = wall.to_zoned(zone.clone()).expect("wall time");
        SessionTimestamp(z.timestamp().as_millisecond() as u64)
    }

    #[test]
    fn today_cuts_24_contiguous_hours_and_compares_up_to_same_clock_reading_yesterday() {
        let zone = utc();
        let now = ts(date(2026, 12, 2).at(14, 30, 0, 0), &zone);
        let cut = resolve(MetricsRange::Today, now, &zone, None).expect("resolved");
        assert_eq!(cut.unit, BucketUnit::Hour);
        assert_eq!(cut.buckets.len(), 24);
        assert!(
            cut.buckets
                .windows(2)
                .all(|w| w[0].interval.end == w[1].interval.start)
        );
        let cmp = cut.comparison.expect("comparison");
        assert_eq!(cmp.start, ts(date(2026, 12, 1).at(0, 0, 0, 0), &zone));
        assert_eq!(cmp.end, ts(date(2026, 12, 1).at(14, 30, 0, 0), &zone));
    }

    #[test]
    fn thirty_days_and_all_time_produce_expected_units_and_spans() {
        let zone = utc();
        let now = ts(date(2026, 12, 2).at(14, 0, 0, 0), &zone);

        let cut30 = resolve(MetricsRange::ThirtyDays, now, &zone, None).expect("30d");
        assert_eq!(cut30.unit, BucketUnit::Day);
        assert_eq!(cut30.buckets.len(), 30);
        assert_eq!(cut30.span_caption(), "Nov 3 – Dec 2 · daily");

        let earliest = ts(date(2026, 4, 15).at(9, 0, 0, 0), &zone);
        let all = resolve(MetricsRange::AllTime, now, &zone, Some(earliest)).expect("all");
        assert_eq!(all.unit, BucketUnit::Month);
        assert_eq!(all.buckets.len(), 9);
        assert_eq!(all.comparison, None);
    }

    #[test]
    fn dst_spring_forward_day_has_23_hour_buckets() {
        let ny = TimeZone::get("America/New_York").expect("tz");
        let now = ts(date(2026, 3, 8).at(15, 0, 0, 0), &ny);
        let cut = resolve(MetricsRange::Today, now, &ny, None).expect("resolved");
        assert_eq!(cut.buckets.len(), 23);
    }
}
