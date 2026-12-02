//! Context Breakdown state and row projection shared by the TUI and the desktop
//! app (ADR-0084): read once as the surface opens and not again, dividing
//! context occupancy by source, up to five items per source plus `"N more"`,
//! then what is reserved and free (or unoccupied), or explaining when the
//! Provider cannot attribute its context beside the Session's Context Fill.

use shaman_protocol::{
    ContextBreakdown, ContextFill, ContextItem, ContextSource, CostTotal, LapsePenalty,
    PromptCache, SessionReference, SessionSnapshot, SessionTimestamp,
};

use crate::figures::{compact_cost, compact_count, compact_dollars};
use crate::remotes::RemoteRenames;

/// How many of a source's items are named before the rest are summed into one row.
pub const NAMED_ITEMS: usize = 5;

/// What the Context Breakdown says while awaiting the Provider's answer.
pub const READING_TEXT: &str = "Asking the provider what fills this session's context…";

/// Caption shown when a Context Breakdown was answered from the Session's last
/// recorded breakdown while its Provider is not running.
pub const RECORDED_TEXT: &str = "Last measured · provider not running";

/// Why a Session's Provider gave no Context Breakdown, as the surface explains it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextBreakdownRefusal {
    /// The Provider attributes none of its context.
    Unsupported,
    /// The breakdown is not available right now (e.g. the Provider is not
    /// running and no prior breakdown was recorded, or a Subagent rides its
    /// parent's Provider). Shown beside the Session's Context Fill rather than
    /// as an error.
    Unavailable(String),
    /// The request failed, for the reason given.
    Failed(String),
}

/// One row of a breakdown, already reduced to the text it shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextRow {
    /// The occupancy the breakdown divides, against its window where known.
    Fill(String),
    /// A muted note beneath the fill (e.g. that the breakdown is recorded).
    Note(&'static str),
    Blank,
    /// A source's share, with its percentage of the window where known.
    Part {
        label: String,
        tokens: String,
        share: Option<String>,
    },
    /// An item of the source above.
    Item {
        label: String,
        tokens: String,
    },
    /// The window held back, left free, or merely not occupied.
    Capacity {
        label: &'static str,
        tokens: String,
        share: String,
    },
}

/// What the Context Breakdown surface shows right now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextBreakdownView<'a> {
    Reading,
    Rows(Vec<ContextRow>),
    Unsupported {
        provider: Option<&'a str>,
        fill: Option<String>,
    },
    Unavailable {
        reason: &'a str,
        fill: Option<String>,
    },
    Failed(&'a str),
}

/// What the surface says when a Provider does not attribute its context.
pub fn unsupported_sentence(provider: Option<&str>) -> String {
    let provider = provider.unwrap_or("This session's provider");
    format!("{provider} does not say what fills its context.")
}

/// Model state of the Context Breakdown dialog/overlay, generic over the
/// request identifier type `Id` (a `uuid::Uuid` in both Clients).
#[derive(Clone, Debug)]
pub struct ContextBreakdownDialog<Id> {
    state: DialogState<Id>,
    /// Which Session this breakdown was opened on, if known.
    session: Option<SessionReference>,
    /// The Session's own Context Fill when the reader asked: what a Provider
    /// that attributes none of it still reports.
    fill: Option<ContextFill>,
    /// The display name of the Provider asked, where the Client knows it.
    provider: Option<String>,
}

impl<Id> Default for ContextBreakdownDialog<Id> {
    fn default() -> Self {
        Self {
            state: DialogState::Closed,
            session: None,
            fill: None,
            provider: None,
        }
    }
}

#[derive(Clone, Debug)]
enum DialogState<Id> {
    Closed,
    Reading { request_id: Id },
    Read(ContextBreakdown),
    Refused(ContextBreakdownRefusal),
}

impl<Id: Copy + Eq> ContextBreakdownDialog<Id> {
    /// Opens the surface awaiting `request_id` for `session`.
    pub fn open(
        &mut self,
        session: Option<SessionReference>,
        request_id: Id,
        fill: Option<ContextFill>,
        provider: Option<String>,
    ) {
        self.state = DialogState::Reading { request_id };
        self.session = session;
        self.fill = fill;
        self.provider = provider;
    }

    pub fn close(&mut self) {
        self.state = DialogState::Closed;
        self.session = None;
    }

    pub fn is_open(&self) -> bool {
        !matches!(self.state, DialogState::Closed)
    }

    /// The Session this dialog was opened on, while open.
    pub fn session(&self) -> Option<&SessionReference> {
        self.is_open().then_some(self.session.as_ref()).flatten()
    }

    /// Re-keys the tracked Session origin when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(session) = &mut self.session {
            renames.apply_reference(session);
        }
    }

    /// Takes the Provider's answer, unless the reader has since closed the
    /// surface or asked again. Once answered, later answers are ignored.
    pub fn receive(
        &mut self,
        request_id: Id,
        result: Result<ContextBreakdown, ContextBreakdownRefusal>,
    ) -> bool {
        if !matches!(self.state, DialogState::Reading { request_id: asked } if asked == request_id)
        {
            return false;
        }
        self.state = match result {
            Ok(breakdown) => DialogState::Read(breakdown),
            Err(refusal) => DialogState::Refused(refusal),
        };
        true
    }

    /// What the surface shows right now.
    pub fn view(&self) -> ContextBreakdownView<'_> {
        match &self.state {
            DialogState::Closed | DialogState::Reading { .. } => ContextBreakdownView::Reading,
            DialogState::Read(breakdown) => ContextBreakdownView::Rows(rows(breakdown)),
            DialogState::Refused(ContextBreakdownRefusal::Unsupported) => {
                ContextBreakdownView::Unsupported {
                    provider: self.provider.as_deref(),
                    fill: self.fill.map(|fill| fill_text(fill, fill.capacity_tokens)),
                }
            }
            DialogState::Refused(ContextBreakdownRefusal::Unavailable(reason)) => {
                ContextBreakdownView::Unavailable {
                    reason,
                    fill: self.fill.map(|fill| fill_text(fill, fill.capacity_tokens)),
                }
            }
            DialogState::Refused(ContextBreakdownRefusal::Failed(message)) => {
                ContextBreakdownView::Failed(message)
            }
        }
    }
}

/// The breakdown's rows. Shares are only of the window the breakdown itself
/// names: the Session's own Context Fill may have been measured under another
/// Model by the time the answer arrives, so it is never borrowed.
pub fn rows(breakdown: &ContextBreakdown) -> Vec<ContextRow> {
    let summary = breakdown_summary(breakdown);
    let capacity = window(breakdown.fill.capacity_tokens);
    let mut rows = vec![ContextRow::Fill(fill_text(breakdown.fill, capacity))];
    if breakdown.recorded {
        rows.push(ContextRow::Note(RECORDED_TEXT));
    }
    rows.push(ContextRow::Blank);
    for part in summary.parts {
        rows.push(ContextRow::Part {
            label: part.label,
            tokens: part.tokens,
            share: part.share,
        });
        for item in part.items {
            rows.push(ContextRow::Item {
                label: item.label,
                tokens: item.tokens,
            });
        }
    }
    if !summary.capacities.is_empty() {
        rows.push(ContextRow::Blank);
        for cap in summary.capacities {
            rows.push(ContextRow::Capacity {
                label: cap.label,
                tokens: cap.tokens,
                share: cap.share,
            });
        }
    }
    rows
}

fn breakdown_items(items: &[ContextItem]) -> Vec<ContextBreakdownItem> {
    let mut items = items
        .iter()
        .filter(|item| item.tokens > 0)
        .collect::<Vec<_>>();
    items.sort_by_key(|item| std::cmp::Reverse(item.tokens));
    let rest = items.split_off(items.len().min(NAMED_ITEMS));
    let mut out = items
        .into_iter()
        .map(|item| ContextBreakdownItem {
            label: item.label.clone(),
            tokens: compact_count(item.tokens),
        })
        .collect::<Vec<_>>();
    if !rest.is_empty() {
        out.push(ContextBreakdownItem {
            label: format!("{} more", rest.len()),
            tokens: compact_count(rest.iter().map(|item| item.tokens).sum()),
        });
    }
    out
}

fn source_label(source: &ContextSource) -> &str {
    match source {
        ContextSource::SystemPrompt => "System prompt",
        ContextSource::SystemTools => "System tools",
        ContextSource::McpTools => "MCP tools",
        ContextSource::Instructions => "Instructions",
        ContextSource::Skills => "Skills",
        ContextSource::Agents => "Agents",
        ContextSource::Messages => "Messages",
        ContextSource::Other { label } => label,
        ContextSource::Unknown => "Other",
    }
}

/// A window to measure against: zero is no window at all.
fn window(capacity: Option<u64>) -> Option<u64> {
    capacity.filter(|capacity| *capacity > 0)
}

pub fn fill_text(fill: ContextFill, capacity: Option<u64>) -> String {
    let occupied = compact_count(fill.occupied_tokens);
    match window(capacity) {
        Some(capacity) => format!(
            "{occupied} of {} tokens ({})",
            compact_count(capacity),
            share(fill.occupied_tokens, capacity)
        ),
        None => format!("{occupied} tokens"),
    }
}

/// `tokens` as a whole-number percentage of `capacity`, rounding halves up
/// as the footer's Context Fill does, except that a share too small to round
/// to one percent still reads as more than nothing.
fn share(tokens: u64, capacity: u64) -> String {
    let rounded = rounded_percent(tokens, capacity);
    if rounded == 0 && tokens > 0 {
        "<1%".to_owned()
    } else {
        format!("{rounded}%")
    }
}

fn rounded_percent(tokens: u64, capacity: u64) -> u64 {
    ((u128::from(tokens) * 100 + u128::from(capacity) / 2) / u128::from(capacity)) as u64
}

// ---- Structured breakdown summary (for interactive Aside / inspector surfaces) ----

/// One named item (or `"N more"` remainder) under a [`ContextBreakdownPart`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextBreakdownItem {
    pub label: String,
    pub tokens: String,
}

/// One non-empty source inside a [`ContextBreakdownSummary`], carrying both its
/// raw token count (for proportional segmented bars) and its formatted labels.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextBreakdownPart {
    pub source: ContextSource,
    pub label: String,
    pub raw_tokens: u64,
    pub tokens: String,
    pub share: Option<String>,
    pub items: Vec<ContextBreakdownItem>,
}

/// One window-remainder row (`Reserved`, `Free`, or `Unoccupied`) in a
/// [`ContextBreakdownSummary`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextBreakdownCapacity {
    pub label: &'static str,
    pub tokens: String,
    pub share: String,
}

/// Structured projection of a [`ContextBreakdown`], sharing the same naming,
/// top-five item truncation, and capacity rules as [`rows`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextBreakdownSummary {
    /// Total occupancy written for the Details `"Total"` line (`54.2K / 200K` or `54.2K`).
    pub total_text: String,
    pub reserved_tokens: Option<u64>,
    pub free_tokens: Option<u64>,
    pub parts: Vec<ContextBreakdownPart>,
    pub capacities: Vec<ContextBreakdownCapacity>,
    /// True when the breakdown came from the Session's last recorded snapshot
    /// while its Provider was not running.
    pub recorded: bool,
}

/// Builds a [`ContextBreakdownSummary`] from a Provider's [`ContextBreakdown`].
pub fn breakdown_summary(breakdown: &ContextBreakdown) -> ContextBreakdownSummary {
    let capacity = window(breakdown.fill.capacity_tokens);
    let total_text = total_tokens_text(breakdown.fill);
    let parts = breakdown
        .parts
        .iter()
        .filter(|part| part.tokens > 0)
        .map(|part| ContextBreakdownPart {
            source: part.source.clone(),
            label: source_label(&part.source).to_owned(),
            raw_tokens: part.tokens,
            tokens: compact_count(part.tokens),
            share: capacity.map(|cap| share(part.tokens, cap)),
            items: breakdown_items(&part.items),
        })
        .collect();

    let mut capacities = Vec::new();
    let mut free_tokens = None;
    if let Some(cap) = capacity {
        let unoccupied = cap.saturating_sub(breakdown.fill.occupied_tokens);
        // What is free is what neither fills nor is held back, so it is known
        // only where the reserve is; otherwise the remainder is only said to
        // be unoccupied, since some of it may be held back.
        match breakdown.reserved_tokens {
            Some(reserved) => {
                if reserved > 0 {
                    capacities.push(ContextBreakdownCapacity {
                        label: "Reserved",
                        tokens: compact_count(reserved),
                        share: share(reserved, cap),
                    });
                }
                let free = unoccupied.saturating_sub(reserved);
                free_tokens = Some(free);
                capacities.push(ContextBreakdownCapacity {
                    label: "Free",
                    tokens: compact_count(free),
                    share: share(free, cap),
                });
            }
            None => {
                free_tokens = Some(unoccupied);
                capacities.push(ContextBreakdownCapacity {
                    label: "Unoccupied",
                    tokens: compact_count(unoccupied),
                    share: share(unoccupied, cap),
                });
            }
        }
    }

    ContextBreakdownSummary {
        total_text,
        reserved_tokens: breakdown.reserved_tokens.filter(|r| *r > 0),
        free_tokens,
        parts,
        capacities,
        recorded: breakdown.recorded,
    }
}

/// Formats occupancy for the Details `"Total"` line: `54.2K / 200K` when the
/// window is known, else `54.2K`.
pub fn total_tokens_text(fill: ContextFill) -> String {
    let occupied = compact_count(fill.occupied_tokens);
    match window(fill.capacity_tokens) {
        Some(cap) => format!("{occupied} / {}", compact_count(cap)),
        None => occupied,
    }
}

// ---- Live Prompt Cache standing (shared by TUI ComposerTop & desktop Aside) ----

/// The longest final stretch before a lapse that is counted down: a minute.
const FINAL_STRETCH_MS: u64 = 60_000;

/// How long before a pending scheduled Compaction falls due it is counted down: two minutes.
const COMPACTION_COUNTDOWN_MS: u64 = 120_000;

/// The least Lapse Penalty worth a warning, in billionths of a USD: five cents.
const LAPSE_PENALTY_FLOOR_NANO_USD: u64 = 50_000_000;

/// What stands above a Session's composer (TUI) or in its Aside telemetry (desktop)
/// for its Prompt Cache / scheduled Compaction at a moment on the Session clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromptCacheLine {
    /// The Prompt Cache is warm and in its final stretch (`seconds` counted up).
    LapsesIn { seconds: u64 },
    /// The Prompt Cache has lapsed, with optional cold-prompt cost penalty.
    Lapsed { penalty: Option<LapsePenalty> },
    /// The Prompt Cache is warm under a different Agent Selection than now stands.
    SelectionChanged { penalty: Option<LapsePenalty> },
    /// A scheduled Compaction is pending and falls due in `seconds` (counted up).
    CompactingIn { seconds: u64 },
}

impl PromptCacheLine {
    /// Whether this standing warns of a cold-cache read rather than counting down.
    pub fn is_warning(self) -> bool {
        matches!(self, Self::Lapsed { .. } | Self::SelectionChanged { .. })
    }

    /// Full TUI wording for tooltips and single-line banners.
    pub fn full_text(self) -> String {
        match self {
            Self::LapsesIn { seconds } => {
                format!("Prompt cache lapses in {}", format_countdown(seconds))
            }
            Self::Lapsed { penalty } => {
                format!("Prompt cache lapsed · {}", cold_prompt_cost(penalty))
            }
            Self::SelectionChanged { penalty } => format!(
                "Prompt cache does not cover this selection · {}",
                cold_prompt_cost(penalty)
            ),
            Self::CompactingIn { seconds } => {
                format!("Compacting in {}", format_countdown(seconds))
            }
        }
    }

    /// Compact badge label for tight spaces like the Aside metadata row or Band pill.
    pub fn short_badge(self) -> String {
        match self {
            Self::LapsesIn { seconds } => format_countdown(seconds),
            Self::CompactingIn { seconds } => format!("Compact {}", format_countdown(seconds)),
            Self::Lapsed { penalty } => match penalty {
                Some(p) => format!("Cold +~{}", compact_dollars(p.nano_usd())),
                None => "Cold".to_owned(),
            },
            Self::SelectionChanged { .. } => "Cache miss".to_owned(),
        }
    }
}

fn format_countdown(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// What the next Prompt pays for reading the context cold, shared by TUI and desktop.
pub fn cold_prompt_cost(penalty: Option<LapsePenalty>) -> String {
    match penalty {
        Some(penalty) => format!(
            "next prompt costs ~{} more",
            compact_dollars(penalty.nano_usd())
        ),
        None => "next prompt re-reads the whole context".to_owned(),
    }
}

/// Prompt Cache reading at one moment on the Session clock, and the next moment
/// that changes of its own accord.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PromptCacheReading {
    pub line: Option<PromptCacheLine>,
    pub changes_at: Option<SessionTimestamp>,
}

impl PromptCacheReading {
    pub const QUIET: Self = Self {
        line: None,
        changes_at: None,
    };

    /// Computes the standing of `snapshot`'s Prompt Cache at `now`.
    /// Quiet for Subagent Sessions and while a Turn is working.
    pub fn of(snapshot: &SessionSnapshot, now: SessionTimestamp) -> Self {
        if snapshot.session.is_subagent() || snapshot.working_since().is_some() {
            return Self::QUIET;
        }
        snapshot
            .session
            .prompt_cache
            .as_ref()
            .map_or(Self::QUIET, |cache| {
                let selection_changed = snapshot
                    .selection_changed_since_cache_written()
                    .unwrap_or(false);
                Self::of_prompt_cache(cache, selection_changed, now)
            })
    }

    fn of_prompt_cache(
        cache: &PromptCache,
        selection_changed: bool,
        now: SessionTimestamp,
    ) -> Self {
        let penalty = cache.lapse_penalty;
        if cache.has_lapsed(now) {
            return Self {
                line: worth_warning(penalty).then_some(PromptCacheLine::Lapsed { penalty }),
                changes_at: None,
            };
        }
        if selection_changed {
            return if worth_warning(penalty) {
                Self {
                    line: Some(PromptCacheLine::SelectionChanged { penalty }),
                    changes_at: Some(cache.lapses_at),
                }
            } else {
                Self::QUIET
            };
        }
        if let Some(due_at) = cache.compaction_due_at.filter(|due_at| now < *due_at) {
            if due_at.0 - now.0 <= COMPACTION_COUNTDOWN_MS {
                let (seconds, changes_at) = counting_down_to(due_at, now);
                return Self {
                    line: Some(PromptCacheLine::CompactingIn { seconds }),
                    changes_at: Some(changes_at),
                };
            }
            let counts_from = SessionTimestamp(due_at.0 - COMPACTION_COUNTDOWN_MS);
            let lapse = Self::lapse_countdown(cache, now);
            return Self {
                changes_at: Some(
                    lapse
                        .changes_at
                        .map_or(counts_from, |at| at.min(counts_from)),
                ),
                ..lapse
            };
        }
        Self::lapse_countdown(cache, now)
    }

    fn lapse_countdown(cache: &PromptCache, now: SessionTimestamp) -> Self {
        let left = cache.lapses_at.0 - now.0;
        let stretch = final_stretch_ms(cache);
        if left > stretch {
            return Self {
                line: None,
                changes_at: Some(SessionTimestamp(cache.lapses_at.0 - stretch)),
            };
        }
        let (seconds, changes_at) = counting_down_to(cache.lapses_at, now);
        Self {
            line: Some(PromptCacheLine::LapsesIn { seconds }),
            changes_at: Some(changes_at),
        }
    }
}

fn counting_down_to(moment: SessionTimestamp, now: SessionTimestamp) -> (u64, SessionTimestamp) {
    let seconds = (moment.0 - now.0).div_ceil(1_000);
    (seconds, SessionTimestamp(moment.0 - (seconds - 1) * 1_000))
}

fn worth_warning(penalty: Option<LapsePenalty>) -> bool {
    penalty.is_none_or(|penalty| penalty.nano_usd() >= LAPSE_PENALTY_FLOOR_NANO_USD)
}

fn final_stretch_ms(cache: &PromptCache) -> u64 {
    cache.lifetime_ms.map_or(FINAL_STRETCH_MS, |lifetime| {
        (lifetime / 5).min(FINAL_STRETCH_MS)
    })
}

// ---- Live Session Context Fill + Cost Telemetry ----

/// Context Fill reading derived from a Session snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextFillReading {
    pub occupied_tokens: u64,
    pub capacity_tokens: Option<u64>,
    /// Whole-number occupancy percentage (halves-up, uncapped), when capacity is known.
    pub percent: Option<u64>,
    /// Clamped `0.0..=1.0` fill ratio for bar rendering (`0.0` when capacity is unknown).
    pub fraction: f32,
    /// Headline reading: `27%` when capacity is known, else `18.4K`.
    pub headline: String,
    /// Value for the Details `"Total"` row: `54.2K / 200K` or `18.4K`.
    pub total_text: String,
    /// Compact TUI-style reading: `54.2K (27%)` or `18.4K`.
    pub compact_text: String,
}

impl ContextFillReading {
    pub fn of(fill: ContextFill) -> Self {
        let capacity = window(fill.capacity_tokens);
        let percent = capacity.map(|cap| rounded_percent(fill.occupied_tokens, cap));
        let fraction = capacity.map_or(0.0, |cap| {
            (fill.occupied_tokens as f32 / cap as f32).clamp(0.0, 1.0)
        });
        let occupied = compact_count(fill.occupied_tokens);
        let headline = match percent {
            Some(pct) => format!("{pct}%"),
            None => occupied.clone(),
        };
        let total_text = total_tokens_text(fill);
        let compact_text = match percent {
            Some(pct) => format!("{occupied} ({pct}%)"),
            None => occupied,
        };
        Self {
            occupied_tokens: fill.occupied_tokens,
            capacity_tokens: capacity,
            percent,
            fraction,
            headline,
            total_text,
            compact_text,
        }
    }

    pub fn is_high(&self) -> bool {
        self.percent.is_some_and(|p| p >= 75)
    }

    pub fn is_critical(&self) -> bool {
        self.percent.is_some_and(|p| p >= 90)
    }
}

/// Session Cost reading derived from a Session snapshot (compact TUI form and
/// plain-English hover tooltip).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionCostReading {
    /// `$0.48 ($1.42)` when descendants moved the tree total, otherwise `$1.42`.
    pub compact: String,
    pub tooltip: String,
}

impl SessionCostReading {
    pub fn of(snapshot: &SessionSnapshot) -> Option<Self> {
        let tree_total = snapshot.total_usage().and_then(|total| {
            total.cost.map(|cost| CostTotal {
                cost,
                is_partial: total.cost_is_partial,
            })
        })?;
        let tree = displayable_cost(tree_total)?;
        let own_total = snapshot.own_cost;
        let own = own_total.and_then(displayable_cost);
        let compact = match &own {
            Some(own) if *own != tree => format!("{own} ({tree})"),
            _ => tree.clone(),
        };
        let subagents = own_total.and_then(|own_t| {
            let tree_n = tree_total.cost.nano_usd();
            let own_n = own_t.cost.nano_usd();
            (tree_n > own_n && own.as_deref() != Some(tree.as_str()))
                .then(|| compact_dollars(tree_n - own_n))
        });
        let tooltip = match (&own, &subagents) {
            (Some(own), Some(sub)) => {
                format!("This session {own} · Subagents {sub} · Total {tree}")
            }
            _ => format!("Session cost {tree}"),
        };
        Some(Self { compact, tooltip })
    }
}

/// One Cost figure as a Session surface states it: a known zero only where more
/// may yet accrue, and unknown Cost never.
pub fn displayable_cost(total: CostTotal) -> Option<String> {
    if !total.cost.is_zero() {
        Some(compact_cost(total.cost))
    } else if total.is_partial {
        Some("$0.00".to_owned())
    } else {
        None
    }
}

/// Complete live telemetry reading for an open Session (Context Fill, Cost, Prompt Cache).
#[derive(Clone, Debug, PartialEq)]
pub struct SessionTelemetry {
    pub fill: Option<ContextFillReading>,
    pub cost: Option<SessionCostReading>,
    pub cache: PromptCacheReading,
}

impl SessionTelemetry {
    pub fn of(snapshot: &SessionSnapshot, now: SessionTimestamp) -> Self {
        Self {
            fill: snapshot.session.context_fill.map(ContextFillReading::of),
            cost: SessionCostReading::of(snapshot),
            cache: PromptCacheReading::of(snapshot, now),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.fill.is_none() && self.cost.is_none() && self.cache.line.is_none()
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{ContextPart, Outlook, SessionId};

    use super::*;

    #[test]
    fn rows_show_total_sources_top_five_items_plus_remainder_and_capacity() {
        let breakdown = ContextBreakdown {
            fill: ContextFill {
                occupied_tokens: 50_000,
                capacity_tokens: Some(200_000),
            },
            parts: vec![
                ContextPart {
                    source: ContextSource::SystemPrompt,
                    tokens: 500,
                    items: Vec::new(),
                },
                ContextPart {
                    source: ContextSource::Instructions,
                    tokens: 12_000,
                    items: vec![
                        ContextItem {
                            label: "zero.md".to_owned(),
                            tokens: 0,
                        },
                        ContextItem {
                            label: "a.md".to_owned(),
                            tokens: 1_000,
                        },
                        ContextItem {
                            label: "b.md".to_owned(),
                            tokens: 4_000,
                        },
                        ContextItem {
                            label: "c.md".to_owned(),
                            tokens: 2_500,
                        },
                        ContextItem {
                            label: "d.md".to_owned(),
                            tokens: 1_500,
                        },
                        ContextItem {
                            label: "e.md".to_owned(),
                            tokens: 1_200,
                        },
                        ContextItem {
                            label: "f.md".to_owned(),
                            tokens: 900,
                        },
                        ContextItem {
                            label: "g.md".to_owned(),
                            tokens: 900,
                        },
                    ],
                },
                ContextPart {
                    source: ContextSource::Messages,
                    tokens: 0,
                    items: Vec::new(),
                },
            ],
            reserved_tokens: Some(30_000),
            recorded: false,
        };
        let rows = rows(&breakdown);
        assert_eq!(
            rows,
            vec![
                ContextRow::Fill("50K of 200K tokens (25%)".to_owned()),
                ContextRow::Blank,
                ContextRow::Part {
                    label: "System prompt".to_owned(),
                    tokens: "500".to_owned(),
                    share: Some("<1%".to_owned()),
                },
                ContextRow::Part {
                    label: "Instructions".to_owned(),
                    tokens: "12K".to_owned(),
                    share: Some("6%".to_owned()),
                },
                ContextRow::Item {
                    label: "b.md".to_owned(),
                    tokens: "4K".to_owned(),
                },
                ContextRow::Item {
                    label: "c.md".to_owned(),
                    tokens: "2.5K".to_owned(),
                },
                ContextRow::Item {
                    label: "d.md".to_owned(),
                    tokens: "1.5K".to_owned(),
                },
                ContextRow::Item {
                    label: "e.md".to_owned(),
                    tokens: "1.2K".to_owned(),
                },
                ContextRow::Item {
                    label: "a.md".to_owned(),
                    tokens: "1K".to_owned(),
                },
                ContextRow::Item {
                    label: "2 more".to_owned(),
                    tokens: "1.8K".to_owned(),
                },
                ContextRow::Blank,
                ContextRow::Capacity {
                    label: "Reserved",
                    tokens: "30K".to_owned(),
                    share: "15%".to_owned(),
                },
                ContextRow::Capacity {
                    label: "Free",
                    tokens: "120K".to_owned(),
                    share: "60%".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn rows_without_reserve_show_unoccupied() {
        let breakdown = ContextBreakdown {
            fill: ContextFill {
                occupied_tokens: 40_000,
                capacity_tokens: Some(100_000),
            },
            parts: vec![],
            reserved_tokens: None,
            recorded: false,
        };
        assert_eq!(
            rows(&breakdown),
            vec![
                ContextRow::Fill("40K of 100K tokens (40%)".to_owned()),
                ContextRow::Blank,
                ContextRow::Blank,
                ContextRow::Capacity {
                    label: "Unoccupied",
                    tokens: "60K".to_owned(),
                    share: "60%".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn dialog_ignores_stale_and_duplicate_answers_and_shows_unsupported_with_fill() {
        let session = SessionReference::new(Outlook::Local, SessionId::new());
        let mut dialog = ContextBreakdownDialog::<u64>::default();
        dialog.open(
            Some(session.clone()),
            1,
            Some(ContextFill {
                occupied_tokens: 18_400,
                capacity_tokens: Some(128_000),
            }),
            Some("Codex".to_owned()),
        );
        assert!(dialog.is_open());
        assert_eq!(dialog.session(), Some(&session));
        assert_eq!(dialog.view(), ContextBreakdownView::Reading);

        // Stale request id is ignored.
        assert!(!dialog.receive(99, Err(ContextBreakdownRefusal::Failed("stale".to_owned()))));
        assert_eq!(dialog.view(), ContextBreakdownView::Reading);

        // Matching answer lands.
        assert!(dialog.receive(1, Err(ContextBreakdownRefusal::Unsupported)));
        assert_eq!(
            dialog.view(),
            ContextBreakdownView::Unsupported {
                provider: Some("Codex"),
                fill: Some("18.4K of 128K tokens (14%)".to_owned()),
            }
        );
        assert_eq!(
            unsupported_sentence(Some("Codex")),
            "Codex does not say what fills its context."
        );
        assert_eq!(
            unsupported_sentence(None),
            "This session's provider does not say what fills its context."
        );

        // Once answered, another answer for the same id is ignored.
        assert!(!dialog.receive(1, Err(ContextBreakdownRefusal::Failed("late".to_owned()))));
        assert!(matches!(
            dialog.view(),
            ContextBreakdownView::Unsupported { .. }
        ));
    }

    #[test]
    fn breakdown_summary_projects_total_parts_top_items_and_capacities() {
        let breakdown = ContextBreakdown {
            fill: ContextFill {
                occupied_tokens: 54_200,
                capacity_tokens: Some(200_000),
            },
            parts: vec![
                ContextPart {
                    source: ContextSource::SystemPrompt,
                    tokens: 3_400,
                    items: Vec::new(),
                },
                ContextPart {
                    source: ContextSource::Instructions,
                    tokens: 14_800,
                    items: vec![
                        ContextItem {
                            label: "a.md".to_owned(),
                            tokens: 4_800,
                        },
                        ContextItem {
                            label: "b.md".to_owned(),
                            tokens: 3_600,
                        },
                        ContextItem {
                            label: "c.md".to_owned(),
                            tokens: 2_400,
                        },
                        ContextItem {
                            label: "d.md".to_owned(),
                            tokens: 1_500,
                        },
                        ContextItem {
                            label: "e.md".to_owned(),
                            tokens: 1_100,
                        },
                        ContextItem {
                            label: "f.md".to_owned(),
                            tokens: 800,
                        },
                        ContextItem {
                            label: "g.md".to_owned(),
                            tokens: 600,
                        },
                    ],
                },
                ContextPart {
                    source: ContextSource::Messages,
                    tokens: 0,
                    items: Vec::new(),
                },
            ],
            reserved_tokens: Some(33_000),
            recorded: false,
        };
        let summary = breakdown_summary(&breakdown);
        assert_eq!(summary.total_text, "54.2K / 200K");
        assert_eq!(summary.parts.len(), 2);
        assert_eq!(summary.parts[0].label, "System prompt");
        assert_eq!(summary.parts[0].tokens, "3.4K");
        assert_eq!(summary.parts[0].share.as_deref(), Some("2%"));
        assert_eq!(summary.parts[1].items.len(), 6);
        assert_eq!(
            summary.parts[1].items[5],
            ContextBreakdownItem {
                label: "2 more".to_owned(),
                tokens: "1.4K".to_owned(),
            }
        );
        assert_eq!(summary.reserved_tokens, Some(33_000));
        assert_eq!(summary.free_tokens, Some(112_800));
        assert_eq!(summary.capacities.len(), 2);
        assert_eq!(summary.capacities[0].label, "Reserved");
        assert_eq!(summary.capacities[1].label, "Free");
    }

    #[test]
    fn session_telemetry_reads_fill_own_and_tree_cost_and_prompt_cache_wording() {
        use crate::fixtures::snapshot;
        use shaman_protocol::Cost;

        let mut snap = snapshot();
        assert!(SessionTelemetry::of(&snap, SessionTimestamp(10_000)).is_empty());

        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        });
        snap.total_cost = Some(CostTotal {
            cost: Cost::from_usd(1.42).unwrap(),
            is_partial: false,
        });
        snap.own_cost = Some(CostTotal {
            cost: Cost::from_usd(0.48).unwrap(),
            is_partial: false,
        });
        snap.session.prompt_cache = Some(PromptCache {
            lapses_at: SessionTimestamp(50_000),
            lifetime_ms: Some(300_000),
            lapse_penalty: Some(LapsePenalty::from_nano_usd(380_000_000)),
            compaction_due_at: None,
            written_in: None,
            written_by: shaman_protocol::ModelId::new("claude-opus-4-6"),
            write_price: shaman_protocol::CacheWritePrice::Default,
            prompt_limit_tokens: None,
        });

        // Final stretch countdown (42s left).
        let counting = SessionTelemetry::of(&snap, SessionTimestamp(8_000));
        assert!(!counting.is_empty());
        let fill = counting.fill.as_ref().unwrap();
        assert_eq!(fill.headline, "27%");
        assert_eq!(fill.total_text, "54.2K / 200K");
        assert!(!fill.is_high());

        let cost = counting.cost.as_ref().unwrap();
        assert_eq!(cost.compact, "$0.48 ($1.42)");
        assert_eq!(
            cost.tooltip,
            "This session $0.48 · Subagents $0.94 · Total $1.42"
        );

        let line = counting.cache.line.unwrap();
        assert!(!line.is_warning());
        assert_eq!(line.short_badge(), "0:42");
        assert_eq!(line.full_text(), "Prompt cache lapses in 0:42");
        assert_eq!(counting.cache.changes_at, Some(SessionTimestamp(9_000)));

        // After lapse: warning + penalty wording.
        let lapsed = SessionTelemetry::of(&snap, SessionTimestamp(55_000));
        let line = lapsed.cache.line.unwrap();
        assert!(line.is_warning());
        assert_eq!(line.short_badge(), "Cold +~$0.38");
        assert_eq!(
            line.full_text(),
            "Prompt cache lapsed · next prompt costs ~$0.38 more"
        );
        assert_eq!(lapsed.cache.changes_at, None);

        // Unknown capacity & partial-zero cost.
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 18_400,
            capacity_tokens: None,
        });
        snap.total_cost = Some(CostTotal {
            cost: Cost::from_nano_usd(0),
            is_partial: true,
        });
        snap.own_cost = None;
        snap.session.prompt_cache = None;
        let sparse = SessionTelemetry::of(&snap, SessionTimestamp(55_000));
        let fill = sparse.fill.unwrap();
        assert_eq!(fill.headline, "18.4K");
        assert_eq!(fill.total_text, "18.4K");
        assert_eq!(fill.percent, None);
        let cost = sparse.cost.unwrap();
        assert_eq!(cost.compact, "$0.00");
        assert_eq!(cost.tooltip, "Session cost $0.00");
    }

    #[test]
    fn recorded_breakdown_emits_note_row_and_marks_summary() {
        let breakdown = ContextBreakdown {
            fill: ContextFill {
                occupied_tokens: 40_000,
                capacity_tokens: Some(100_000),
            },
            parts: vec![ContextPart {
                source: ContextSource::Messages,
                tokens: 40_000,
                items: Vec::new(),
            }],
            reserved_tokens: None,
            recorded: true,
        };
        let rendered = rows(&breakdown);
        assert_eq!(
            rendered[..3],
            [
                ContextRow::Fill("40K of 100K tokens (40%)".to_owned()),
                ContextRow::Note(RECORDED_TEXT),
                ContextRow::Blank,
            ]
        );
        assert!(breakdown_summary(&breakdown).recorded);
    }

    #[test]
    fn dialog_shows_unavailable_reason_beside_persisted_fill() {
        let mut dialog = ContextBreakdownDialog::<u64>::default();
        dialog.open(
            None,
            1,
            Some(ContextFill {
                occupied_tokens: 18_400,
                capacity_tokens: Some(128_000),
            }),
            Some("Claude".to_owned()),
        );
        assert!(dialog.receive(
            1,
            Err(ContextBreakdownRefusal::Unavailable(
                "provider not running".to_owned(),
            )),
        ));
        assert_eq!(
            dialog.view(),
            ContextBreakdownView::Unavailable {
                reason: "provider not running",
                fill: Some("18.4K of 128K tokens (14%)".to_owned()),
            }
        );
    }
}
