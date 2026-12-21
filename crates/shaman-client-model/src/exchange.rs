//! Private sender and recipient state shared by the terminal and window.
//! The server grants a remaining budget. Subsequent frames can only shorten it.
use shaman_protocol::interactive_pairing::*;
use std::{
    fmt,
    time::{Duration, Instant},
};
use uuid::Uuid;
use zeroize::Zeroizing;
/// Direct-transfer instruction shared across both trusted screens.
/// Contains zero peer-controlled text.
pub const DIRECT_TRANSFER_INSTRUCTION: &str =
    "Transfer codes directly between your two intended Shaman screens only.";

/// Maximum buffered input bytes in the code entry field.
const MAX_TYPED_CODE_BYTES: usize = 64;

/// Formats a remaining duration in `MM:SS` countdown form (rounded up while
/// positive so `00:00` appears only once the deadline is reached).
pub fn format_countdown(remaining: Duration) -> String {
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
pub struct TypedInteractiveCode(Zeroizing<String>);

impl TypedInteractiveCode {
    fn submit(
        &mut self,
        owner_id: Uuid,
        error: &mut Option<String>,
        submitting: &mut bool,
    ) -> Option<SubmitInteractiveCodeRequest> {
        if *submitting {
            return None;
        }
        if self.is_empty() {
            *error = Some("Type the eight-character code shown on the other screen.".to_owned());
            return None;
        }
        let code = match InteractiveCode::parse(self.as_str()) {
            Ok(code) => code,
            Err(problem) => {
                *error = Some(problem.to_string());
                return None;
            }
        };
        self.clear();
        *error = None;
        *submitting = true;
        Some(SubmitInteractiveCodeRequest { owner_id, code })
    }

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

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn as_str(&self) -> &str {
        &self.0
    }

    pub fn display_upper(&self) -> String {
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
pub struct DesktopInteractiveSession {
    owner_id: Uuid,
    pub phase: DesktopInteractivePhase,
}

#[derive(Clone)]
pub enum DesktopInteractivePhase {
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
    UncertainDelivery,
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
            Self::UncertainDelivery => f.write_str("UncertainDelivery"),
            Self::Closed { reason, .. } => {
                f.debug_struct("Closed").field("reason", reason).finish()
            }
        }
    }
}

impl DesktopInteractiveSession {
    pub fn deadline(&self) -> Option<Instant> {
        match self.phase {
            DesktopInteractivePhase::Handshaking { deadline, .. }
            | DesktopInteractivePhase::ShowingFirstCode { deadline, .. } => Some(deadline),
            _ => None,
        }
    }
    pub fn interrupt(&mut self, now: Instant, reason: InteractiveDesktopCloseReason) {
        let reason = if self.releasing() {
            InteractiveDesktopCloseReason::UncertainDelivery
        } else {
            reason
        };
        self.apply_state(InteractiveDesktopState::Closed { reason }, now);
    }
    pub fn sent(&self) -> bool {
        matches!(
            self.phase,
            DesktopInteractivePhase::Closed {
                reason: InteractiveDesktopCloseReason::Delivered,
                ..
            }
        )
    }
    pub fn releasing(&self) -> bool {
        matches!(
            self.phase,
            DesktopInteractivePhase::ShowingFirstCode {
                submitting: true,
                ..
            }
        )
    }

    pub fn opening(owner_id: Uuid, offered_relays: Vec<String>) -> Self {
        Self {
            owner_id,
            phase: DesktopInteractivePhase::Opening { offered_relays },
        }
    }

    pub const fn owner_id(&self) -> Uuid {
        self.owner_id
    }

    /// Whether the server still holds a live attempt for this screen.
    pub fn is_live(&self) -> bool {
        matches!(
            self.phase,
            DesktopInteractivePhase::Opening { .. }
                | DesktopInteractivePhase::AwaitingPeer { .. }
                | DesktopInteractivePhase::Handshaking { .. }
                | DesktopInteractivePhase::ShowingFirstCode { .. }
        )
    }

    /// Whether the user is currently typing the `L -> D` code on this screen.
    pub fn is_awaiting_code_input(&self) -> bool {
        matches!(
            self.phase,
            DesktopInteractivePhase::ShowingFirstCode {
                submitting: false,
                ..
            }
        )
    }

    /// Whether delivery is uncertain and immediate replacement is offered.
    pub fn is_uncertain_delivery(&self) -> bool {
        matches!(self.phase, DesktopInteractivePhase::UncertainDelivery)
    }

    /// Whether a live countdown is actively ticking on screen.
    pub fn has_live_countdown(&self) -> bool {
        matches!(
            self.phase,
            DesktopInteractivePhase::AwaitingPeer { .. }
                | DesktopInteractivePhase::Handshaking { .. }
                | DesktopInteractivePhase::ShowingFirstCode { .. }
        )
    }

    pub fn insert_text(&mut self, text: &str) {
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

    pub fn delete_backward(&mut self) {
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
    pub fn submit_code(&mut self) -> Option<SubmitInteractiveCodeRequest> {
        let DesktopInteractivePhase::ShowingFirstCode {
            d_to_l_code,
            typed,
            error,
            submitting,
            ..
        } = &mut self.phase
        else {
            return None;
        };
        let request = typed.submit(self.owner_id, error, submitting)?;
        *d_to_l_code = RedactedInteractiveCode::new("");
        Some(request)
    }

    pub fn apply_state(&mut self, state: InteractiveDesktopState, now: Instant) {
        if !self.is_live() {
            return;
        }
        if self.releasing()
            && matches!(
                state,
                InteractiveDesktopState::Closed {
                    reason: InteractiveDesktopCloseReason::Disconnected
                }
            )
        {
            self.apply_submit_answer(InteractiveDesktopSubmitAnswer::Ok {
                outcome: InteractiveDesktopSubmitOutcome::UncertainDelivery,
            });
            return;
        }
        let deadline = match self.phase {
            DesktopInteractivePhase::AwaitingPeer { deadline, .. } => Some(deadline),
            _ => self.deadline(),
        };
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
                    deadline: bounded_deadline(deadline, now, remaining_ms),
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
                    deadline: bounded_deadline(deadline, now, remaining_ms),
                    typed: TypedInteractiveCode::default(),
                    error: None,
                    submitting: false,
                };
            }
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::UncertainDelivery,
            } => {
                self.phase = DesktopInteractivePhase::UncertainDelivery;
            }
            InteractiveDesktopState::Closed { reason } => {
                self.phase = DesktopInteractivePhase::Closed {
                    reason,
                    notice: reason.summary().to_owned(),
                };
            }
        }
    }

    pub fn apply_submit_answer(&mut self, answer: InteractiveDesktopSubmitAnswer) {
        if !self.is_live() {
            return;
        }
        if self.releasing()
            && matches!(
                answer,
                InteractiveDesktopSubmitAnswer::Err {
                    error: InteractiveCodeSubmitError::Closed { .. }
                        | InteractiveCodeSubmitError::NotAttemptOwner
                }
            )
        {
            self.apply_submit_answer(InteractiveDesktopSubmitAnswer::Ok {
                outcome: InteractiveDesktopSubmitOutcome::UncertainDelivery,
            });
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
                self.phase = DesktopInteractivePhase::UncertainDelivery;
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
                self.phase = DesktopInteractivePhase::Closed {
                    reason: InteractiveDesktopCloseReason::ProtocolError,
                    notice: error.to_string(),
                };
            }
        }
    }

    pub fn apply_cancel_answer(&mut self, answer: InteractiveDesktopCancelAnswer) {
        if matches!(self.phase, DesktopInteractivePhase::UncertainDelivery) {
            return;
        }
        match answer {
            InteractiveDesktopCancelAnswer::Ok {
                outcome: InteractiveDesktopCancelOutcome::UncertainDelivery,
            } => {
                self.phase = DesktopInteractivePhase::UncertainDelivery;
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
                self.phase = DesktopInteractivePhase::UncertainDelivery;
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

    pub fn apply_open_failed(&mut self, message: String) {
        if matches!(self.phase, DesktopInteractivePhase::UncertainDelivery) {
            return;
        }
        self.phase = DesktopInteractivePhase::Closed {
            reason: InteractiveDesktopCloseReason::ProtocolError,
            notice: message,
        };
    }
}

// ============================================================================
// Laptop (L) interactive pairing view state in `/pair`
// ============================================================================

/// Active or concluded interactive pairing state inside `/pair` (`L`).
#[derive(Clone, Debug)]
pub struct LaptopInteractiveSession {
    owner_id: Uuid,
    expected_serving_pin: String,
    pub available_relays: Vec<String>,
    pub selected_relay_index: usize,
    pub phase: LaptopInteractivePhase,
}

#[derive(Clone)]
pub enum LaptopInteractivePhase {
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
    pub fn deadline(&self) -> Option<Instant> {
        match self.phase {
            LaptopInteractivePhase::AwaitingFirstCode { deadline, .. }
            | LaptopInteractivePhase::ShowingSecondCode { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    pub fn connecting(r: &StartInteractiveLaptopRequest) -> Self {
        let mut session = Self::begin(
            r.expected_serving_pin.clone(),
            vec![r.selected_relay.clone()],
        );
        session.owner_id = r.owner_id;
        session.phase = LaptopInteractivePhase::Handshaking {
            role: InteractivePairingRole::LaptopClient,
            selected_relay: r.selected_relay.clone(),
        };
        session
    }
    pub fn begin(expected_serving_pin: String, available_relays: Vec<String>) -> Self {
        Self {
            owner_id: Uuid::new_v4(),
            expected_serving_pin,
            available_relays,
            selected_relay_index: 0,
            phase: LaptopInteractivePhase::ChoosingRelay,
        }
    }

    pub const fn owner_id(&self) -> Uuid {
        self.owner_id
    }

    pub fn is_live(&self) -> bool {
        matches!(
            self.phase,
            LaptopInteractivePhase::Handshaking { .. }
                | LaptopInteractivePhase::AwaitingFirstCode { .. }
                | LaptopInteractivePhase::ShowingSecondCode { .. }
        )
    }

    pub fn retry(&mut self) -> bool {
        if matches!(self.phase,LaptopInteractivePhase::Closed{reason,..} if reason!=InteractiveLaptopCloseReason::Delivered)
        {
            self.phase = LaptopInteractivePhase::ChoosingRelay;
            true
        } else {
            false
        }
    }
    pub fn can_choose_another_relay(&self) -> bool {
        self.available_relays.len() > 1
            && matches!(self.phase,LaptopInteractivePhase::Closed{reason,..} if reason!=InteractiveLaptopCloseReason::Delivered)
    }
    pub fn choose_another_relay(&mut self) -> bool {
        if !self.can_choose_another_relay() {
            return false;
        }
        self.owner_id = Uuid::new_v4();
        self.phase = LaptopInteractivePhase::ChoosingRelay;
        true
    }

    pub fn is_choosing_relay(&self) -> bool {
        matches!(self.phase, LaptopInteractivePhase::ChoosingRelay)
    }

    pub fn is_awaiting_code_input(&self) -> bool {
        matches!(
            self.phase,
            LaptopInteractivePhase::AwaitingFirstCode {
                submitting: false,
                ..
            }
        )
    }

    pub fn has_live_countdown(&self) -> bool {
        matches!(
            self.phase,
            LaptopInteractivePhase::AwaitingFirstCode { .. }
                | LaptopInteractivePhase::ShowingSecondCode { .. }
        )
    }

    pub fn select_previous_relay(&mut self) {
        if self.is_choosing_relay() && !self.available_relays.is_empty() {
            self.selected_relay_index = self
                .selected_relay_index
                .checked_sub(1)
                .unwrap_or(self.available_relays.len() - 1);
        }
    }

    pub fn select_next_relay(&mut self) {
        if self.is_choosing_relay() && !self.available_relays.is_empty() {
            self.selected_relay_index =
                (self.selected_relay_index + 1) % self.available_relays.len();
        }
    }

    pub fn confirm_relay(
        &mut self,
        model: &crate::client::ClientModel,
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

    pub fn insert_text(&mut self, text: &str) {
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

    pub fn delete_backward(&mut self) {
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
    pub fn submit_code(&mut self) -> Option<SubmitInteractiveCodeRequest> {
        let LaptopInteractivePhase::AwaitingFirstCode {
            typed,
            error,
            submitting,
            ..
        } = &mut self.phase
        else {
            return None;
        };
        typed.submit(self.owner_id, error, submitting)
    }

    pub fn apply_state(&mut self, state: InteractiveLaptopState, now: Instant) {
        if matches!(self.phase, LaptopInteractivePhase::Closed { .. }) {
            return;
        }
        let deadline = self.deadline();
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
                    deadline: bounded_deadline(deadline, now, remaining_ms),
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
                    deadline: bounded_deadline(deadline, now, remaining_ms),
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
            } => self.apply_start_failed(crate::interactive::CHECK.into()),
            InteractiveLaptopState::Closed { reason } => {
                self.phase = LaptopInteractivePhase::Closed {
                    reason,
                    notice: reason.summary().to_owned(),
                };
            }
        }
    }

    pub fn apply_submit_answer(&mut self, answer: InteractiveLaptopSubmitAnswer) {
        if !matches!(self.phase, LaptopInteractivePhase::AwaitingFirstCode { .. }) {
            return;
        }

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
                self.phase = LaptopInteractivePhase::Closed {
                    reason: InteractiveLaptopCloseReason::ProtocolError,
                    notice: error.to_string(),
                };
            }
        }
    }

    pub fn apply_start_failed(&mut self, message: String) {
        self.phase = LaptopInteractivePhase::Closed {
            reason: InteractiveLaptopCloseReason::HandshakeFailed,
            notice: message,
        };
    }
}

pub fn time_warning(left: Duration) -> Option<&'static str> {
    if left.is_zero() {
        None
    } else if left <= Duration::from_secs(10) {
        Some("10 seconds or less remaining")
    } else if left <= Duration::from_secs(30) {
        Some("30 seconds or less remaining")
    } else {
        None
    }
}

fn bounded_deadline(previous: Option<Instant>, now: Instant, ms: u64) -> Instant {
    let end = now + Duration::from_millis(ms.min(120_000));
    previous.map_or(end, |d| d.min(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_sender_claim_expiry_owner_loss_and_racing_cancellation() {
        let now = Instant::now();
        let role = InteractivePairingRole::DesktopServer;
        for (expiry, budget) in [(45_000, 45), (600_000, 120)] {
            let mut sender = DesktopInteractiveSession::opening(Uuid::new_v4(), vec![]);
            sender.apply_state(
                InteractiveDesktopState::AwaitingPeer {
                    role,
                    offered_relays: vec![],
                    remaining_ms: expiry,
                },
                now,
            );
            let selected_relay = "https://relay.example".to_owned();
            sender.apply_state(
                InteractiveDesktopState::Handshaking {
                    role,
                    selected_relay: selected_relay.clone(),
                    remaining_ms: 180_000,
                },
                now,
            );
            let show = || InteractiveDesktopState::ShowingFirstCode {
                role,
                selected_relay: selected_relay.clone(),
                d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
                remaining_ms: 120_000,
            };
            sender.apply_state(show(), now + Duration::from_secs(2));
            assert_eq!(sender.deadline(), Some(now + Duration::from_secs(budget)));
            sender.insert_text("wxyz-2345");
            let mut lost = sender.clone();
            lost.apply_submit_answer(InteractiveDesktopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::NotAttemptOwner,
            });
            lost.apply_state(show(), now);
            assert!(!lost.is_live() && !lost.is_uncertain_delivery());
            assert!(sender.submit_code().is_some());
            assert!(sender.submit_code().is_none());
            for reason in [
                InteractiveDesktopCloseReason::Cancelled,
                InteractiveDesktopCloseReason::TimedOut,
                InteractiveDesktopCloseReason::Disconnected,
            ] {
                let mut interrupted = sender.clone();
                interrupted.interrupt(now + Duration::from_secs(budget), reason);
                interrupted.apply_state(show(), now);
                assert!(interrupted.is_uncertain_delivery());
            }
        }
    }
    #[test]
    fn interactive_recipient_budget_starts_after_handshake_and_never_restarts() {
        let now = Instant::now();
        let role = InteractivePairingRole::LaptopClient;
        let selected_relay = "https://relay.example".to_owned();
        let mut receiver = LaptopInteractiveSession::begin("42".repeat(32), vec![]);
        receiver.apply_state(
            InteractiveLaptopState::Handshaking {
                role,
                selected_relay: selected_relay.clone(),
            },
            now,
        );
        assert_eq!(receiver.deadline(), None);
        receiver.apply_state(
            InteractiveLaptopState::AwaitingFirstCode {
                role,
                selected_relay: selected_relay.clone(),
                remaining_ms: 150_000,
            },
            now + Duration::from_secs(5),
        );
        receiver.insert_text("k7qf 2mxp");
        assert!(receiver.submit_code().is_some());
        receiver.apply_state(
            InteractiveLaptopState::ShowingSecondCode {
                role,
                selected_relay,
                l_to_d_code: RedactedInteractiveCode::new("WXYZ-2345"),
                remaining_ms: 120_000,
            },
            now + Duration::from_secs(35),
        );
        assert_eq!(receiver.deadline(), Some(now + Duration::from_secs(125)));
    }
}
