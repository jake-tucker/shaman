//! View state, local code validation, and rendering for experimental
//! interactive pairing on both trusted TUI screens:
//! - Desktop (`D`) in `/serve` ([`DesktopInteractiveSession`])
//! - Laptop (`L`) in `/pair` ([`LaptopInteractiveSession`])
//!
//! Security and UI invariants enforced here (ADR-0118, #1126, #1144):
//! - Explicit opening only: enabling `interactive_pairing` opens nothing.
//! - Shows role, step, exact canonical offered/selected relay, and live
//!   countdown (`MM:SS`).
//! - Direct transfer only between the intended trusted screens: NO peer text in
//!   instructions, NO button approval, NO expected answer reveal, NO automatic
//!   transfer, and NO remote success claims.
//! - Malformed input stays local (never spends an attempt, never extends the
//!   countdown, never echoes user input).
//! - Any terminal close, abort, disable, disconnect, or delivery immediately
//!   clears all displayed codes and wipes all typed buffers (no stale display).
//! - Uncertain delivery clearly explains uncertain delivery and offers
//!   immediate invite replacement (`r replace invite now`).

use std::{
    fmt,
    time::{Duration, Instant},
};

use ratatui::{style::Modifier, text::Line};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    protocol::interactive_pairing::{
        InteractiveCode, InteractiveCodeSubmitError, InteractiveDesktopCancelAnswer,
        InteractiveDesktopCancelOutcome, InteractiveDesktopCloseReason, InteractiveDesktopState,
        InteractiveDesktopSubmitAnswer, InteractiveDesktopSubmitOutcome,
        InteractiveLaptopCloseReason, InteractiveLaptopState, InteractiveLaptopSubmitAnswer,
        InteractiveLaptopSubmitOutcome, InteractivePairingRole, RedactedInteractiveCode,
        StartInteractiveLaptopRequest, SubmitInteractiveCodeRequest,
    },
    theme::Theme,
};

use super::render::{key_lines, wrapped_lines};

/// Direct-transfer instruction shared across both trusted screens.
/// Contains zero peer-controlled text.
pub(super) const DIRECT_TRANSFER_INSTRUCTION: &str =
    "Transfer codes directly between your two intended Shaman screens only.";

/// Maximum buffered input bytes in the code entry field.
const MAX_TYPED_CODE_BYTES: usize = 64;

/// Formats a remaining duration in `MM:SS` countdown form (rounded up while
/// positive so `00:00` appears only once the deadline is reached).
pub(super) fn format_countdown(remaining: Duration) -> String {
    let total_secs = if remaining.is_zero() {
        0
    } else {
        remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
    };
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

/// Wiped, redacted typed-code buffer for either screen.
#[derive(Clone, Default)]
struct TypedInteractiveCode(Zeroizing<String>);

impl TypedInteractiveCode {
    fn push_str(&mut self, text: &str) {
        for ch in text.chars() {
            if self.0.len() + ch.len_utf8() > MAX_TYPED_CODE_BYTES {
                break;
            }
            self.0.push(ch);
        }
    }

    fn pop(&mut self) {
        self.0.pop();
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn as_str(&self) -> &str {
        &self.0
    }

    fn display_upper(&self) -> String {
        self.0.to_ascii_uppercase()
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

impl fmt::Debug for TypedInteractiveCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TypedInteractiveCode(..)")
    }
}

// ============================================================================
// Desktop (D) interactive pairing view state in `/serve`
// ============================================================================

/// Active or concluded interactive pairing state inside `/serve` (`D`).
#[derive(Clone, Debug)]
pub(super) struct DesktopInteractiveSession {
    owner_id: Uuid,
    phase: DesktopInteractivePhase,
}

#[derive(Clone)]
enum DesktopInteractivePhase {
    Opening {
        offered_relays: Vec<String>,
    },
    AwaitingPeer {
        role: InteractivePairingRole,
        offered_relays: Vec<String>,
        deadline: Instant,
    },
    Handshaking {
        role: InteractivePairingRole,
        selected_relay: String,
        deadline: Instant,
    },
    ShowingFirstCode {
        role: InteractivePairingRole,
        selected_relay: String,
        d_to_l_code: RedactedInteractiveCode,
        deadline: Instant,
        typed: TypedInteractiveCode,
        error: Option<String>,
        submitting: bool,
    },
    UncertainDelivery {
        notice: String,
        replacing: bool,
        error: Option<String>,
    },
    Closed {
        reason: InteractiveDesktopCloseReason,
        notice: String,
    },
}

impl fmt::Debug for DesktopInteractivePhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Opening { offered_relays } => f
                .debug_struct("Opening")
                .field("offered_relays", offered_relays)
                .finish(),
            Self::AwaitingPeer {
                role,
                offered_relays,
                ..
            } => f
                .debug_struct("AwaitingPeer")
                .field("role", role)
                .field("offered_relays", offered_relays)
                .finish(),
            Self::Handshaking {
                role,
                selected_relay,
                ..
            } => f
                .debug_struct("Handshaking")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .finish(),
            Self::ShowingFirstCode {
                role,
                selected_relay,
                d_to_l_code,
                typed,
                submitting,
                ..
            } => f
                .debug_struct("ShowingFirstCode")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("d_to_l_code", d_to_l_code)
                .field("typed", typed)
                .field("submitting", submitting)
                .finish(),
            Self::UncertainDelivery {
                replacing, error, ..
            } => f
                .debug_struct("UncertainDelivery")
                .field("replacing", replacing)
                .field("error", error)
                .finish(),
            Self::Closed { reason, .. } => {
                f.debug_struct("Closed").field("reason", reason).finish()
            }
        }
    }
}

impl DesktopInteractiveSession {
    pub(super) fn opening(owner_id: Uuid, offered_relays: Vec<String>) -> Self {
        Self {
            owner_id,
            phase: DesktopInteractivePhase::Opening { offered_relays },
        }
    }

    pub(super) const fn owner_id(&self) -> Uuid {
        self.owner_id
    }

    /// Whether the server still holds a live attempt for this screen.
    pub(super) fn is_live(&self) -> bool {
        matches!(
            self.phase,
            DesktopInteractivePhase::Opening { .. }
                | DesktopInteractivePhase::AwaitingPeer { .. }
                | DesktopInteractivePhase::Handshaking { .. }
                | DesktopInteractivePhase::ShowingFirstCode { .. }
        )
    }

    /// Whether the user is currently typing the `L -> D` code on this screen.
    pub(super) fn is_awaiting_code_input(&self) -> bool {
        matches!(
            self.phase,
            DesktopInteractivePhase::ShowingFirstCode {
                submitting: false,
                ..
            }
        )
    }

    /// Whether delivery is uncertain and immediate replacement is offered.
    pub(super) fn is_uncertain_delivery(&self) -> bool {
        matches!(
            self.phase,
            DesktopInteractivePhase::UncertainDelivery {
                replacing: false,
                ..
            }
        )
    }

    /// Whether a live countdown is actively ticking on screen.
    pub(super) fn has_live_countdown(&self) -> bool {
        matches!(
            self.phase,
            DesktopInteractivePhase::AwaitingPeer { .. }
                | DesktopInteractivePhase::Handshaking { .. }
                | DesktopInteractivePhase::ShowingFirstCode { .. }
        )
    }

    pub(super) fn insert_text(&mut self, text: &str) {
        if let DesktopInteractivePhase::ShowingFirstCode {
            typed,
            error,
            submitting: false,
            ..
        } = &mut self.phase
        {
            typed.push_str(text);
            *error = None;
        }
    }

    pub(super) fn delete_backward(&mut self) {
        if let DesktopInteractivePhase::ShowingFirstCode {
            typed,
            error,
            submitting: false,
            ..
        } = &mut self.phase
        {
            typed.pop();
            *error = None;
        }
    }

    /// Validates the user-typed `L -> D` entry locally.
    ///
    /// Malformed input stays local (sets inline error without echoing input,
    /// without spending the attempt, and without extending the countdown).
    /// Only a complete well-formed 8-character code returns a submission
    /// request.
    pub(super) fn submit_code(&mut self) -> Option<SubmitInteractiveCodeRequest> {
        let DesktopInteractivePhase::ShowingFirstCode {
            typed,
            error,
            submitting,
            ..
        } = &mut self.phase
        else {
            return None;
        };
        if *submitting {
            return None;
        }
        if typed.is_empty() {
            *error = Some("Type the eight-character code shown on the other screen.".to_owned());
            return None;
        }
        let code = match InteractiveCode::parse(typed.as_str()) {
            Ok(code) => code,
            Err(problem) => {
                *error = Some(problem.to_string());
                return None;
            }
        };
        typed.clear();
        *error = None;
        *submitting = true;
        Some(SubmitInteractiveCodeRequest {
            owner_id: self.owner_id,
            code,
        })
    }

    pub(super) fn apply_state(&mut self, state: InteractiveDesktopState, now: Instant) {
        if matches!(
            self.phase,
            DesktopInteractivePhase::UncertainDelivery { .. }
        ) {
            return;
        }
        match state {
            InteractiveDesktopState::AwaitingPeer {
                role,
                offered_relays,
                remaining_ms,
            } => {
                self.phase = DesktopInteractivePhase::AwaitingPeer {
                    role,
                    offered_relays,
                    deadline: now + Duration::from_millis(remaining_ms),
                };
            }
            InteractiveDesktopState::Handshaking {
                role,
                selected_relay,
                remaining_ms,
            } => {
                self.phase = DesktopInteractivePhase::Handshaking {
                    role,
                    selected_relay,
                    deadline: now + Duration::from_millis(remaining_ms),
                };
            }
            InteractiveDesktopState::ShowingFirstCode {
                role,
                selected_relay,
                d_to_l_code,
                remaining_ms,
            } => {
                self.phase = DesktopInteractivePhase::ShowingFirstCode {
                    role,
                    selected_relay,
                    d_to_l_code,
                    deadline: now + Duration::from_millis(remaining_ms),
                    typed: TypedInteractiveCode::default(),
                    error: None,
                    submitting: false,
                };
            }
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::UncertainDelivery,
            } => {
                self.phase = DesktopInteractivePhase::UncertainDelivery {
                    notice: InteractiveDesktopCloseReason::UncertainDelivery
                        .summary()
                        .to_owned(),
                    replacing: false,
                    error: None,
                };
            }
            InteractiveDesktopState::Closed { reason } => {
                self.phase = DesktopInteractivePhase::Closed {
                    reason,
                    notice: reason.summary().to_owned(),
                };
            }
        }
    }

    pub(super) fn apply_submit_answer(&mut self, answer: InteractiveDesktopSubmitAnswer) {
        if matches!(
            self.phase,
            DesktopInteractivePhase::UncertainDelivery { .. }
        ) {
            return;
        }
        match answer {
            InteractiveDesktopSubmitAnswer::Ok {
                outcome: InteractiveDesktopSubmitOutcome::Delivered,
            } => {
                self.phase = DesktopInteractivePhase::Closed {
                    reason: InteractiveDesktopCloseReason::Delivered,
                    notice: InteractiveDesktopCloseReason::Delivered
                        .summary()
                        .to_owned(),
                };
            }
            InteractiveDesktopSubmitAnswer::Ok {
                outcome: InteractiveDesktopSubmitOutcome::UncertainDelivery,
            } => {
                self.phase = DesktopInteractivePhase::UncertainDelivery {
                    notice: InteractiveDesktopCloseReason::UncertainDelivery
                        .summary()
                        .to_owned(),
                    replacing: false,
                    error: None,
                };
            }
            InteractiveDesktopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::Malformed { problem },
            } => {
                if let DesktopInteractivePhase::ShowingFirstCode {
                    error, submitting, ..
                } = &mut self.phase
                {
                    *submitting = false;
                    *error = Some(problem.to_string());
                }
            }
            InteractiveDesktopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::WrongCode,
            } => {
                self.phase = DesktopInteractivePhase::Closed {
                    reason: InteractiveDesktopCloseReason::WrongCode,
                    notice: InteractiveDesktopCloseReason::WrongCode
                        .summary()
                        .to_owned(),
                };
            }
            InteractiveDesktopSubmitAnswer::Err { error } => {
                if matches!(error, InteractiveCodeSubmitError::NotAttemptOwner) {
                    if let DesktopInteractivePhase::ShowingFirstCode {
                        error: slot,
                        submitting,
                        ..
                    } = &mut self.phase
                    {
                        *submitting = false;
                        *slot = Some(error.to_string());
                    }
                } else {
                    self.phase = DesktopInteractivePhase::Closed {
                        reason: InteractiveDesktopCloseReason::ProtocolError,
                        notice: error.to_string(),
                    };
                }
            }
        }
    }

    pub(super) fn apply_cancel_answer(&mut self, answer: InteractiveDesktopCancelAnswer) {
        if matches!(
            self.phase,
            DesktopInteractivePhase::UncertainDelivery { .. }
        ) {
            return;
        }
        match answer {
            InteractiveDesktopCancelAnswer::Ok {
                outcome: InteractiveDesktopCancelOutcome::UncertainDelivery,
            } => {
                self.phase = DesktopInteractivePhase::UncertainDelivery {
                    notice: InteractiveDesktopCloseReason::UncertainDelivery
                        .summary()
                        .to_owned(),
                    replacing: false,
                    error: None,
                };
            }
            InteractiveDesktopCancelAnswer::Ok {
                outcome: InteractiveDesktopCancelOutcome::CancelledBeforeRelease,
            } => {
                self.phase = DesktopInteractivePhase::Closed {
                    reason: InteractiveDesktopCloseReason::Cancelled,
                    notice: InteractiveDesktopCloseReason::Cancelled
                        .summary()
                        .to_owned(),
                };
            }
            InteractiveDesktopCancelAnswer::Ok {
                outcome:
                    InteractiveDesktopCancelOutcome::AlreadyClosed {
                        reason: InteractiveDesktopCloseReason::UncertainDelivery,
                    },
            } => {
                self.phase = DesktopInteractivePhase::UncertainDelivery {
                    notice: InteractiveDesktopCloseReason::UncertainDelivery
                        .summary()
                        .to_owned(),
                    replacing: false,
                    error: None,
                };
            }
            InteractiveDesktopCancelAnswer::Ok {
                outcome: InteractiveDesktopCancelOutcome::AlreadyClosed { reason },
            } => {
                self.phase = DesktopInteractivePhase::Closed {
                    reason,
                    notice: reason.summary().to_owned(),
                };
            }
            InteractiveDesktopCancelAnswer::Err { error } => {
                self.phase = DesktopInteractivePhase::Closed {
                    reason: InteractiveDesktopCloseReason::Cancelled,
                    notice: error.to_string(),
                };
            }
        }
    }

    pub(super) fn apply_open_failed(&mut self, message: String) {
        if matches!(
            self.phase,
            DesktopInteractivePhase::UncertainDelivery { .. }
        ) {
            return;
        }
        self.phase = DesktopInteractivePhase::Closed {
            reason: InteractiveDesktopCloseReason::ProtocolError,
            notice: message,
        };
    }

    pub(super) fn mark_replacing(&mut self) {
        if let DesktopInteractivePhase::UncertainDelivery {
            replacing, error, ..
        } = &mut self.phase
        {
            *replacing = true;
            *error = None;
        }
    }

    pub(super) fn apply_replace_failed(&mut self, message: String) {
        if let DesktopInteractivePhase::UncertainDelivery {
            replacing, error, ..
        } = &mut self.phase
        {
            *replacing = false;
            *error = Some(message);
        }
    }

    /// Renders `/serve`'s interactive pairing view with zero stale code display.
    pub(super) fn render_lines(
        &self,
        now: Instant,
        width: u16,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        let bold = theme.text.primary.add_modifier(Modifier::BOLD);
        let mut lines = vec![
            Line::styled("Sending invite", bold),
            Line::styled(
                format!("Role: {}", InteractivePairingRole::DesktopServer.label()),
                theme.text.subdued,
            ),
        ];
        match &self.phase {
            DesktopInteractivePhase::Opening { offered_relays } => {
                lines.extend(wrapped_lines(
                    &format!("Offered relays: {}", offered_relays.join(", ")),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step: opening interactive pairing…",
                    width,
                    theme.text.primary,
                ));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::AwaitingPeer {
                offered_relays,
                deadline,
                ..
            } => {
                let remaining = format_countdown(deadline.saturating_duration_since(now));
                lines.extend(wrapped_lines(
                    &format!("Offered relays: {}", offered_relays.join(", ")),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    &format!("Step: waiting for the other machine · Time remaining: {remaining}"),
                    width,
                    theme.text.primary,
                ));
                lines.extend(wrapped_lines(
                    "Open /pair on the other machine and choose this server through a shared \
                     relay.",
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::Handshaking {
                selected_relay,
                deadline,
                ..
            } => {
                let remaining = format_countdown(deadline.saturating_duration_since(now));
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    &format!("Step: verifying connection · Time remaining: {remaining}"),
                    width,
                    theme.text.primary,
                ));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::ShowingFirstCode {
                selected_relay,
                d_to_l_code,
                deadline,
                typed,
                error,
                submitting,
                ..
            } => {
                let remaining = format_countdown(deadline.saturating_duration_since(now));
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay} · Time remaining: {remaining}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step 1 of 2 · Type this code on the other machine's Shaman screen:",
                    width,
                    theme.text.primary,
                ));
                lines.push(Line::styled(d_to_l_code.as_str().to_owned(), bold));
                lines.extend(wrapped_lines(
                    "Step 2 of 2 · Type the eight-character code shown on that screen:",
                    width,
                    theme.text.primary,
                ));
                let field = if *submitting {
                    "Verifying…".to_owned()
                } else if typed.is_empty() {
                    "▏".to_owned()
                } else {
                    typed.display_upper()
                };
                lines.push(Line::styled(field, theme.text.primary));
                if let Some(error) = error {
                    lines.extend(wrapped_lines(error, width, theme.feedback.error));
                }
                lines.extend(key_lines(
                    &["Enter verify code", "Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::UncertainDelivery {
                notice,
                replacing,
                error,
            } => {
                lines.extend(wrapped_lines(
                    "Step: delivery uncertain",
                    width,
                    theme.feedback.warning.add_modifier(Modifier::BOLD),
                ));
                lines.extend(wrapped_lines(notice, width, theme.feedback.warning));
                if *replacing {
                    lines.push(Line::styled("Replacing invite…", theme.text.subdued));
                } else if let Some(error) = error {
                    lines.extend(wrapped_lines(error, width, theme.feedback.error));
                }
                lines.extend(key_lines(
                    &["r replace invite now", "Esc back"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::Closed { reason, notice } => {
                let style = if *reason == InteractiveDesktopCloseReason::Delivered {
                    theme.feedback.success
                } else {
                    theme.feedback.error
                };
                lines.extend(wrapped_lines(notice, width, style));
                lines.extend(key_lines(&["Esc back"], width, theme.text.subdued));
            }
        }
        lines
    }
}

// ============================================================================
// Laptop (L) interactive pairing view state in `/pair`
// ============================================================================

/// Active or concluded interactive pairing state inside `/pair` (`L`).
#[derive(Clone, Debug)]
pub(super) struct LaptopInteractiveSession {
    owner_id: Uuid,
    expected_serving_pin: String,
    available_relays: Vec<String>,
    selected_relay_index: usize,
    phase: LaptopInteractivePhase,
}

#[derive(Clone)]
enum LaptopInteractivePhase {
    ChoosingRelay,
    Handshaking {
        role: InteractivePairingRole,
        selected_relay: String,
    },
    AwaitingFirstCode {
        role: InteractivePairingRole,
        selected_relay: String,
        deadline: Instant,
        typed: TypedInteractiveCode,
        error: Option<String>,
        submitting: bool,
    },
    ShowingSecondCode {
        role: InteractivePairingRole,
        selected_relay: String,
        l_to_d_code: RedactedInteractiveCode,
        deadline: Instant,
    },
    Closed {
        reason: InteractiveLaptopCloseReason,
        notice: String,
    },
}

impl fmt::Debug for LaptopInteractivePhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChoosingRelay => f.write_str("ChoosingRelay"),
            Self::Handshaking {
                role,
                selected_relay,
            } => f
                .debug_struct("Handshaking")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .finish(),
            Self::AwaitingFirstCode {
                role,
                selected_relay,
                typed,
                submitting,
                ..
            } => f
                .debug_struct("AwaitingFirstCode")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("typed", typed)
                .field("submitting", submitting)
                .finish(),
            Self::ShowingSecondCode {
                role,
                selected_relay,
                l_to_d_code,
                ..
            } => f
                .debug_struct("ShowingSecondCode")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("l_to_d_code", l_to_d_code)
                .finish(),
            Self::Closed { reason, .. } => {
                f.debug_struct("Closed").field("reason", reason).finish()
            }
        }
    }
}

impl LaptopInteractiveSession {
    pub(super) fn begin(expected_serving_pin: String, available_relays: Vec<String>) -> Self {
        Self {
            owner_id: Uuid::new_v4(),
            expected_serving_pin,
            available_relays,
            selected_relay_index: 0,
            phase: LaptopInteractivePhase::ChoosingRelay,
        }
    }

    pub(super) const fn owner_id(&self) -> Uuid {
        self.owner_id
    }

    pub(super) fn is_live(&self) -> bool {
        matches!(
            self.phase,
            LaptopInteractivePhase::Handshaking { .. }
                | LaptopInteractivePhase::AwaitingFirstCode { .. }
                | LaptopInteractivePhase::ShowingSecondCode { .. }
        )
    }

    fn can_choose_another_relay(&self) -> bool {
        self.available_relays.len() > 1
            && matches!(self.phase,LaptopInteractivePhase::Closed{reason,..} if reason!=InteractiveLaptopCloseReason::Delivered)
    }
    pub(super) fn choose_another_relay(&mut self) -> bool {
        if !self.can_choose_another_relay() {
            return false;
        }
        self.owner_id = Uuid::new_v4();
        self.phase = LaptopInteractivePhase::ChoosingRelay;
        true
    }

    pub(super) fn is_choosing_relay(&self) -> bool {
        matches!(self.phase, LaptopInteractivePhase::ChoosingRelay)
    }

    pub(super) fn is_awaiting_code_input(&self) -> bool {
        matches!(
            self.phase,
            LaptopInteractivePhase::AwaitingFirstCode {
                submitting: false,
                ..
            }
        )
    }

    pub(super) fn has_live_countdown(&self) -> bool {
        matches!(
            self.phase,
            LaptopInteractivePhase::AwaitingFirstCode { .. }
                | LaptopInteractivePhase::ShowingSecondCode { .. }
        )
    }

    pub(super) fn select_previous_relay(&mut self) {
        if self.is_choosing_relay() && !self.available_relays.is_empty() {
            self.selected_relay_index = self
                .selected_relay_index
                .checked_sub(1)
                .unwrap_or(self.available_relays.len() - 1);
        }
    }

    pub(super) fn select_next_relay(&mut self) {
        if self.is_choosing_relay() && !self.available_relays.is_empty() {
            self.selected_relay_index =
                (self.selected_relay_index + 1) % self.available_relays.len();
        }
    }

    pub(super) fn confirm_relay(
        &mut self,
        model: &shaman_client_model::client::ClientModel,
    ) -> Option<StartInteractiveLaptopRequest> {
        if !self.is_choosing_relay() {
            return None;
        }
        let relay = self.available_relays.get(self.selected_relay_index)?;
        match model.receive_interactively(&self.expected_serving_pin, relay) {
            Ok(request) => {
                self.owner_id = request.owner_id;
                self.phase = LaptopInteractivePhase::Handshaking {
                    role: InteractivePairingRole::LaptopClient,
                    selected_relay: request.selected_relay.clone(),
                };
                Some(request)
            }
            Err(note) => {
                self.apply_start_failed(note.to_owned());
                None
            }
        }
    }

    pub(super) fn insert_text(&mut self, text: &str) {
        if let LaptopInteractivePhase::AwaitingFirstCode {
            typed,
            error,
            submitting: false,
            ..
        } = &mut self.phase
        {
            typed.push_str(text);
            *error = None;
        }
    }

    pub(super) fn delete_backward(&mut self) {
        if let LaptopInteractivePhase::AwaitingFirstCode {
            typed,
            error,
            submitting: false,
            ..
        } = &mut self.phase
        {
            typed.pop();
            *error = None;
        }
    }

    /// Validates the user-typed `D -> L` entry locally.
    ///
    /// Malformed input stays local (never spends an attempt, never extends the
    /// countdown, never echoes user input).
    pub(super) fn submit_code(&mut self) -> Option<SubmitInteractiveCodeRequest> {
        let LaptopInteractivePhase::AwaitingFirstCode {
            typed,
            error,
            submitting,
            ..
        } = &mut self.phase
        else {
            return None;
        };
        if *submitting {
            return None;
        }
        if typed.is_empty() {
            *error = Some(
                "Type the eight-character code shown on the serving machine's screen.".to_owned(),
            );
            return None;
        }
        let code = match InteractiveCode::parse(typed.as_str()) {
            Ok(code) => code,
            Err(problem) => {
                *error = Some(problem.to_string());
                return None;
            }
        };
        typed.clear();
        *error = None;
        *submitting = true;
        Some(SubmitInteractiveCodeRequest {
            owner_id: self.owner_id,
            code,
        })
    }

    pub(super) fn apply_state(&mut self, state: InteractiveLaptopState, now: Instant) {
        match state {
            InteractiveLaptopState::Handshaking {
                role,
                selected_relay,
            } => {
                self.phase = LaptopInteractivePhase::Handshaking {
                    role,
                    selected_relay,
                };
            }
            InteractiveLaptopState::AwaitingFirstCode {
                role,
                selected_relay,
                remaining_ms,
            } => {
                self.phase = LaptopInteractivePhase::AwaitingFirstCode {
                    role,
                    selected_relay,
                    deadline: now + Duration::from_millis(remaining_ms),
                    typed: TypedInteractiveCode::default(),
                    error: None,
                    submitting: false,
                };
            }
            InteractiveLaptopState::ShowingSecondCode {
                role,
                selected_relay,
                l_to_d_code,
                remaining_ms,
            } => {
                self.phase = LaptopInteractivePhase::ShowingSecondCode {
                    role,
                    selected_relay,
                    l_to_d_code,
                    deadline: now + Duration::from_millis(remaining_ms),
                };
            }
            InteractiveLaptopState::Delivered { .. } => {
                // ConnectOverlay transitions straight to Confirming on delivery;
                // clear any displayed code immediately.
                self.phase = LaptopInteractivePhase::Closed {
                    reason: InteractiveLaptopCloseReason::Delivered,
                    notice: InteractiveLaptopCloseReason::Delivered.summary().to_owned(),
                };
            }
            InteractiveLaptopState::Closed {
                reason: InteractiveLaptopCloseReason::HandshakeFailed,
            } => self.apply_start_failed(shaman_client_model::interactive::CHECK.into()),
            InteractiveLaptopState::Closed { reason } => {
                self.phase = LaptopInteractivePhase::Closed {
                    reason,
                    notice: reason.summary().to_owned(),
                };
            }
        }
    }

    pub(super) fn apply_submit_answer(&mut self, answer: InteractiveLaptopSubmitAnswer) {
        match answer {
            InteractiveLaptopSubmitAnswer::Ok {
                outcome: InteractiveLaptopSubmitOutcome::VerifiedRevealSecondCode,
            } => {
                // The server immediately pushes `ShowingSecondCode` over the
                // SSE stream with `l_to_d_code`.
            }
            InteractiveLaptopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::Malformed { problem },
            } => {
                if let LaptopInteractivePhase::AwaitingFirstCode {
                    error, submitting, ..
                } = &mut self.phase
                {
                    *submitting = false;
                    *error = Some(problem.to_string());
                }
            }
            InteractiveLaptopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::WrongCode,
            } => {
                self.phase = LaptopInteractivePhase::Closed {
                    reason: InteractiveLaptopCloseReason::WrongCode,
                    notice: InteractiveLaptopCloseReason::WrongCode.summary().to_owned(),
                };
            }
            InteractiveLaptopSubmitAnswer::Err { error } => {
                if matches!(error, InteractiveCodeSubmitError::NotAttemptOwner) {
                    if let LaptopInteractivePhase::AwaitingFirstCode {
                        error: slot,
                        submitting,
                        ..
                    } = &mut self.phase
                    {
                        *submitting = false;
                        *slot = Some(error.to_string());
                    }
                } else {
                    self.phase = LaptopInteractivePhase::Closed {
                        reason: InteractiveLaptopCloseReason::ProtocolError,
                        notice: error.to_string(),
                    };
                }
            }
        }
    }

    pub(super) fn apply_start_failed(&mut self, message: String) {
        self.phase = LaptopInteractivePhase::Closed {
            reason: InteractiveLaptopCloseReason::HandshakeFailed,
            notice: message,
        };
    }

    /// Renders `/pair`'s interactive pairing screen with zero peer-controlled
    /// text in instructions and zero stale code display.
    pub(super) fn render_lines(
        &self,
        now: Instant,
        width: u16,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        let bold = theme.text.primary.add_modifier(Modifier::BOLD);
        let mut lines = vec![
            Line::styled("Receiving invite", bold),
            Line::styled(
                format!("Role: {}", InteractivePairingRole::LaptopClient.label()),
                theme.text.subdued,
            ),
        ];
        match &self.phase {
            LaptopInteractivePhase::ChoosingRelay => {
                lines.extend(wrapped_lines(
                    "Step: choose the shared relay for this pairing attempt",
                    width,
                    theme.text.primary,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                for (index, relay) in self.available_relays.iter().enumerate() {
                    let chosen = index == self.selected_relay_index;
                    let mark = if chosen { "› " } else { "  " };
                    let style = if chosen {
                        theme.selection.focused
                    } else {
                        theme.text.primary
                    };
                    lines.push(Line::styled(format!("{mark}{relay}"), style));
                }
                lines.extend(key_lines(
                    &["↑↓ choose relay", "Enter connect", "Esc back"],
                    width,
                    theme.text.subdued,
                ));
            }
            LaptopInteractivePhase::Handshaking { selected_relay, .. } => {
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step: connecting and verifying over the selected relay…",
                    width,
                    theme.text.primary,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            LaptopInteractivePhase::AwaitingFirstCode {
                selected_relay,
                deadline,
                typed,
                error,
                submitting,
                ..
            } => {
                let remaining = format_countdown(deadline.saturating_duration_since(now));
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay} · Time remaining: {remaining}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step 1 of 2 · Type the eight-character code shown on the serving machine's \
                     screen:",
                    width,
                    theme.text.primary,
                ));
                let field = if *submitting {
                    "Verifying…".to_owned()
                } else if typed.is_empty() {
                    "▏".to_owned()
                } else {
                    typed.display_upper()
                };
                lines.push(Line::styled(field, theme.text.primary));
                if let Some(error) = error {
                    lines.extend(wrapped_lines(error, width, theme.feedback.error));
                }
                lines.extend(key_lines(
                    &["Enter verify code", "Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            LaptopInteractivePhase::ShowingSecondCode {
                selected_relay,
                l_to_d_code,
                deadline,
                ..
            } => {
                let remaining = format_countdown(deadline.saturating_duration_since(now));
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay} · Time remaining: {remaining}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step 2 of 2 · Type this code on the serving machine's Shaman screen, then \
                     wait here for the invite:",
                    width,
                    theme.text.primary,
                ));
                lines.push(Line::styled(l_to_d_code.as_str().to_owned(), bold));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            LaptopInteractivePhase::Closed { reason, notice } => {
                let style = if *reason == InteractiveLaptopCloseReason::Delivered {
                    theme.feedback.success
                } else {
                    theme.feedback.error
                };
                lines.extend(wrapped_lines(notice, width, style));
                if self.can_choose_another_relay() {
                    lines.extend(key_lines(
                        &["Ctrl+Y Choose another relay"],
                        width,
                        theme.text.subdued,
                    ));
                }
                lines.extend(key_lines(&["Esc Paste invite"], width, theme.text.subdued));
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    fn rendered_text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn desktop_screen_shows_role_relay_step_countdown_hides_answer_and_clears_on_close() {
        let now = Instant::now();
        let theme = Theme::system();
        let mut session = DesktopInteractiveSession::opening(
            Uuid::new_v4(),
            vec!["https://relay.example.com".to_owned()],
        );
        session.apply_state(
            InteractiveDesktopState::ShowingFirstCode {
                role: InteractivePairingRole::DesktopServer,
                selected_relay: "https://relay.example.com".to_owned(),
                d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
                remaining_ms: 95_000,
            },
            now,
        );
        let text = rendered_text(&session.render_lines(now, 80, &theme));
        assert!(text.contains("serving server (issuing invite)"), "{text}");
        assert!(text.contains("https://relay.example.com"), "{text}");
        assert!(text.contains("01:35"), "{text}");
        assert!(text.contains("K7QF-2MXP"), "{text}");
        assert!(text.contains(DIRECT_TRANSFER_INSTRUCTION), "{text}");
        assert!(!text.to_lowercase().contains("approve"), "{text}");
        assert!(!text.to_lowercase().contains("codes match"), "{text}");

        // Malformed input stays local without echoing and without extending deadline.
        session.insert_text("0000-0000");
        assert!(session.submit_code().is_none());
        let after_bad =
            rendered_text(&session.render_lines(now + Duration::from_secs(10), 80, &theme));
        assert!(after_bad.contains("never use 0, O, 1 or I"), "{after_bad}");
        assert!(
            after_bad.contains("01:25"),
            "countdown must not extend: {after_bad}"
        );

        // Closing clears displayed code completely (no stale display).
        session.apply_state(
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::WrongCode,
            },
            now + Duration::from_secs(12),
        );
        let closed =
            rendered_text(&session.render_lines(now + Duration::from_secs(12), 80, &theme));
        assert!(
            !closed.contains("K7QF-2MXP"),
            "stale code must not stay displayed: {closed}"
        );
        assert!(
            !closed.contains("01:25"),
            "stale countdown must not stay displayed: {closed}"
        );
        assert!(!format!("{session:?}").contains("K7QF"));
    }

    #[test]
    fn desktop_uncertain_delivery_clears_code_and_offers_immediate_replacement() {
        let now = Instant::now();
        let theme = Theme::system();
        let mut session = DesktopInteractiveSession::opening(
            Uuid::new_v4(),
            vec!["https://relay.example.com".to_owned()],
        );
        session.apply_state(
            InteractiveDesktopState::ShowingFirstCode {
                role: InteractivePairingRole::DesktopServer,
                selected_relay: "https://relay.example.com".to_owned(),
                d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
                remaining_ms: 60_000,
            },
            now,
        );
        session.apply_submit_answer(InteractiveDesktopSubmitAnswer::Ok {
            outcome: InteractiveDesktopSubmitOutcome::UncertainDelivery,
        });
        assert!(session.is_uncertain_delivery());
        let text = rendered_text(&session.render_lines(now, 80, &theme));
        assert!(!text.contains("K7QF-2MXP"), "code must be cleared: {text}");
        assert!(text.contains("uncertain"), "{text}");
        assert!(text.contains("r replace invite now"), "{text}");

        // Late generic Closed/Cancelled/ProtocolError answers must NOT overwrite UncertainDelivery!
        session.apply_state(
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::Disconnected,
            },
            now,
        );
        session.apply_submit_answer(InteractiveDesktopSubmitAnswer::Err {
            error: InteractiveCodeSubmitError::Closed {
                notice: "connection closed".to_owned(),
            },
        });
        session.apply_cancel_answer(InteractiveDesktopCancelAnswer::Ok {
            outcome: InteractiveDesktopCancelOutcome::CancelledBeforeRelease,
        });
        session.apply_cancel_answer(InteractiveDesktopCancelAnswer::Err {
            error: InteractiveCodeSubmitError::Closed {
                notice: "cancelled".to_owned(),
            },
        });
        assert!(session.is_uncertain_delivery());
        let still_uncertain = rendered_text(&session.render_lines(now, 80, &theme));
        assert!(
            still_uncertain.contains("r replace invite now"),
            "{still_uncertain}"
        );
    }

    #[test]
    fn laptop_screen_hides_both_codes_in_step_1_reveals_second_only_in_step_2_and_clears_on_close()
    {
        let now = Instant::now();
        let theme = Theme::system();
        let mut session = LaptopInteractiveSession::begin(
            "ab".repeat(32),
            vec!["https://relay.example.com".to_owned()],
        );

        session.apply_state(
            InteractiveLaptopState::AwaitingFirstCode {
                role: InteractivePairingRole::LaptopClient,
                selected_relay: "https://relay.example.com".to_owned(),
                remaining_ms: 120_000,
            },
            now,
        );
        let step1 = rendered_text(&session.render_lines(now, 80, &theme));
        assert!(
            step1.contains("pairing client (receiving invite)"),
            "{step1}"
        );
        assert!(step1.contains("https://relay.example.com"), "{step1}");
        assert!(step1.contains("02:00"), "{step1}");
        assert!(step1.contains("Step 1 of 2"), "{step1}");
        assert!(!step1.contains("WXYZ-2345"), "{step1}");

        // Malformed input stays local without spending attempt or extending countdown.
        session.insert_text("ABCD");
        assert!(session.submit_code().is_none());
        let step1_err =
            rendered_text(&session.render_lines(now + Duration::from_secs(5), 80, &theme));
        assert!(step1_err.contains("eight characters"), "{step1_err}");
        assert!(step1_err.contains("01:55"), "{step1_err}");

        // Step 2 reveals L -> D only after local check.
        session.apply_state(
            InteractiveLaptopState::ShowingSecondCode {
                role: InteractivePairingRole::LaptopClient,
                selected_relay: "https://relay.example.com".to_owned(),
                l_to_d_code: RedactedInteractiveCode::new("WXYZ-2345"),
                remaining_ms: 110_000,
            },
            now + Duration::from_secs(10),
        );
        let step2 = rendered_text(&session.render_lines(now + Duration::from_secs(10), 80, &theme));
        assert!(step2.contains("Step 2 of 2"), "{step2}");
        assert!(step2.contains("WXYZ-2345"), "{step2}");
        assert!(!step2.to_lowercase().contains("approve"), "{step2}");
        assert!(!format!("{session:?}").contains("WXYZ"));

        // Closing clears displayed code immediately.
        session.apply_state(
            InteractiveLaptopState::Closed {
                reason: InteractiveLaptopCloseReason::FeatureDisabled,
            },
            now + Duration::from_secs(15),
        );
        let closed =
            rendered_text(&session.render_lines(now + Duration::from_secs(15), 80, &theme));
        assert!(!closed.contains("WXYZ-2345"), "{closed}");
        assert!(
            closed.contains("turned off in Experimental settings"),
            "{closed}"
        );
    }
}
