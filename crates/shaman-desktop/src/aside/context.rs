//! The Aside's Context & Cost section (and its Band fallback pill while the Aside is shut).
//!
//! Displays live context occupancy, session cost (own vs tree total), and prompt-cache standing
//! from [`SessionTelemetry`] (ADR-0084) using the flat, zero-box layout matching the Aside's
//! Subagents and Changes sections:
//! - Collapsed: `Context 27%` header + `Details ▾`, full-width fill bar (upgrading to segmented
//!   composition once a breakdown has been read), and a flat metadata line with `Cost $0.48 ($1.42)`
//!   on the left and compact prompt-cache status on the right (carrying the full TUI wording in its
//!   hover tooltip).
//! - Expanded (`Details`): `Total 54.2K / 200K` at the top, followed by expandable source rows and
//!   `Reserved` / `Free` (or `Unoccupied`) when attributed by the Provider (and no noisy persistent
//!   boilerplate when unattributed), plus `Compact context`.
//! - Hidden on the Landing, Provisional Sessions, and open Sessions with no context, cost, or cache
//!   telemetry yet.

use std::time::Duration;

use rune::{Color, Cursor, El, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Spinner};
use shaman_client_model::client::CommandAvailability;
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::context::{
    ContextBreakdownRefusal, ContextBreakdownSummary, ContextFillReading, PromptCacheLine,
    PromptCacheReading, RECORDED_TEXT, SessionTelemetry, breakdown_summary,
};
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{
    ContextBreakdown, ContextFill, ContextSource, SessionReference, SessionSnapshot, TurnId,
};
use uuid::Uuid;

use crate::run::Ask;
use crate::window::Window;

/// Element keys for the Aside Context section and Band fallback pill.
pub(crate) const ASIDE_CONTEXT_KEY: &str = "aside-context";
pub(crate) const ASIDE_CONTEXT_HEADER_KEY: &str = "aside-context-header";
pub(crate) const ASIDE_CONTEXT_FILL_KEY: &str = "aside-context-fill";
pub(crate) const ASIDE_CONTEXT_TOGGLE_KEY: &str = "aside-context-details-toggle";
pub(crate) const ASIDE_CONTEXT_BAR_KEY: &str = "aside-context-bar";
pub(crate) const ASIDE_CONTEXT_COST_KEY: &str = "aside-context-cost";
pub(crate) const ASIDE_CONTEXT_CACHE_KEY: &str = "aside-context-cache";
pub(crate) const ASIDE_CONTEXT_DETAILS_KEY: &str = "aside-context-details";
pub(crate) const ASIDE_CONTEXT_TOTAL_KEY: &str = "aside-context-total";
pub(crate) const ASIDE_CONTEXT_LOADING_KEY: &str = "aside-context-loading";
pub(crate) const ASIDE_CONTEXT_RECORDED_KEY: &str = "aside-context-recorded";
pub(crate) const ASIDE_CONTEXT_UNAVAILABLE_KEY: &str = "aside-context-unavailable";
pub(crate) const ASIDE_CONTEXT_ERROR_KEY: &str = "aside-context-error";
pub(crate) const ASIDE_CONTEXT_RETRY_KEY: &str = "aside-context-retry";
pub(crate) const ASIDE_CONTEXT_COMPACT_KEY: &str = "aside-context-compact";

pub(crate) const BAND_CONTEXT_PILL_KEY: &str = "band-context-pill";
pub(crate) const BAND_CONTEXT_FILL_KEY: &str = "band-context-fill";
pub(crate) const BAND_CONTEXT_COST_KEY: &str = "band-context-cost";
pub(crate) const BAND_CONTEXT_CACHE_KEY: &str = "band-context-cache";

/// Key of source row `index` inside the expanded Details breakdown.
pub(crate) fn part_row_key(index: usize) -> String {
    format!("aside-context-part-{index}")
}

/// Key of item row `item_index` under source `part_index` inside the expanded Details breakdown.
pub(crate) fn item_row_key(part_index: usize, item_index: usize) -> String {
    format!("aside-context-part-{part_index}-item-{item_index}")
}

/// Key of capacity row (`reserved`, `free`, `unoccupied`) inside the expanded Details breakdown.
pub(crate) fn capacity_row_key(label: &str) -> String {
    format!("aside-context-capacity-{}", label.to_ascii_lowercase())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct BreakdownStamp {
    fill: Option<ContextFill>,
    latest_turn: Option<TurnId>,
}

impl BreakdownStamp {
    fn of(snapshot: &SessionSnapshot) -> Self {
        Self {
            fill: snapshot.session.context_fill,
            latest_turn: snapshot.turns.last().map(|turn| turn.id),
        }
    }
}

#[derive(Clone, Debug, Default)]
enum BreakdownState {
    #[default]
    Idle,
    Reading {
        request_id: Uuid,
        stamp: BreakdownStamp,
    },
    Read {
        summary: ContextBreakdownSummary,
        stamp: BreakdownStamp,
    },
    Unsupported,
    Unavailable {
        message: String,
        stamp: BreakdownStamp,
    },
    Failed {
        message: String,
        stamp: BreakdownStamp,
    },
}

impl BreakdownState {
    fn is_stale_for(&self, current: BreakdownStamp) -> bool {
        match self {
            Self::Reading { stamp, .. } | Self::Failed { stamp, .. } => stamp.fill != current.fill,
            Self::Read { summary, stamp } => {
                stamp.fill != current.fill
                    || (summary.recorded && stamp.latest_turn != current.latest_turn)
            }
            Self::Unavailable { stamp, .. } => *stamp != current,
            Self::Idle | Self::Unsupported => false,
        }
    }
}

/// Per-window state for the Aside's Context & Cost section.
#[derive(Clone, Debug, Default)]
pub(crate) struct AsideContextState {
    session: Option<SessionReference>,
    pub(crate) detail_open: bool,
    pub(crate) expanded_source: Option<usize>,
    breakdown: BreakdownState,
    pub(crate) section_h: f32,
    last_cache_line: Option<PromptCacheLine>,
}

impl AsideContextState {
    pub(crate) fn note_height(&mut self, height: f32) {
        if (self.section_h - height).abs() > 0.5 {
            self.section_h = height;
        }
    }

    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(session) = &mut self.session {
            renames.apply_reference(session);
        }
    }

    /// Poses a pre-loaded breakdown for debug/test scenes with no Server behind them.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_breakdown(
        &mut self,
        session: SessionReference,
        fill: Option<ContextFill>,
        breakdown: ContextBreakdown,
        expanded_source: Option<usize>,
    ) {
        self.session = Some(session);
        self.detail_open = true;
        self.expanded_source = expanded_source;
        self.breakdown = BreakdownState::Read {
            summary: breakdown_summary(&breakdown),
            stamp: BreakdownStamp {
                fill,
                latest_turn: None,
            },
        };
    }

    fn reset_for_session(&mut self, session: Option<SessionReference>) {
        self.session = session;
        self.detail_open = false;
        self.expanded_source = None;
        self.breakdown = BreakdownState::Idle;
        self.section_h = 0.0;
        self.last_cache_line = None;
    }

    fn fresh_summary(&self, current: BreakdownStamp) -> Option<&ContextBreakdownSummary> {
        match &self.breakdown {
            BreakdownState::Read { summary, .. } if !self.breakdown.is_stale_for(current) => {
                Some(summary)
            }
            _ => None,
        }
    }

    fn needs_fetch(&self, current: BreakdownStamp) -> bool {
        matches!(self.breakdown, BreakdownState::Idle) || self.breakdown.is_stale_for(current)
    }

    pub(crate) fn expects(&self, request_id: Uuid) -> bool {
        matches!(
            self.breakdown,
            BreakdownState::Reading {
                request_id: asked,
                ..
            } if asked == request_id
        )
    }

    pub(crate) fn receive(
        &mut self,
        request_id: Uuid,
        result: Result<ContextBreakdown, ContextBreakdownRefusal>,
    ) -> bool {
        let BreakdownState::Reading {
            request_id: asked,
            stamp,
        } = self.breakdown
        else {
            return false;
        };
        if asked != request_id {
            return false;
        }
        self.breakdown = match result {
            Ok(breakdown) => BreakdownState::Read {
                summary: breakdown_summary(&breakdown),
                stamp,
            },
            Err(ContextBreakdownRefusal::Unsupported) => BreakdownState::Unsupported,
            Err(ContextBreakdownRefusal::Unavailable(message)) => {
                BreakdownState::Unavailable { message, stamp }
            }
            Err(ContextBreakdownRefusal::Failed(message)) => {
                BreakdownState::Failed { message, stamp }
            }
        };
        true
    }
}

impl Window {
    /// Toggles the Aside Context section's inline Details breakdown, asking the Provider once
    /// when opened if no fresh breakdown is already cached.
    pub(crate) fn toggle_aside_context_details(&mut self) {
        self.sync_aside_context();
        self.aside_state.context.detail_open = !self.aside_state.context.detail_open;
        if self.aside_state.context.detail_open {
            self.request_aside_context_breakdown_if_needed();
        }
    }

    /// Retries a failed Context Breakdown read inside the Aside's Details section.
    pub(crate) fn retry_aside_context_breakdown(&mut self) {
        self.sync_aside_context();
        self.aside_state.context.breakdown = BreakdownState::Idle;
        self.request_aside_context_breakdown_if_needed();
    }

    /// Keeps the Aside's cached breakdown aligned with the open Session and its current
    /// `context_fill`: switching Sessions resets it, and a changed `context_fill` invalidates a
    /// stale breakdown (re-fetching immediately if Details is currently open).
    pub(crate) fn sync_aside_context(&mut self) -> bool {
        let open_ref = self.model.open().reference().cloned();
        if open_ref != self.aside_state.context.session {
            self.aside_state.context.reset_for_session(open_ref);
            return false;
        }
        let Some(snapshot) = self.model.open().snapshot() else {
            return false;
        };
        let current = BreakdownStamp::of(snapshot);
        if !self.aside_state.context.breakdown.is_stale_for(current) {
            return false;
        }
        self.aside_state.context.breakdown = BreakdownState::Idle;
        if self.aside_state.context.detail_open {
            self.request_aside_context_breakdown_if_needed();
        }
        true
    }

    fn request_aside_context_breakdown_if_needed(&mut self) {
        let Some(session) = self.model.open().reference().cloned() else {
            return;
        };
        if self.model.open_session_is_unreachable() {
            return;
        }
        let current = self
            .model
            .open()
            .snapshot()
            .map(BreakdownStamp::of)
            .unwrap_or_default();
        if !self.aside_state.context.needs_fetch(current) {
            return;
        }
        let request_id = Uuid::new_v4();
        self.aside_state.context.breakdown = BreakdownState::Reading {
            request_id,
            stamp: current,
        };
        self.reply(vec![Ask::Runtime(RuntimeRequest::ReadContextBreakdown {
            session,
            request_id,
        })]);
    }
}

/// Polled on every frame: syncs the Aside's breakdown cache, reads the open Session's live
/// Prompt Cache standing directly, schedules the next wakeup when a countdown or lapse boundary
/// lies ahead, and asks for a redraw whenever the displayed cache line changes.
pub(crate) fn poll_cache_tick(window: &mut Window, tx: &mut Tx) -> bool {
    let mut changed = window.sync_aside_context();
    let reading = window
        .model
        .open()
        .snapshot()
        .filter(|_| window.model.open().opening_error().is_none())
        .map(|snapshot| {
            let now = window.session_clock.now();
            (PromptCacheReading::of(snapshot, now), now)
        });
    let Some((reading, now)) = reading else {
        changed |= window.aside_state.context.last_cache_line.take().is_some();
        return changed;
    };
    if let Some(changes_at) = reading.changes_at
        && changes_at > now
    {
        tx.wake_after(Duration::from_millis(changes_at.0 - now.0));
    }
    if reading.line != window.aside_state.context.last_cache_line {
        window.aside_state.context.last_cache_line = reading.line;
        changed = true;
    }
    changed
}

/// Reads the open Session's snapshot and non-empty telemetry when ready to draw.
fn open_telemetry(window: &Window) -> Option<(&SessionSnapshot, SessionTelemetry)> {
    let snapshot = window.model.open().snapshot()?;
    if window.model.open().opening_error().is_some() {
        return None;
    }
    let telemetry = SessionTelemetry::of(snapshot, window.session_clock.now());
    (!telemetry.is_empty()).then_some((snapshot, telemetry))
}

/// Draws the Aside's top Context & Cost section (B1 flat layout), or `None` when no open Session
/// carries context, cost, or prompt-cache telemetry yet.
pub(crate) fn view(window: &Window, kit: &Kit) -> Option<El> {
    let (snapshot, telemetry) = open_telemetry(window)?;

    let c = &kit.c;
    let state = &window.aside_state.context;
    let expanded = state.detail_open;
    let current = BreakdownStamp::of(snapshot);
    let cached_summary = state.fresh_summary(current);

    // Header: `Context 27%` on the left (matching `Subagents 2` / `Changes 1`), `Details ▾` on the right.
    let mut title_row = row().gap(5.0).center_y().child(
        text("Context")
            .key(ASIDE_CONTEXT_HEADER_KEY)
            .font(kit.ty.small_medium)
            .color(c.text_muted),
    );
    if let Some(fill) = &telemetry.fill {
        title_row = title_row.child(
            text(fill.headline.clone())
                .key(ASIDE_CONTEXT_FILL_KEY)
                .font(kit.ty.small_medium)
                .color(fill_text_color(fill, kit)),
        );
    }

    let header_label = match &telemetry.fill {
        Some(fill) => format!("Context {}", fill.headline),
        None => "Context".to_owned(),
    };
    let header = row()
        .w_full()
        .px(8.0)
        .pb(4.0)
        .justify_between()
        .center_y()
        .role("heading")
        .label(header_label)
        .child(title_row)
        .child(details_toggle_button(expanded, kit));

    let mut body = col().w_full().px(8.0).gap(6.0);

    // Fill bar (clickable to toggle Details). Shown only when window capacity or breakdown parts
    // are known, so an unknown window never draws a fabricated percentage bar.
    if let Some(fill) = &telemetry.fill
        && let Some(bar) = context_bar(fill, cached_summary, 6.0, kit)
    {
        let bar_trigger = kit
            .interactive(col().w_full().py(2.0).radius(kit.radius.sm).child(bar))
            .key(ASIDE_CONTEXT_BAR_KEY)
            .role("button")
            .label(format!("Context {}, toggle details", fill.compact_text))
            .expanded(expanded)
            .cursor(Cursor::Pointer)
            .preserve_focus_on_press(true)
            .on_press(Window::toggle_aside_context_details);
        body = body.child(bar_trigger);
    }

    // Flat metadata row beneath the bar: `Cost $0.48 ($1.42)` on left, compact cache badge on right.
    if telemetry.cost.is_some() || telemetry.cache.line.is_some() {
        let mut meta = row()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .justify_between()
            .center_y();
        if let Some(cost) = &telemetry.cost {
            meta = meta.child(
                row()
                    .key(ASIDE_CONTEXT_COST_KEY)
                    .role("group")
                    .label(cost.tooltip.clone())
                    .gap(5.0)
                    .center_y()
                    .min_w(0.0)
                    .help(cost.tooltip.clone())
                    .child(text("Cost").font(kit.ty.small).color(c.text_faint))
                    .child(
                        text(cost.compact.clone())
                            .font(kit.ty.mono)
                            .color(c.text_base)
                            .truncate()
                            .min_w(0.0),
                    ),
            );
        } else {
            meta = meta.child(el().grow(1.0).a11y_hidden());
        }
        if let Some(line) = telemetry.cache.line {
            let full = line.full_text();
            meta = meta.child(
                cache_badge_row(line, 5.0, kit)
                    .key(ASIDE_CONTEXT_CACHE_KEY)
                    .role("status")
                    .label(full.clone())
                    .help(full),
            );
        }
        body = body.child(meta);
    }

    if expanded {
        body = body.child(details_view(
            window,
            &telemetry,
            cached_summary,
            snapshot.session.is_subagent(),
            kit,
        ));
    }

    Some(
        col()
            .key(ASIDE_CONTEXT_KEY)
            .role("region")
            .label("Context")
            .w_full()
            .min_w(0.0)
            .gap(2.0)
            .on_layout(|w: &mut Window, rect| {
                w.aside_state.context.note_height(rect[3]);
            })
            .child(header)
            .child(body),
    )
}

/// Compact Band fallback telemetry pill shown ONLY while the Aside is closed and the open Session
/// carries context, cost, or prompt-cache telemetry. Pressing it reopens the Aside.
pub(crate) fn band_fallback_pill(window: &Window, kit: &Kit) -> Option<El> {
    if window.panes.aside.is_open() {
        return None;
    }
    let (_, telemetry) = open_telemetry(window)?;

    let c = &kit.c;
    let mut pill = row()
        .h(26.0)
        .px(8.0)
        .gap(7.0)
        .center_y()
        .radius(kit.radius.md)
        .fill(c.layer_02)
        .border(1.0, c.border_muted);

    let mut spoken = Vec::new();
    let mut has_prev = false;

    if let Some(fill) = &telemetry.fill {
        if fill.capacity_tokens.is_some() {
            pill = pill.child(mini_fill_bar(28.0, 5.0, fill, kit));
        }
        pill = pill.child(
            text(fill.headline.clone())
                .key(BAND_CONTEXT_FILL_KEY)
                .font(kit.ty.small_medium)
                .color(if fill.is_high() {
                    fill_text_color(fill, kit)
                } else {
                    c.text_base
                })
                .nowrap(),
        );
        spoken.push(format!("Context {}", fill.compact_text));
        has_prev = true;
    }

    if let Some(cost) = &telemetry.cost {
        if has_prev {
            pill = pill.child(el().w(1.0).h(12.0).fill(c.border_base).a11y_hidden());
        }
        pill = pill.child(
            text(cost.compact.clone())
                .key(BAND_CONTEXT_COST_KEY)
                .font(kit.ty.mono)
                .color(c.text_muted)
                .nowrap(),
        );
        spoken.push(cost.tooltip.clone());
        has_prev = true;
    }

    if let Some(line) = telemetry.cache.line {
        if has_prev {
            pill = pill.child(el().w(1.0).h(12.0).fill(c.border_base).a11y_hidden());
        }
        pill = pill.child(cache_badge_row(line, 6.0, kit).key(BAND_CONTEXT_CACHE_KEY));
        spoken.push(line.full_text());
    }

    let tip = match telemetry.cache.line {
        Some(line) => format!("{} — open aside", line.full_text()),
        None => "Open aside to inspect context and cost".to_owned(),
    };
    Some(
        kit.interactive(pill)
            .key(BAND_CONTEXT_PILL_KEY)
            .role("button")
            .label(spoken.join(", "))
            .help(tip)
            .cursor(Cursor::Pointer)
            .preserve_focus_on_press(true)
            .on_press_tx(Window::toggle_aside),
    )
}

fn cache_badge_row(line: PromptCacheLine, dot_size: f32, kit: &Kit) -> El {
    let c = &kit.c;
    let is_warning = line.is_warning();
    row()
        .gap(4.0)
        .center_y()
        .child(
            el().w(dot_size)
                .h(dot_size)
                .radius(999.0)
                .fill(if is_warning {
                    c.warning.icon
                } else {
                    c.icon_muted
                })
                .a11y_hidden(),
        )
        .child(
            text(line.short_badge())
                .font(kit.ty.small)
                .color(if is_warning {
                    c.warning.fg
                } else {
                    c.text_muted
                })
                .nowrap(),
        )
}

fn details_view(
    window: &Window,
    telemetry: &SessionTelemetry,
    cached_summary: Option<&ContextBreakdownSummary>,
    is_subagent: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let state = &window.aside_state.context;
    let mut block = col()
        .key(ASIDE_CONTEXT_DETAILS_KEY)
        .w_full()
        .min_w(0.0)
        .gap(5.0);

    // Top `Total` line (`54.2K / 200K` or `18.4K`), shown only when Details is expanded.
    let total_text = cached_summary
        .map(|s| s.total_text.clone())
        .or_else(|| telemetry.fill.as_ref().map(|f| f.total_text.clone()));
    if let Some(total) = total_text {
        block = block.child(
            row()
                .w_full()
                .min_w(0.0)
                .px(4.0)
                .py(3.0)
                .justify_between()
                .center_y()
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
                .child(text("Total").font(kit.ty.small_medium).color(c.text_base))
                .child(
                    text(total)
                        .key(ASIDE_CONTEXT_TOTAL_KEY)
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .nowrap(),
                ),
        );
    }

    match &state.breakdown {
        BreakdownState::Reading { .. } => {
            block = block.child(
                row()
                    .key(ASIDE_CONTEXT_LOADING_KEY)
                    .w_full()
                    .px(4.0)
                    .py(3.0)
                    .gap(6.0)
                    .center_y()
                    .child(Spinner::new().size(12.0).build(kit))
                    .child(
                        text("Reading breakdown…")
                            .font(kit.ty.small)
                            .color(c.text_muted),
                    ),
            );
        }
        BreakdownState::Read { summary, .. } if cached_summary.is_some() => {
            if summary.recorded {
                block = block.child(
                    text(RECORDED_TEXT)
                        .key(ASIDE_CONTEXT_RECORDED_KEY)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .px(4.0)
                        .wrap()
                        .w_full()
                        .min_w(0.0),
                );
            }
            block = block.child(breakdown_rows(summary, state.expanded_source, kit));
        }
        BreakdownState::Unavailable { message, .. } => {
            block = block.child(
                text(message.clone())
                    .key(ASIDE_CONTEXT_UNAVAILABLE_KEY)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .px(4.0)
                    .wrap()
                    .w_full()
                    .min_w(0.0),
            );
        }
        BreakdownState::Failed { message, .. } => {
            block = block.child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .px(4.0)
                    .gap(4.0)
                    .child(
                        text(message.clone())
                            .key(ASIDE_CONTEXT_ERROR_KEY)
                            .font(kit.ty.small)
                            .color(c.danger.fg)
                            .wrap()
                            .w_full()
                            .min_w(0.0),
                    )
                    .child(
                        row().child(
                            Button::new("Try again")
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Mini)
                                .on_press(Window::retry_aside_context_breakdown)
                                .build(kit)
                                .key(ASIDE_CONTEXT_RETRY_KEY)
                                .preserve_focus_on_press(true),
                        ),
                    ),
            );
        }
        // Unsupported or Idle: stay quiet (no persistent boilerplate when provider omits breakdown).
        BreakdownState::Unsupported | BreakdownState::Idle | BreakdownState::Read { .. } => {}
    }

    // `Compact context` action (omitted on Subagent sessions; honours model command availability).
    if !is_subagent {
        let availability = window.model.command_availability(
            SemanticCommandId::SessionCompact,
            &window.availability_context(),
        );
        let (enabled, disabled_reason) = match availability {
            CommandAvailability::Available => (true, None),
            CommandAvailability::Unavailable(reason) => (false, Some(reason)),
        };
        let mut compact = Button::new("Compact context")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .disabled(!enabled)
            .on_press_tx(|w: &mut Window, tx: &mut Tx| {
                let _ = w.run_command(SemanticCommandId::SessionCompact, tx);
            })
            .build(kit)
            .key(ASIDE_CONTEXT_COMPACT_KEY)
            .w_full()
            .preserve_focus_on_press(true);
        if let Some(reason) = disabled_reason {
            compact = compact.help(reason);
        }
        block = block.child(col().w_full().pt(3.0).child(compact));
    }

    block
}

fn breakdown_rows(
    summary: &ContextBreakdownSummary,
    expanded_source: Option<usize>,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut list = col().w_full().gap(3.0);

    for (idx, part) in summary.parts.iter().enumerate() {
        let has_items = !part.items.is_empty();
        let expanded = expanded_source == Some(idx);
        let spoken = match &part.share {
            Some(share) => format!("{}, {} tokens, {share}", part.label, part.tokens),
            None => format!("{}, {} tokens", part.label, part.tokens),
        };

        let mut line = row()
            .w_full()
            .min_w(0.0)
            .py(2.0)
            .px(4.0)
            .gap(6.0)
            .center_y()
            .radius(kit.radius.sm)
            .child(
                el().w(7.0)
                    .h(7.0)
                    .radius(2.0)
                    .fill(source_color(&part.source, kit))
                    .a11y_hidden(),
            )
            .child(
                row()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(4.0)
                    .center_y()
                    .child(
                        text(part.label.clone())
                            .font(kit.ty.small)
                            .color(c.text_base)
                            .truncate()
                            .min_w(0.0),
                    )
                    .children(has_items.then(|| {
                        icon(
                            if expanded {
                                kit.glyph.triangle_down
                            } else {
                                kit.glyph.triangle_right
                            },
                            9.0,
                        )
                        .color(c.icon_faint)
                    })),
            )
            .child(
                text(part.tokens.clone())
                    .font(kit.ty.mono)
                    .color(c.text_base)
                    .nowrap(),
            );
        if let Some(share) = &part.share {
            line = line.child(
                row().w(30.0).justify_end().child(
                    text(share.clone())
                        .font(kit.ty.mono)
                        .color(c.text_muted)
                        .nowrap(),
                ),
            );
        }

        let row_key = part_row_key(idx);
        if has_items {
            line = kit
                .interactive(line)
                .key(row_key)
                .role("button")
                .label(spoken)
                .expanded(expanded)
                .cursor(Cursor::Pointer)
                .preserve_focus_on_press(true)
                .on_press(move |w: &mut Window| {
                    let cur = w.aside_state.context.expanded_source;
                    w.aside_state.context.expanded_source =
                        if cur == Some(idx) { None } else { Some(idx) };
                });
        } else {
            line = line.key(row_key).role("group").label(spoken);
        }
        list = list.child(line);

        if has_items && expanded {
            let mut items_col = col().w_full().pl(16.0).pr(4.0).gap(2.0);
            for (item_idx, item) in part.items.iter().enumerate() {
                items_col = items_col.child(
                    row()
                        .key(item_row_key(idx, item_idx))
                        .role("group")
                        .label(format!("{}, {} tokens", item.label, item.tokens))
                        .w_full()
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(item.label.clone())
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        )
                        .child(
                            text(item.tokens.clone())
                                .font(kit.ty.mono)
                                .color(c.text_faint)
                                .nowrap(),
                        ),
                );
            }
            list = list.child(items_col);
        }
    }

    if !summary.capacities.is_empty() {
        list = list.child(
            el().w_full()
                .h(1.0)
                .my(2.0)
                .fill(c.border_muted)
                .a11y_hidden(),
        );
        for cap in &summary.capacities {
            list = list.child(
                row()
                    .key(capacity_row_key(cap.label))
                    .role("group")
                    .label(format!(
                        "{}, {} tokens, {}",
                        cap.label, cap.tokens, cap.share
                    ))
                    .w_full()
                    .px(4.0)
                    .py(1.0)
                    .gap(6.0)
                    .center_y()
                    .child(
                        text(cap.label)
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(cap.tokens.clone())
                            .font(kit.ty.mono)
                            .color(c.text_muted)
                            .nowrap(),
                    )
                    .child(
                        row().w(30.0).justify_end().child(
                            text(cap.share.clone())
                                .font(kit.ty.mono)
                                .color(c.text_faint)
                                .nowrap(),
                        ),
                    ),
            );
        }
    }

    list
}

fn details_toggle_button(expanded: bool, kit: &Kit) -> El {
    let c = &kit.c;
    kit.interactive(
        row()
            .px(5.0)
            .h(18.0)
            .gap(3.0)
            .center_y()
            .radius(kit.radius.sm)
            .child(
                text(if expanded { "Less" } else { "Details" })
                    .font(kit.ty.small)
                    .color(c.text_muted),
            )
            .child(
                icon(
                    if expanded {
                        kit.glyph.chevron_up
                    } else {
                        kit.glyph.chevron_down
                    },
                    9.0,
                )
                .color(c.icon_faint),
            ),
    )
    .key(ASIDE_CONTEXT_TOGGLE_KEY)
    .role("button")
    .label(if expanded {
        "Hide context details"
    } else {
        "Show context details"
    })
    .expanded(expanded)
    .cursor(Cursor::Pointer)
    .preserve_focus_on_press(true)
    .on_press(Window::toggle_aside_context_details)
}

fn context_bar(
    fill: &ContextFillReading,
    summary: Option<&ContextBreakdownSummary>,
    height: f32,
    kit: &Kit,
) -> Option<El> {
    let c = &kit.c;
    let has_parts = summary.is_some_and(|s| !s.parts.is_empty());
    if !has_parts && fill.capacity_tokens.is_none() {
        return None;
    }
    let mut track = row()
        .w_full()
        .h(height)
        .radius(999.0)
        .fill(c.layer_02)
        .gap(1.5)
        .clip_rounded(999.0);

    if let Some(summary) = summary
        && !summary.parts.is_empty()
    {
        for part in &summary.parts {
            track = track.child(
                el().grow(part.raw_tokens as f32)
                    .min_w(2.0)
                    .h(height)
                    .fill(source_color(&part.source, kit)),
            );
        }
        if let Some(reserved) = summary.reserved_tokens.filter(|r| *r > 0) {
            track = track.child(
                el().grow(reserved as f32)
                    .min_w(2.0)
                    .h(height)
                    .fill(c.border_base),
            );
        }
        if let Some(free) = summary.free_tokens.filter(|f| *f > 0) {
            track = track.child(el().grow(free as f32).min_w(0.0).h(height));
        }
    } else {
        let frac = fill
            .fraction
            .max(if fill.occupied_tokens > 0 { 0.02 } else { 0.0 });
        let rem = (1.0 - frac).max(0.0);
        if frac > 0.0 {
            track = track.child(el().grow(frac).h(height).fill(fill_tone(fill, kit)));
        }
        if rem > 0.001 {
            track = track.child(el().grow(rem).h(height));
        }
    }

    Some(track.a11y_hidden())
}

fn mini_fill_bar(width: f32, height: f32, fill: &ContextFillReading, kit: &Kit) -> El {
    let fill_w = (width * fill.fraction).max(if fill.occupied_tokens > 0 { 3.0 } else { 0.0 });
    row()
        .w(width)
        .h(height)
        .radius(999.0)
        .fill(kit.c.layer_03)
        .clip_rounded(999.0)
        .child(
            el().w(fill_w)
                .h(height)
                .radius(999.0)
                .fill(fill_tone(fill, kit)),
        )
        .a11y_hidden()
}

fn fill_tone(fill: &ContextFillReading, kit: &Kit) -> Color {
    if fill.is_critical() {
        kit.c.danger.icon
    } else if fill.is_high() {
        kit.c.warning.icon
    } else {
        kit.c.info.icon
    }
}

fn fill_text_color(fill: &ContextFillReading, kit: &Kit) -> Color {
    if fill.is_critical() {
        kit.c.danger.fg
    } else if fill.is_high() {
        kit.c.warning.fg
    } else {
        kit.c.text_muted
    }
}

fn source_color(source: &ContextSource, kit: &Kit) -> Color {
    match source {
        ContextSource::Messages => kit.c.info.icon,
        ContextSource::Instructions | ContextSource::Skills => kit.c.success.icon,
        ContextSource::McpTools | ContextSource::SystemTools | ContextSource::Agents => {
            kit.c.warning.icon
        }
        ContextSource::SystemPrompt | ContextSource::Other { .. } | ContextSource::Unknown => {
            kit.c.text_muted
        }
    }
}
