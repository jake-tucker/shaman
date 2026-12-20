//! Loopback administration types for experimental interactive pairing
//! (`shaman-interactive/1`, ADR-0118, #1126, #1144).
//!
//! These types travel ONLY over the authenticated loopback administration API
//! between a machine's own Server and its local TUI/CLI screens. They never
//! cross a Pairing wire to another Peer and are refused to Peers and Sidekicks.
//!
//! Security and redaction guarantees:
//! - [`InteractiveCode`] and [`RedactedInteractiveCode`] wipe their backing
//!   buffers on drop (`Zeroizing<String>`), redact themselves in `Debug`, and
//!   intentionally do NOT implement `Display`.
//! - [`InteractiveDesktopState`] never carries the expected `L -> D` answer or
//!   any peer-controlled text, and clears `d_to_l_code` on [`InteractiveDesktopState::Closed`].
//! - [`InteractiveLaptopState`] hides both codes in
//!   [`InteractiveLaptopState::AwaitingFirstCode`], reveals only `l_to_d_code`
//!   in [`InteractiveLaptopState::ShowingSecondCode`], and clears it on
//!   [`InteractiveLaptopState::Delivered`] or [`InteractiveLaptopState::Closed`].

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{InvitePreview, InviteText};

/// SSE event name for Desktop (`D`) interactive pairing state updates.
pub const INTERACTIVE_DESKTOP_EVENT: &str = "interactive_desktop";

/// SSE event name for Laptop (`L`) interactive pairing state updates.
pub const INTERACTIVE_LAPTOP_EVENT: &str = "interactive_laptop";

/// Local lifecycle only. Whether an owning attempt stream is open.
pub const INTERACTIVE_BUSY_EVENT: &str = "interactive_busy";

/// Exact 32-symbol verification alphabet (all digits and uppercase ASCII
/// letters excluding `0`, `O`, `1`, and `I`).
pub const INTERACTIVE_CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

/// Number of canonical characters in one 40-bit directional verification code.
pub const INTERACTIVE_CODE_CHARS: usize = 8;

/// Role of the local trusted screen in an interactive pairing exchange.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractivePairingRole {
    /// Invite-issuing serving server (`D`).
    DesktopServer,
    /// Invite-receiving client server (`L`).
    LaptopClient,
}

impl InteractivePairingRole {
    /// Plain-language role label shown on the local screen.
    pub const fn label(self) -> &'static str {
        match self {
            Self::DesktopServer => "serving server (issuing invite)",
            Self::LaptopClient => "pairing client (receiving invite)",
        }
    }
}

/// Why user-typed verification input is malformed locally.
///
/// Never spends an attempt, never extends any countdown, and never echoes the
/// typed characters.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveCodeError {
    WrongLength,
    LookAlike,
    NotInAlphabet,
}

impl fmt::Display for InteractiveCodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongLength => "A verification code is eight characters, such as K7QF-2MXP",
            Self::LookAlike => "Verification codes never use 0, O, 1 or I",
            Self::NotInAlphabet => "That character does not appear in verification codes",
        })
    }
}

impl std::error::Error for InteractiveCodeError {}

/// A validated 8-character directional verification code (`XXXX-XXXX` without
/// its separator), wiped on drop, redacted in `Debug`, and without `Display`.
#[derive(Clone, Eq, PartialEq)]
pub struct InteractiveCode(Zeroizing<String>);

impl InteractiveCode {
    /// Validates user-typed verification input locally, tolerating ASCII case,
    /// whitespace, and `-` separators while rejecting wrong lengths, look-alike
    /// symbols (`0`, `O`, `1`, `I`), and any non-alphabet character without
    /// echoing user input.
    pub fn parse(typed: &str) -> Result<Self, InteractiveCodeError> {
        let mut out = Zeroizing::new(String::with_capacity(INTERACTIVE_CODE_CHARS));
        let mut count = 0usize;
        let mut bad_kind: Option<InteractiveCodeError> = None;

        for ch in typed.chars() {
            if ch.is_whitespace() || ch == '-' {
                continue;
            }
            let upper = ch.to_ascii_uppercase();
            let valid = u8::try_from(upper)
                .ok()
                .is_some_and(|byte| INTERACTIVE_CODE_ALPHABET.contains(&byte));
            if valid {
                if count < INTERACTIVE_CODE_CHARS {
                    out.push(upper);
                }
            } else if bad_kind.is_none() {
                bad_kind = Some(if matches!(upper, '0' | 'O' | '1' | 'I') {
                    InteractiveCodeError::LookAlike
                } else {
                    InteractiveCodeError::NotInAlphabet
                });
            }
            count += 1;
        }

        if let Some(err) = bad_kind {
            return Err(err);
        }
        if count != INTERACTIVE_CODE_CHARS {
            return Err(InteractiveCodeError::WrongLength);
        }
        Ok(Self(out))
    }

    /// Canonical 8 uppercase ASCII symbols without separator.
    pub fn canonical(&self) -> &str {
        &self.0
    }

    /// Grouped `XXXX-XXXX` representation in a zeroizing buffer.
    pub fn grouped(&self) -> Zeroizing<String> {
        let (first, second) = self.0.split_at(INTERACTIVE_CODE_CHARS / 2);
        Zeroizing::new(format!("{first}-{second}"))
    }
}

impl fmt::Debug for InteractiveCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InteractiveCode(..)")
    }
}

impl Serialize for InteractiveCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for InteractiveCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let written = Zeroizing::new(String::deserialize(deserializer)?);
        Self::parse(&written).map_err(D::Error::custom)
    }
}

/// A displayed `XXXX-XXXX` verification code carried over loopback SSE to ONLY
/// the owning screen. Wiped on drop, redacted in `Debug`, and without `Display`.
#[derive(Clone, Eq, PartialEq)]
pub struct RedactedInteractiveCode(Zeroizing<String>);

impl RedactedInteractiveCode {
    pub fn new(grouped: impl Into<String>) -> Self {
        Self(Zeroizing::new(grouped.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RedactedInteractiveCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RedactedInteractiveCode(..)")
    }
}

impl Serialize for RedactedInteractiveCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RedactedInteractiveCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let written = Zeroizing::new(String::deserialize(deserializer)?);
        Ok(Self(written))
    }
}

/// Terminal reason a Desktop (`D`) interactive pairing attempt closed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveDesktopCloseReason {
    Delivered,
    UncertainDelivery,
    Cancelled,
    UiClosed,
    FeatureDisabled,
    InviteInvalidated,
    TimedOut,
    WrongCode,
    Disconnected,
    ProtocolError,
    RngFailed,
}

impl InteractiveDesktopCloseReason {
    /// Non-secret user-facing explanation shown after the display is cleared.
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Delivered => {
                "Invite delivered. Confirm on the other machine to finish pairing; delivery alone \
                 grants no access."
            }
            Self::UncertainDelivery => {
                "Invite delivery is uncertain because transmission may have begun. The original \
                 invite remains valid until spent, replaced, withdrawn, or expired. Replace the \
                 invite now if you are unsure."
            }
            Self::Cancelled => {
                "Interactive pairing cancelled. Your full invite remains valid until it expires, \
                 is redeemed, or is replaced."
            }
            Self::UiClosed => "Interactive pairing ended because the issuing screen closed.",
            Self::FeatureDisabled => {
                "Interactive pairing ended because it was turned off in Experimental settings. \
                 Your full invite remains valid."
            }
            Self::InviteInvalidated => {
                "Interactive pairing ended because this invite is no longer valid."
            }
            Self::TimedOut => {
                "Interactive pairing timed out. Open a fresh attempt on both screens to try again."
            }
            Self::WrongCode => {
                "Verification code did not match; interactive pairing ended. Open a fresh attempt \
                 on both screens to try again."
            }
            Self::Disconnected => {
                "Interactive pairing ended because the connection closed. Open a fresh attempt on \
                 both screens to try again."
            }
            Self::ProtocolError | Self::RngFailed => {
                "Interactive pairing failed and ended. Open a fresh attempt on both screens to \
                 try again."
            }
        }
    }
}

/// Terminal reason a Laptop (`L`) interactive pairing attempt closed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveLaptopCloseReason {
    Delivered,
    Cancelled,
    UiClosed,
    FeatureDisabled,
    SelfPairingNotAllowed,
    HandshakeFailed,
    TimedOut,
    CommitmentMismatch,
    WrongCode,
    ProtocolError,
    InvalidDeliveredInvite,
    Disconnected,
    RngFailed,
}

impl InteractiveLaptopCloseReason {
    /// Non-secret user-facing explanation shown after the display is cleared.
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Delivered => "Invite received; review and confirm before pairing.",
            Self::Cancelled => "Interactive pairing cancelled.",
            Self::UiClosed => "Interactive pairing ended because the screen closed.",
            Self::FeatureDisabled => {
                "Interactive pairing ended because it was turned off in Experimental settings."
            }
            Self::SelfPairingNotAllowed => "A server cannot interactively pair with itself.",
            Self::HandshakeFailed => {
                "Could not verify the other machine on the selected relay. Start a fresh attempt \
                 on both screens."
            }
            Self::TimedOut => {
                "Interactive pairing timed out. Start a fresh attempt on both screens."
            }
            Self::CommitmentMismatch
            | Self::ProtocolError
            | Self::InvalidDeliveredInvite
            | Self::RngFailed => {
                "Interactive pairing verification failed and ended. Start a fresh attempt on both \
                 screens."
            }
            Self::WrongCode => {
                "Verification code did not match; interactive pairing ended. Start a fresh \
                 attempt on both screens."
            }
            Self::Disconnected => {
                "Interactive pairing ended because the connection closed. Start a fresh attempt \
                 on both screens."
            }
        }
    }
}

/// UI-visible state pushed over loopback SSE ONLY to `D`'s owning screen.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum InteractiveDesktopState {
    AwaitingPeer {
        role: InteractivePairingRole,
        offered_relays: Vec<String>,
        remaining_ms: u64,
    },
    Handshaking {
        role: InteractivePairingRole,
        selected_relay: String,
        remaining_ms: u64,
    },
    ShowingFirstCode {
        role: InteractivePairingRole,
        selected_relay: String,
        d_to_l_code: RedactedInteractiveCode,
        remaining_ms: u64,
    },
    Closed {
        reason: InteractiveDesktopCloseReason,
    },
}

impl fmt::Debug for InteractiveDesktopState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AwaitingPeer {
                role,
                offered_relays,
                remaining_ms,
            } => f
                .debug_struct("AwaitingPeer")
                .field("role", role)
                .field("offered_relays", offered_relays)
                .field("remaining_ms", remaining_ms)
                .finish(),
            Self::Handshaking {
                role,
                selected_relay,
                remaining_ms,
            } => f
                .debug_struct("Handshaking")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("remaining_ms", remaining_ms)
                .finish(),
            Self::ShowingFirstCode {
                role,
                selected_relay,
                d_to_l_code,
                remaining_ms,
            } => f
                .debug_struct("ShowingFirstCode")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("d_to_l_code", d_to_l_code)
                .field("remaining_ms", remaining_ms)
                .finish(),
            Self::Closed { reason } => f.debug_struct("Closed").field("reason", reason).finish(),
        }
    }
}

/// UI-visible state pushed over loopback SSE ONLY to `L`'s owning screen.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum InteractiveLaptopState {
    Handshaking {
        role: InteractivePairingRole,
        selected_relay: String,
    },
    AwaitingFirstCode {
        role: InteractivePairingRole,
        selected_relay: String,
        remaining_ms: u64,
    },
    ShowingSecondCode {
        role: InteractivePairingRole,
        selected_relay: String,
        l_to_d_code: RedactedInteractiveCode,
        remaining_ms: u64,
    },
    Delivered {
        invite: InviteText,
        preview: InvitePreview,
        selected_relay: String,
    },
    Closed {
        reason: InteractiveLaptopCloseReason,
    },
}

impl fmt::Debug for InteractiveLaptopState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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
                remaining_ms,
            } => f
                .debug_struct("AwaitingFirstCode")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("remaining_ms", remaining_ms)
                .finish(),
            Self::ShowingSecondCode {
                role,
                selected_relay,
                l_to_d_code,
                remaining_ms,
            } => f
                .debug_struct("ShowingSecondCode")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("l_to_d_code", l_to_d_code)
                .field("remaining_ms", remaining_ms)
                .finish(),
            Self::Delivered {
                preview,
                selected_relay,
                ..
            } => f
                .debug_struct("Delivered")
                .field("invite", &"InviteText(..)")
                .field("preview", preview)
                .field("selected_relay", selected_relay)
                .finish(),
            Self::Closed { reason } => f.debug_struct("Closed").field("reason", reason).finish(),
        }
    }
}

/// Current server-side opt-in status for experimental interactive pairing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InteractivePairingStatus {
    pub enabled: bool,
}

/// Request to explicitly open one interactive pairing attempt on `D`.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct OpenInteractiveDesktopRequest {
    pub owner_id: Uuid,
    pub invite: InviteText,
    pub offered_relays: Vec<String>,
}

impl fmt::Debug for OpenInteractiveDesktopRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenInteractiveDesktopRequest")
            .field("owner_id", &self.owner_id)
            .field("invite", &"InviteText(..)")
            .field("offered_relays", &self.offered_relays)
            .finish()
    }
}

/// Request to start one locked interactive pairing exchange on `L`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StartInteractiveLaptopRequest {
    pub owner_id: Uuid,
    pub expected_serving_pin: String,
    pub selected_relay: String,
}

/// Request to submit a user-typed verification code on either screen.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SubmitInteractiveCodeRequest {
    pub owner_id: Uuid,
    pub code: InteractiveCode,
}

/// Request to explicitly cancel the owning UI's interactive attempt.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CancelInteractiveRequest {
    pub owner_id: Uuid,
}

/// Outcome of submitting the `L -> D` code on `D`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveDesktopSubmitOutcome {
    Delivered,
    UncertainDelivery,
}

/// Outcome of cancelling an interactive attempt on `D`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum InteractiveDesktopCancelOutcome {
    CancelledBeforeRelease,
    UncertainDelivery,
    AlreadyClosed {
        reason: InteractiveDesktopCloseReason,
    },
}

/// Outcome of submitting the `D -> L` code on `L`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveLaptopSubmitOutcome {
    VerifiedRevealSecondCode,
}

/// Structured error returned when submitting a code or cancelling.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InteractiveCodeSubmitError {
    Malformed { problem: InteractiveCodeError },
    NotAttemptOwner,
    NotAwaitingCode,
    WrongCode,
    Closed { notice: String },
}

impl fmt::Display for InteractiveCodeSubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { problem } => fmt::Display::fmt(problem, f),
            Self::NotAttemptOwner => f.write_str(
                "Only the client that opened this interactive pairing attempt may act on it.",
            ),
            Self::NotAwaitingCode => {
                f.write_str("Interactive pairing is not currently waiting for a verification code.")
            }
            Self::WrongCode => {
                f.write_str("Verification code did not match; interactive pairing ended.")
            }
            Self::Closed { notice } => write!(f, "Interactive pairing ended: {notice}"),
        }
    }
}

impl std::error::Error for InteractiveCodeSubmitError {}

/// Typed answer to `POST /v1/pairing/interactive/desktop/code`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum InteractiveDesktopSubmitAnswer {
    Ok {
        outcome: InteractiveDesktopSubmitOutcome,
    },
    Err {
        error: InteractiveCodeSubmitError,
    },
}

/// Typed answer to `POST /v1/pairing/interactive/desktop/cancel`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum InteractiveDesktopCancelAnswer {
    Ok {
        outcome: InteractiveDesktopCancelOutcome,
    },
    Err {
        error: InteractiveCodeSubmitError,
    },
}

/// Typed answer to `POST /v1/pairing/interactive/laptop/code`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum InteractiveLaptopSubmitAnswer {
    Ok {
        outcome: InteractiveLaptopSubmitOutcome,
    },
    Err {
        error: InteractiveCodeSubmitError,
    },
}

/// Typed answer to `POST /v1/pairing/interactive/laptop/cancel`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum InteractiveLaptopCancelAnswer {
    Ok,
    Err { error: InteractiveCodeSubmitError },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_code_parses_grouped_and_rejects_malformed_without_echoing() {
        let code = InteractiveCode::parse("k7qf-2mxp").expect("valid grouped lowercase");
        assert_eq!(code.canonical(), "K7QF2MXP");
        assert_eq!(code.grouped().as_str(), "K7QF-2MXP");

        assert_eq!(
            InteractiveCode::parse("K7QF-2MX").unwrap_err(),
            InteractiveCodeError::WrongLength
        );
        assert_eq!(
            InteractiveCode::parse("K7QF-2MXP2").unwrap_err(),
            InteractiveCodeError::WrongLength
        );
        for look_alike in ["07QF-2MXP", "O7QF-2MXP", "17QF-2MXP", "I7QF-2MXP", "0000"] {
            let err = InteractiveCode::parse(look_alike).unwrap_err();
            assert_eq!(err, InteractiveCodeError::LookAlike);
            assert!(!err.to_string().contains(look_alike));
        }
        let err = InteractiveCode::parse("K7QF-2MX!").unwrap_err();
        assert_eq!(err, InteractiveCodeError::NotInAlphabet);
        assert!(!err.to_string().contains("K7QF"));
    }

    #[test]
    fn debug_representations_redact_codes_and_invites() {
        let code = InteractiveCode::parse("K7QF-2MXP").unwrap();
        assert!(!format!("{code:?}").contains("K7QF"));
        assert!(!format!("{code:?}").contains("2MXP"));

        let display_code = RedactedInteractiveCode::new("K7QF-2MXP");
        assert!(!format!("{display_code:?}").contains("K7QF"));

        let desktop_state = InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: "https://relay.example.com".to_owned(),
            d_to_l_code: display_code.clone(),
            remaining_ms: 90_000,
        };
        assert!(!format!("{desktop_state:?}").contains("K7QF"));

        let laptop_state = InteractiveLaptopState::ShowingSecondCode {
            role: InteractivePairingRole::LaptopClient,
            selected_relay: "https://relay.example.com".to_owned(),
            l_to_d_code: display_code,
            remaining_ms: 90_000,
        };
        assert!(!format!("{laptop_state:?}").contains("K7QF"));

        let open_req = OpenInteractiveDesktopRequest {
            owner_id: Uuid::new_v4(),
            invite: InviteText("shaman-v2-SECRETTOKENVALUE".to_owned()),
            offered_relays: vec!["https://relay.example.com".to_owned()],
        };
        assert!(!format!("{open_req:?}").contains("SECRETTOKENVALUE"));

        let submit_req = SubmitInteractiveCodeRequest {
            owner_id: Uuid::new_v4(),
            code,
        };
        assert!(!format!("{submit_req:?}").contains("K7QF"));
    }

    #[test]
    fn desktop_and_laptop_states_round_trip_json() {
        let state = InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: "https://relay.example.com".to_owned(),
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
            remaining_ms: 119_000,
        };
        let json = serde_json::to_string(&state).unwrap();
        let decoded: InteractiveDesktopState = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, state);

        let laptop = InteractiveLaptopState::AwaitingFirstCode {
            role: InteractivePairingRole::LaptopClient,
            selected_relay: "https://relay.example.com".to_owned(),
            remaining_ms: 120_000,
        };
        let json = serde_json::to_string(&laptop).unwrap();
        let decoded: InteractiveLaptopState = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, laptop);
    }
}
