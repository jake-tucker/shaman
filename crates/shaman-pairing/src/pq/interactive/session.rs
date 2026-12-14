//! State machines, owning-client controls, atomic cross-relay claim, and
//! serialized Invite release for experimental interactive pairing
//! (`shaman-interactive/1`, ADR-0118, #1126, #1143).
//!
//! Key invariants enforced structurally:
//! - Both endpoints enforce their own local `interactive_pairing` setting gate
//!   at initiation, handshake admission, claim, verification, and release/accept.
//! - Enabling `interactive_pairing` opens nothing by itself; disabling aborts
//!   pending exchanges immediately without affecting ordinary Invites or Pairings.
//! - `D` owns at most ONE live attempt across all offered relays, owned by one
//!   [`UiOwnerId`]. Another attached client cannot submit codes, cancel, or take
//!   over. Dropping the owning handle signals UI loss and terminates the attempt.
//! - Atomic claim happens on `D` ONLY after completed fresh PQ mTLS 1.3 proof
//!   and `Finished`, immediately before Frame 1. Stale, malformed, legacy, self,
//!   or token-bearing handshakes spend nothing. Once claimed, ANY disconnect or
//!   failure consumes the attempt; no retry or replacement channel is allowed.
//! - `L` draws `Y` ONLY after receiving Frame 1 (`0x01 || C`), verifies `C`
//!   against its own `M` before prompting, hides both codes until its local
//!   constant-time `D -> L` check succeeds, rejects early/unexpected frames
//!   before its check (zero acceptance before `L` checks), and validates both
//!   serving pin and selected relay inside the delivered v2 Invite.
//! - `D` writes zero Invite bytes before its local constant-time `L -> D` check
//!   and final serialized liveness check pass, and reports `UncertainDelivery`
//!   whenever cancellation, disabling, invalidation, or I/O failure occurs after
//!   any byte of Frame 4 may have entered the transport.

use std::{
    collections::BTreeSet,
    fmt,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use ring::rand::{SecureRandom as _, SystemRandom};
use shaman_identity::{CanonicalIdentity, Fingerprint, IdentitySigner, SignContext};
use shaman_protocol::{InvitePreview, Way};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    sync::{Notify, mpsc, oneshot, watch},
    time::Instant,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use uuid::Uuid;

use super::{
    channel::{
        InteractiveAdmission, InteractiveAuthFailure, InteractiveChannelError,
        InteractiveClientChannel, InteractivePreProofPolicy, InteractiveServerChannel,
        interactive_client_config, interactive_server_config,
    },
    codec::{
        CanonicalRelayAddress, SALT_LEN, SHARE_LEN, TranscriptInputs, VerificationCode,
        VerificationCodeError, WipedArray, WipedString, build_transcript_m, compute_commitment,
        derive_directional_codes, verify_commitment,
    },
    wire::{
        WireError, WriteInviteOutcome, encode_invite_frame, read_commitment_frame,
        read_invite_frame_after_tag, read_opening_frame, read_response_frame,
        write_commitment_frame, write_invite_frame_tracked, write_opening_frame,
        write_response_frame,
    },
};
use crate::{
    SERVING_IDENTITY_NAME,
    invite_v2::{InviteToken, InviteV2, parse_invite_v2},
};

/// Default human verification timeout: 2 minutes from verification start (or
/// remaining Invite lifetime, whichever is shorter).
pub const INTERACTIVE_VERIFICATION_TIMEOUT: Duration = Duration::from_secs(120);

/// Default separate network deadline for TLS handshake and protocol frame I/O.
pub const DEFAULT_NETWORK_DEADLINE: Duration = Duration::from_secs(10);

/// Injectable timing configuration keeping network deadlines separate from the
/// human verification window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InteractiveTimings {
    /// Total human verification window (`<= 2 minutes`, clamped by invite expiry on `D`).
    pub verification_timeout: Duration,
    /// Separate per-step network I/O and handshake deadline.
    pub network_deadline: Duration,
}

impl Default for InteractiveTimings {
    fn default() -> Self {
        Self {
            verification_timeout: INTERACTIVE_VERIFICATION_TIMEOUT,
            network_deadline: DEFAULT_NETWORK_DEADLINE,
        }
    }
}

/// Role of the local trusted screen in an interactive pairing exchange.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InteractiveRole {
    /// Invite-issuing Serving Server (`D`).
    DesktopServer,
    /// Invite-receiving Client Server (`L`).
    LaptopClient,
}

/// Opaque identifier of the single UI session (for example one `/serve`
/// client or interactive `shaman serve pair` terminal) that owns an attempt.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct UiOwnerId(Uuid);

impl UiOwnerId {
    pub fn fresh() -> Self {
        Self(Uuid::new_v4())
    }

    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }

    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

/// Cryptographic random source for `X` (10 bytes), `salt` (32 bytes), and `Y`
/// (10 bytes). Defaults to the OS CSPRNG (`ring::rand::SystemRandom`) and is
/// injectable for deterministic and ordering tests.
pub trait InteractiveRng: Send + Sync + fmt::Debug {
    fn fill_x(&self, dest: &mut [u8; SHARE_LEN]) -> Result<(), RngError>;
    fn fill_salt(&self, dest: &mut [u8; SALT_LEN]) -> Result<(), RngError>;
    fn fill_y(&self, dest: &mut [u8; SHARE_LEN]) -> Result<(), RngError>;
}

/// Production OS cryptographic random source (`ring::rand::SystemRandom`).
#[derive(Debug)]
pub struct OsInteractiveRng {
    random: SystemRandom,
}

impl Default for OsInteractiveRng {
    fn default() -> Self {
        Self {
            random: SystemRandom::new(),
        }
    }
}

impl InteractiveRng for OsInteractiveRng {
    fn fill_x(&self, dest: &mut [u8; SHARE_LEN]) -> Result<(), RngError> {
        self.random.fill(dest).map_err(|_| RngError)
    }

    fn fill_salt(&self, dest: &mut [u8; SALT_LEN]) -> Result<(), RngError> {
        self.random.fill(dest).map_err(|_| RngError)
    }

    fn fill_y(&self, dest: &mut [u8; SHARE_LEN]) -> Result<(), RngError> {
        self.random.fill(dest).map_err(|_| RngError)
    }
}

/// Error returned when the cryptographic random source fails.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RngError;

impl fmt::Display for RngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cryptographic random source failed")
    }
}

impl std::error::Error for RngError {}

/// Live check and change-subscription seam for the Invite backing an
/// interactive attempt on `D` (implemented by `PqServingCore` and injectable in
/// unit tests).
pub trait InviteLiveness: Send + Sync + fmt::Debug {
    /// Returns `Some(expires_at)` if the Invite identified by `token` is still
    /// `Outstanding` and unexpired at `now`; returns `None` if spent,
    /// superseded, discarded, or expired.
    fn outstanding_expiry(&self, token: &InviteToken, now: Instant) -> Option<Instant>;

    /// Subscribes to ledger mutations (redemption, supersession, discard) so
    /// pending interactive exchanges wake and abort immediately.
    fn subscribe(&self) -> watch::Receiver<u64>;
}

/// Error returned when opening an interactive attempt on `D`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OpenAttemptError {
    /// Local `interactive_pairing` setting is disabled.
    FeatureDisabled,
    /// Another interactive attempt is already live (no takeover or silent replacement).
    AttemptAlreadyOpen,
    /// Invite text is malformed, oversized, or does not match `D`'s serving pin.
    InvalidInvite,
    /// Invite has no offered canonical Relay addresses or mismatches offered relays.
    NoOfferedRelay,
    /// Backing Invite is already expired, spent, superseded, or discarded.
    InviteNotLive,
}

impl fmt::Display for OpenAttemptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FeatureDisabled => {
                "interactive pairing is turned off in Experimental settings on this server"
            }
            Self::AttemptAlreadyOpen => {
                "an interactive pairing attempt is already open; cancel or finish it first"
            }
            Self::InvalidInvite => "invite is not a valid canonical v2 invite for this server",
            Self::NoOfferedRelay => {
                "interactive pairing requires at least one canonical offered relay in the invite"
            }
            Self::InviteNotLive => "invite is no longer live",
        })
    }
}

impl std::error::Error for OpenAttemptError {}

/// Error returned when submitting a typed verification code on either screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeSubmissionError {
    /// Input was malformed locally (wrong length, look-alike, or non-alphabet).
    /// Does NOT spend the attempt and does NOT extend the countdown.
    Malformed(VerificationCodeError),
    /// Caller does not own this UI attempt (another attached client).
    NotAttemptOwner,
    /// Attempt is not currently awaiting a verification code (already closed or
    /// still handshaking).
    NotAwaitingCode,
    /// Complete well-formed code did not match in constant time; attempt has
    /// been terminated and spent.
    WrongCode,
    /// Attempt closed concurrently (cancelled, disabled, expired, disconnected,
    /// or invite invalidated) before release could complete.
    Closed(CloseNotice),
}

impl fmt::Display for CodeSubmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(err) => fmt::Display::fmt(err, f),
            Self::NotAttemptOwner => f.write_str(
                "only the client that opened this interactive pairing attempt may act on it",
            ),
            Self::NotAwaitingCode => {
                f.write_str("interactive pairing is not currently waiting for a verification code")
            }
            Self::WrongCode => {
                f.write_str("verification code did not match; interactive pairing ended")
            }
            Self::Closed(notice) => write!(f, "interactive pairing ended: {notice}"),
        }
    }
}

impl std::error::Error for CodeSubmissionError {}

/// Generic, non-secret close notice shared across code submission results.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseNotice {
    Cancelled,
    UiClosed,
    FeatureDisabled,
    InviteInvalidated,
    TimedOut,
    Disconnected,
    ProtocolError,
    UncertainDelivery,
    Delivered,
}

impl fmt::Display for CloseNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "cancelled",
            Self::UiClosed => "issuing screen closed",
            Self::FeatureDisabled => "interactive pairing was turned off",
            Self::InviteInvalidated => "invite is no longer valid",
            Self::TimedOut => "verification timed out",
            Self::Disconnected => "connection closed",
            Self::ProtocolError => "verification failed",
            Self::UncertainDelivery => {
                "invite delivery is uncertain because transmission may have begun; replace the invite now"
            }
            Self::Delivered => "invite delivered",
        })
    }
}

/// Outcome returned to `D`'s owning UI when submitting the `L -> D` code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopSubmitOutcome {
    /// Local `L -> D` check and final liveness check passed, and Frame 4 was
    /// written and flushed cleanly.
    Delivered,
    /// Local `L -> D` check passed and transmission of Frame 4 may have begun,
    /// but cancellation, disabling, invalidation, or I/O failure intervened
    /// before completion. Offer immediate replacement; the original Invite stays
    /// valid until spent, replaced, withdrawn, or expired.
    UncertainDelivery,
}

/// Outcome returned to `D`'s owning UI when explicitly cancelling an attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CancelOutcome {
    /// Cancelled cleanly with zero Invite bytes written.
    CancelledBeforeRelease,
    /// Cancellation raced with release after Invite bytes may have left the
    /// transport; offer immediate replacement.
    UncertainDelivery,
    /// Attempt had already finished before cancellation arrived.
    AlreadyClosed(DesktopCloseReason),
}

/// Terminal reason an interactive attempt on `D` closed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopCloseReason {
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

impl DesktopCloseReason {
    fn to_notice(self) -> CloseNotice {
        match self {
            Self::Delivered => CloseNotice::Delivered,
            Self::UncertainDelivery => CloseNotice::UncertainDelivery,
            Self::Cancelled => CloseNotice::Cancelled,
            Self::UiClosed => CloseNotice::UiClosed,
            Self::FeatureDisabled => CloseNotice::FeatureDisabled,
            Self::InviteInvalidated => CloseNotice::InviteInvalidated,
            Self::TimedOut => CloseNotice::TimedOut,
            Self::WrongCode | Self::ProtocolError | Self::RngFailed => CloseNotice::ProtocolError,
            Self::Disconnected => CloseNotice::Disconnected,
        }
    }
}

/// UI-visible state exposed ONLY to `D`'s owning screen.
///
/// Never exposes `l_to_d` (the expected answer to `D`'s prompt), never embeds
/// peer-controlled strings, redacts `d_to_l_code` in `Debug`, and clears the
/// displayed code immediately on transition to [`Self::Closed`].
#[derive(Clone, Eq, PartialEq)]
pub enum DesktopUiState {
    AwaitingPeer {
        role: InteractiveRole,
        offered_relays: Vec<CanonicalRelayAddress>,
        invite_expires_at: Instant,
    },
    Handshaking {
        role: InteractiveRole,
        selected_relay: CanonicalRelayAddress,
        deadline: Instant,
    },
    ShowingFirstCode {
        role: InteractiveRole,
        selected_relay: CanonicalRelayAddress,
        d_to_l_code: WipedString,
        deadline: Instant,
    },
    Closed {
        reason: DesktopCloseReason,
    },
}

impl fmt::Debug for DesktopUiState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AwaitingPeer {
                role,
                offered_relays,
                invite_expires_at,
            } => f
                .debug_struct("AwaitingPeer")
                .field("role", role)
                .field("offered_relays", offered_relays)
                .field("invite_expires_at", invite_expires_at)
                .finish(),
            Self::Handshaking {
                role,
                selected_relay,
                deadline,
            } => f
                .debug_struct("Handshaking")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("deadline", deadline)
                .finish(),
            Self::ShowingFirstCode {
                role,
                selected_relay,
                d_to_l_code,
                deadline,
            } => f
                .debug_struct("ShowingFirstCode")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("d_to_l_code", d_to_l_code)
                .field("deadline", deadline)
                .finish(),
            Self::Closed { reason } => f.debug_struct("Closed").field("reason", reason).finish(),
        }
    }
}

/// Result of handling one inbound `shaman-interactive/1` connection on `D`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DesktopConnectionOutcome {
    /// Connection was rejected BEFORE atomic claim (feature disabled, no live
    /// attempt, wrong relay, already claimed by another relay, invite no longer
    /// live, UI closed, or TLS/channel failure). Spent NOTHING.
    RejectedWithoutSpending(DesktopRejectReason),
    /// Connection atomically claimed the attempt and concluded with `reason`
    /// (spending the attempt in every case).
    AttemptConcluded(DesktopCloseReason),
}

/// Why an inbound connection on `D` was rejected without spending any attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopRejectReason {
    FeatureDisabled,
    NoLiveAttempt,
    RelayNotOffered,
    AlreadyClaimed,
    InviteNotLive,
    UiClosed,
    SelfPairingNotAllowed,
    HandshakeFailed,
}

/// Specification for explicitly opening one interactive pairing attempt on `D`.
#[derive(Clone)]
pub struct DesktopAttemptSpec {
    pub owner: UiOwnerId,
    pub invite_text: WipedString,
    pub offered_relays: BTreeSet<CanonicalRelayAddress>,
}

impl fmt::Debug for DesktopAttemptSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopAttemptSpec")
            .field("owner", &self.owner)
            .field("invite_text", &self.invite_text)
            .field("offered_relays", &self.offered_relays)
            .finish()
    }
}

struct CodeSubmission {
    code: VerificationCode,
    reply: oneshot::Sender<Result<DesktopSubmitOutcome, CodeSubmissionError>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AttemptLifecycle {
    AwaitingPeer,
    Claimed,
    Releasing,
    Closed(DesktopCloseReason),
}

struct ReleaseState {
    lifecycle: AttemptLifecycle,
    may_have_left: Arc<AtomicBool>,
    abort_reason: Option<DesktopCloseReason>,
}

struct ActiveDesktopAttempt {
    id: u64,
    owner: UiOwnerId,
    invite_token: InviteToken,
    invite_text: WipedString,
    invite_expires_at: Instant,
    offered_relays: BTreeSet<CanonicalRelayAddress>,
    owner_alive: Arc<AtomicBool>,
    state_tx: watch::Sender<DesktopUiState>,
    abort_notify: Arc<Notify>,
    release: Arc<StdMutex<ReleaseState>>,
    code_tx: StdMutex<Option<mpsc::Sender<CodeSubmission>>>,
}

impl ActiveDesktopAttempt {
    /// Signals an external abort (cancel, UI closed, feature disabled, invite
    /// invalidated) serialized against [`AttemptLifecycle::Releasing`].
    ///
    /// Returns `true` if the attempt was terminated immediately while still
    /// `AwaitingPeer` (before any peer claimed it).
    fn request_abort(&self, reason: DesktopCloseReason) -> bool {
        let immediate_close = {
            let mut release = self
                .release
                .lock()
                .expect("interactive release lock is not poisoned");
            match release.lifecycle {
                AttemptLifecycle::Closed(_) => false,
                AttemptLifecycle::AwaitingPeer => {
                    release.lifecycle = AttemptLifecycle::Closed(reason);
                    release.abort_reason = Some(reason);
                    true
                }
                AttemptLifecycle::Claimed | AttemptLifecycle::Releasing => {
                    if release.abort_reason.is_none() {
                        release.abort_reason = Some(reason);
                    }
                    false
                }
            }
        };
        if immediate_close {
            let _ = self.state_tx.send(DesktopUiState::Closed { reason });
        }
        self.abort_notify.notify_waiters();
        immediate_close
    }

    fn current_abort(&self) -> Option<DesktopCloseReason> {
        self.release
            .lock()
            .expect("interactive release lock is not poisoned")
            .abort_reason
    }

    fn is_unclaimed_and_live(&self) -> bool {
        let release = self
            .release
            .lock()
            .expect("interactive release lock is not poisoned");
        matches!(release.lifecycle, AttemptLifecycle::AwaitingPeer)
            && self.owner_alive.load(Ordering::Acquire)
    }

    fn is_closed(&self) -> bool {
        matches!(
            self.release
                .lock()
                .expect("interactive release lock is not poisoned")
                .lifecycle,
            AttemptLifecycle::Closed(_)
        )
    }

    fn finish(&self, reason: DesktopCloseReason) {
        {
            let mut release = self
                .release
                .lock()
                .expect("interactive release lock is not poisoned");
            release.lifecycle = AttemptLifecycle::Closed(reason);
        }
        *self
            .code_tx
            .lock()
            .expect("interactive code channel lock is not poisoned") = None;
        let _ = self.state_tx.send(DesktopUiState::Closed { reason });
    }
}

/// Coordinates at most one live UI-owned interactive pairing attempt across all
/// offered relays on a Serving Server (`D`).
#[derive(Clone)]
pub struct DesktopInteractiveCoordinator {
    server_pin: Fingerprint,
    gate: watch::Receiver<bool>,
    liveness: Arc<dyn InviteLiveness>,
    timings: InteractiveTimings,
    rng: Arc<dyn InteractiveRng>,
    next_attempt_id: Arc<AtomicU64>,
    active: Arc<StdMutex<Option<Arc<ActiveDesktopAttempt>>>>,
}

impl fmt::Debug for DesktopInteractiveCoordinator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopInteractiveCoordinator")
            .field("server_pin", &self.server_pin)
            .field("interactive_pairing_enabled", &*self.gate.borrow())
            .field("timings", &self.timings)
            .finish()
    }
}

impl DesktopInteractiveCoordinator {
    pub fn new(
        server_pin: Fingerprint,
        gate: watch::Receiver<bool>,
        liveness: Arc<dyn InviteLiveness>,
    ) -> Self {
        Self::with_timings_and_rng(
            server_pin,
            gate,
            liveness,
            InteractiveTimings::default(),
            Arc::new(OsInteractiveRng::default()),
        )
    }

    pub fn with_timings_and_rng(
        server_pin: Fingerprint,
        gate: watch::Receiver<bool>,
        liveness: Arc<dyn InviteLiveness>,
        timings: InteractiveTimings,
        rng: Arc<dyn InteractiveRng>,
    ) -> Self {
        Self {
            server_pin,
            gate,
            liveness,
            timings,
            rng,
            next_attempt_id: Arc::new(AtomicU64::new(1)),
            active: Arc::new(StdMutex::new(None)),
        }
    }

    /// Whether the local `interactive_pairing` setting is currently enabled.
    pub fn is_enabled(&self) -> bool {
        *self.gate.borrow()
    }

    /// Whether an active (non-closed) attempt is currently held.
    pub fn has_live_attempt(&self) -> bool {
        let guard = self
            .active
            .lock()
            .expect("interactive coordinator lock is not poisoned");
        guard.as_ref().is_some_and(|attempt| !attempt.is_closed())
    }

    /// Explicitly opens ONE interactive pairing attempt owned by `spec.owner`
    /// across all `spec.offered_relays`.
    ///
    /// Enabling `interactive_pairing` opens nothing by itself; only this call
    /// opens an attempt. Refuses while disabled, when another attempt is live,
    /// when the Invite is invalid or not live, or when no canonical offered
    /// relay is present in the Invite.
    pub fn open_attempt(
        &self,
        spec: DesktopAttemptSpec,
    ) -> Result<DesktopAttemptHandle, OpenAttemptError> {
        if !self.is_enabled() {
            return Err(OpenAttemptError::FeatureDisabled);
        }
        if spec.offered_relays.is_empty() {
            return Err(OpenAttemptError::NoOfferedRelay);
        }
        let parsed = parse_invite_v2(spec.invite_text.as_str())
            .map_err(|_| OpenAttemptError::InvalidInvite)?;
        if parsed.serving_pin != self.server_pin {
            return Err(OpenAttemptError::InvalidInvite);
        }
        // Every offered relay MUST appear in the Invite's ways so L's relay
        // membership check can succeed.
        let invite_relays: BTreeSet<&str> = parsed
            .ways
            .iter()
            .filter_map(|way| match way {
                Way::Relay(address) => Some(address.as_str()),
                _ => None,
            })
            .collect();
        if !spec
            .offered_relays
            .iter()
            .all(|relay| invite_relays.contains(relay.as_str()))
        {
            return Err(OpenAttemptError::NoOfferedRelay);
        }

        let now = Instant::now();
        let Some(invite_expires_at) = self.liveness.outstanding_expiry(&parsed.token, now) else {
            return Err(OpenAttemptError::InviteNotLive);
        };

        let offered_list: Vec<CanonicalRelayAddress> =
            spec.offered_relays.iter().cloned().collect();
        let (state_tx, state_rx) = watch::channel(DesktopUiState::AwaitingPeer {
            role: InteractiveRole::DesktopServer,
            offered_relays: offered_list,
            invite_expires_at,
        });
        let id = self.next_attempt_id.fetch_add(1, Ordering::AcqRel);
        let owner_alive = Arc::new(AtomicBool::new(true));
        let attempt = Arc::new(ActiveDesktopAttempt {
            id,
            owner: spec.owner,
            invite_token: parsed.token,
            invite_text: spec.invite_text,
            invite_expires_at,
            offered_relays: spec.offered_relays,
            owner_alive: owner_alive.clone(),
            state_tx,
            abort_notify: Arc::new(Notify::new()),
            release: Arc::new(StdMutex::new(ReleaseState {
                lifecycle: AttemptLifecycle::AwaitingPeer,
                may_have_left: Arc::new(AtomicBool::new(false)),
                abort_reason: None,
            })),
            code_tx: StdMutex::new(None),
        });

        {
            let mut slot = self
                .active
                .lock()
                .expect("interactive coordinator lock is not poisoned");
            if slot.as_ref().is_some_and(|existing| !existing.is_closed()) {
                return Err(OpenAttemptError::AttemptAlreadyOpen);
            }
            *slot = Some(attempt.clone());
        }

        // Background watcher immediately terminates an unclaimed attempt (or
        // signals a claimed one) when the setting turns off, the invite is
        // invalidated, or the invite expires.
        self.spawn_lifecycle_watcher(attempt.clone());

        Ok(DesktopAttemptHandle {
            attempt_id: id,
            owner: spec.owner,
            coordinator: self.clone(),
            attempt,
            owner_alive,
            state_rx,
        })
    }

    fn spawn_lifecycle_watcher(&self, attempt: Arc<ActiveDesktopAttempt>) {
        let mut gate = self.gate.clone();
        let mut liveness_rx = self.liveness.subscribe();
        let liveness = self.liveness.clone();
        let active_slot = self.active.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let mut state_rx = attempt.state_tx.subscribe();
            loop {
                if attempt.is_closed() {
                    break;
                }
                if !*gate.borrow() {
                    if attempt.request_abort(DesktopCloseReason::FeatureDisabled) {
                        clear_slot_if_same(&active_slot, attempt.id);
                    }
                    break;
                }
                if liveness
                    .outstanding_expiry(&attempt.invite_token, Instant::now())
                    .is_none()
                {
                    if attempt.request_abort(DesktopCloseReason::InviteInvalidated) {
                        clear_slot_if_same(&active_slot, attempt.id);
                    }
                    break;
                }
                let sleep_until = tokio::time::sleep_until(attempt.invite_expires_at);
                tokio::pin!(sleep_until);
                tokio::select! {
                    biased;
                    changed = state_rx.changed() => {
                        if changed.is_err() || matches!(*state_rx.borrow(), DesktopUiState::Closed { .. }) {
                            break;
                        }
                    }
                    changed = gate.changed() => {
                        if changed.is_err() || !*gate.borrow() {
                            if attempt.request_abort(DesktopCloseReason::FeatureDisabled) {
                                clear_slot_if_same(&active_slot, attempt.id);
                            }
                            break;
                        }
                    }
                    changed = liveness_rx.changed() => {
                        if changed.is_err() || liveness.outstanding_expiry(&attempt.invite_token, Instant::now()).is_none() {
                            if attempt.request_abort(DesktopCloseReason::InviteInvalidated) {
                                clear_slot_if_same(&active_slot, attempt.id);
                            }
                            break;
                        }
                    }
                    () = &mut sleep_until => {
                        if attempt.request_abort(DesktopCloseReason::TimedOut) {
                            clear_slot_if_same(&active_slot, attempt.id);
                        }
                        break;
                    }
                }
            }
        });
    }

    /// Returns a pre-proof handshake admission policy for inbound
    /// `shaman-interactive/1` arrivals over `relay`.
    ///
    /// Rejects handshakes BEFORE expensive client PQ signature verification
    /// when `interactive_pairing` is off or no unclaimed attempt offers `relay`,
    /// without spending any attempt.
    pub fn pre_proof_policy(
        &self,
        relay: CanonicalRelayAddress,
    ) -> Arc<dyn InteractivePreProofPolicy> {
        Arc::new(CoordinatorPreProofPolicy {
            coordinator: self.clone(),
            relay,
        })
    }

    /// Submits a user-typed `L -> D` code on behalf of `owner`.
    ///
    /// Rejects non-owning attached clients with [`CodeSubmissionError::NotAttemptOwner`],
    /// validates syntax locally before touching the attempt, and compares
    /// complete codes in constant time before serialized Invite release.
    pub async fn submit_code_as(
        &self,
        owner: UiOwnerId,
        raw_input: &str,
    ) -> Result<DesktopSubmitOutcome, CodeSubmissionError> {
        let attempt = {
            let guard = self
                .active
                .lock()
                .expect("interactive coordinator lock is not poisoned");
            guard.clone()
        };
        let Some(attempt) = attempt else {
            return Err(CodeSubmissionError::NotAwaitingCode);
        };
        if attempt.owner != owner {
            return Err(CodeSubmissionError::NotAttemptOwner);
        }
        // Reject malformed input locally BEFORE touching attempt state or
        // extending any deadline!
        let parsed = VerificationCode::parse(raw_input).map_err(CodeSubmissionError::Malformed)?;

        let tx = attempt
            .code_tx
            .lock()
            .expect("interactive code channel lock is not poisoned")
            .clone();
        let Some(tx) = tx else {
            let state = attempt.state_tx.borrow().clone();
            return match state {
                DesktopUiState::Closed { reason } => {
                    Err(CodeSubmissionError::Closed(reason.to_notice()))
                }
                _ => Err(CodeSubmissionError::NotAwaitingCode),
            };
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        if tx
            .send(CodeSubmission {
                code: parsed,
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            let state = attempt.state_tx.borrow().clone();
            return match state {
                DesktopUiState::Closed { reason } => {
                    Err(CodeSubmissionError::Closed(reason.to_notice()))
                }
                _ => Err(CodeSubmissionError::NotAwaitingCode),
            };
        }

        match reply_rx.await {
            Ok(outcome) => outcome,
            Err(_) => {
                let state = attempt.state_tx.borrow().clone();
                match state {
                    DesktopUiState::Closed { reason } => {
                        Err(CodeSubmissionError::Closed(reason.to_notice()))
                    }
                    _ => Err(CodeSubmissionError::NotAwaitingCode),
                }
            }
        }
    }

    /// Cancels the active attempt on behalf of `owner`, serialized against
    /// Invite release.
    pub async fn cancel_as(&self, owner: UiOwnerId) -> Result<CancelOutcome, CodeSubmissionError> {
        let attempt = {
            let guard = self
                .active
                .lock()
                .expect("interactive coordinator lock is not poisoned");
            guard.clone()
        };
        let Some(attempt) = attempt else {
            return Err(CodeSubmissionError::NotAwaitingCode);
        };
        if attempt.owner != owner {
            return Err(CodeSubmissionError::NotAttemptOwner);
        }
        Ok(self.cancel_attempt_inner(&attempt).await)
    }

    async fn cancel_attempt_inner(&self, attempt: &Arc<ActiveDesktopAttempt>) -> CancelOutcome {
        let mut state_rx = attempt.state_tx.subscribe();
        {
            let release = attempt
                .release
                .lock()
                .expect("interactive release lock is not poisoned");
            if let AttemptLifecycle::Closed(reason) = release.lifecycle {
                return CancelOutcome::AlreadyClosed(reason);
            }
        }
        if attempt.request_abort(DesktopCloseReason::Cancelled) {
            clear_slot_if_same(&self.active, attempt.id);
            return CancelOutcome::CancelledBeforeRelease;
        }
        // Wait for the claimed/releasing task to finalize under the serialized
        // release gate so we return the exact authoritative outcome.
        loop {
            if let DesktopUiState::Closed { reason } = *state_rx.borrow() {
                return match reason {
                    DesktopCloseReason::Cancelled => CancelOutcome::CancelledBeforeRelease,
                    DesktopCloseReason::UncertainDelivery => CancelOutcome::UncertainDelivery,
                    other => CancelOutcome::AlreadyClosed(other),
                };
            }
            if state_rx.changed().await.is_err() {
                return CancelOutcome::CancelledBeforeRelease;
            }
        }
    }

    /// Checks whether a live, unclaimed interactive attempt currently offers
    /// `relay` without claiming or spending it.
    ///
    /// Called before TLS handshake acceptance so unopened, already-claimed,
    /// disabled, or wrong-relay arrivals never trigger server PQ/hardware
    /// signing work.
    fn check_pre_handshake_admission(
        &self,
        relay: &CanonicalRelayAddress,
    ) -> Result<(), DesktopRejectReason> {
        if !self.is_enabled() {
            return Err(DesktopRejectReason::FeatureDisabled);
        }
        let guard = self
            .active
            .lock()
            .expect("interactive coordinator lock is not poisoned");
        let Some(attempt) = guard.as_ref() else {
            return Err(DesktopRejectReason::NoLiveAttempt);
        };
        {
            let release = attempt
                .release
                .lock()
                .expect("interactive release lock is not poisoned");
            match release.lifecycle {
                AttemptLifecycle::AwaitingPeer => {}
                AttemptLifecycle::Claimed | AttemptLifecycle::Releasing => {
                    return Err(DesktopRejectReason::AlreadyClaimed);
                }
                AttemptLifecycle::Closed(_) => {
                    return Err(DesktopRejectReason::NoLiveAttempt);
                }
            }
        }
        if !attempt.owner_alive.load(Ordering::Acquire) {
            return Err(DesktopRejectReason::UiClosed);
        }
        if !attempt.offered_relays.contains(relay) {
            return Err(DesktopRejectReason::RelayNotOffered);
        }
        if self
            .liveness
            .outstanding_expiry(&attempt.invite_token, Instant::now())
            .is_none()
        {
            return Err(DesktopRejectReason::InviteNotLive);
        }
        Ok(())
    }

    /// Accepts a raw carried stream over `relay`, completes the dedicated
    /// `shaman-interactive/1` fresh PQ mTLS 1.3 handshake within
    /// `network_deadline`, and runs the interactive verification state machine.
    ///
    /// Legacy, malformed, wrong-ALPN, token-bearing, self, or failed handshakes
    /// spend NOTHING. Rejects unopened, already-claimed, disabled, or
    /// wrong-relay arrivals BEFORE invoking the server's PQ signer.
    pub async fn accept_tls_stream<S>(
        &self,
        signer: &IdentitySigner,
        relay: CanonicalRelayAddress,
        stream: S,
    ) -> DesktopConnectionOutcome
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        if let Err(reason) = self.check_pre_handshake_admission(&relay) {
            return DesktopConnectionOutcome::RejectedWithoutSpending(reason);
        }
        let policy = self.pre_proof_policy(relay.clone());
        let Ok(tls) = interactive_server_config(signer, policy) else {
            return DesktopConnectionOutcome::RejectedWithoutSpending(
                DesktopRejectReason::HandshakeFailed,
            );
        };
        let acceptor = TlsAcceptor::from(tls.config);
        let sign_ctx = SignContext::inbound().with_budget(self.timings.network_deadline);
        let accepted = tokio::time::timeout(
            self.timings.network_deadline,
            crate::pq::tls::pq_tls_accept_with_context(&acceptor, stream, sign_ctx),
        )
        .await;
        match self.verify_accepted_handshake(signer, &relay, &tls.verifier, accepted) {
            Ok((channel, tls_stream)) => {
                self.handle_verified_channel(relay, channel, tls_stream)
                    .await
            }
            Err(reason) => DesktopConnectionOutcome::RejectedWithoutSpending(reason),
        }
    }

    /// Completes ONLY the TLS handshake of a pre-parsed `ClientHello`
    /// (`tokio_rustls::StartHandshake`) that offered `shaman-interactive/1`
    /// ALPN, rejecting unopened/disabled/wrong-relay arrivals BEFORE invoking
    /// the server's PQ signer and wrapping the finish step in
    /// [`crate::pq::tls::pq_tls_finish_handshake_with_context`].
    ///
    /// Callers with a bounded serving handshake pool should call this while
    /// holding a handshake slot, release the slot on `Ok`, and run
    /// [`Self::handle_verified_channel`] on a separate task so a 2-minute
    /// interactive exchange never ties up a TLS handshake slot.
    pub async fn complete_lazy_handshake<S>(
        &self,
        signer: &IdentitySigner,
        relay: &CanonicalRelayAddress,
        start: tokio_rustls::StartHandshake<S>,
        handshake_budget: Duration,
    ) -> Result<(InteractiveServerChannel, tokio_rustls::server::TlsStream<S>), DesktopRejectReason>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        self.check_pre_handshake_admission(relay)?;
        let budget = self.timings.network_deadline.min(handshake_budget);
        if budget.is_zero() {
            return Err(DesktopRejectReason::HandshakeFailed);
        }
        let policy = self.pre_proof_policy(relay.clone());
        let tls = interactive_server_config(signer, policy)
            .map_err(|_| DesktopRejectReason::HandshakeFailed)?;
        let sign_ctx = SignContext::inbound().with_budget(budget);
        let accepted = tokio::time::timeout(
            budget,
            crate::pq::tls::pq_tls_finish_handshake_with_context(start, tls.config, sign_ctx),
        )
        .await;
        self.verify_accepted_handshake(signer, relay, &tls.verifier, accepted)
    }

    /// Completes a pre-parsed TLS `ClientHello` (`tokio_rustls::StartHandshake`)
    /// that offered `shaman-interactive/1` ALPN onto the isolated interactive
    /// verification channel, rejecting unopened/disabled/wrong-relay arrivals
    /// BEFORE invoking the server's PQ signer.
    pub async fn accept_lazy_handshake<S>(
        &self,
        signer: &IdentitySigner,
        relay: CanonicalRelayAddress,
        start: tokio_rustls::StartHandshake<S>,
    ) -> DesktopConnectionOutcome
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        match self
            .complete_lazy_handshake(signer, &relay, start, self.timings.network_deadline)
            .await
        {
            Ok((channel, tls_stream)) => {
                self.handle_verified_channel(relay, channel, tls_stream)
                    .await
            }
            Err(reason) => DesktopConnectionOutcome::RejectedWithoutSpending(reason),
        }
    }

    fn verify_accepted_handshake<S>(
        &self,
        signer: &IdentitySigner,
        relay: &CanonicalRelayAddress,
        verifier: &super::channel::InteractiveClientVerifier,
        accepted: Result<
            std::io::Result<tokio_rustls::server::TlsStream<S>>,
            tokio::time::error::Elapsed,
        >,
    ) -> Result<(InteractiveServerChannel, tokio_rustls::server::TlsStream<S>), DesktopRejectReason>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let Ok(Ok(tls_stream)) = accepted else {
            let reason = match verifier.last_failure() {
                Some(InteractiveAuthFailure::SelfPairingNotAllowed) => {
                    DesktopRejectReason::SelfPairingNotAllowed
                }
                Some(InteractiveAuthFailure::FeatureDisabled) => {
                    DesktopRejectReason::FeatureDisabled
                }
                Some(InteractiveAuthFailure::NoLiveAttempt) => {
                    match self.check_pre_handshake_admission(relay) {
                        Err(specific) => specific,
                        Ok(()) => DesktopRejectReason::NoLiveAttempt,
                    }
                }
                _ => DesktopRejectReason::HandshakeFailed,
            };
            return Err(reason);
        };
        let channel = match InteractiveServerChannel::from_server_connection(
            tls_stream.get_ref().1,
            signer.fingerprint(),
        ) {
            Ok(channel) => channel,
            Err(InteractiveChannelError::SelfPairingNotAllowed) => {
                return Err(DesktopRejectReason::SelfPairingNotAllowed);
            }
            Err(_) => {
                return Err(DesktopRejectReason::HandshakeFailed);
            }
        };
        Ok((channel, tls_stream))
    }

    /// Runs the `D` state machine on an already-verified
    /// [`InteractiveServerChannel`] and stream.
    ///
    /// Atomically claims the single open attempt across all offered relays
    /// immediately before Frame 1, rechecking local setting, invite liveness,
    /// relay offer, and owning UI liveness.
    pub async fn handle_verified_channel<S>(
        &self,
        relay: CanonicalRelayAddress,
        channel: InteractiveServerChannel,
        mut stream: S,
    ) -> DesktopConnectionOutcome
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        if channel.laptop_pin() == self.server_pin {
            drop(stream);
            return DesktopConnectionOutcome::RejectedWithoutSpending(
                DesktopRejectReason::SelfPairingNotAllowed,
            );
        }

        // Atomic claim across all offered relays immediately before commitment!
        let (attempt, deadline) = match self.try_claim_attempt(&relay) {
            Ok(claimed) => claimed,
            Err(reason) => {
                drop(stream);
                return DesktopConnectionOutcome::RejectedWithoutSpending(reason);
            }
        };

        // Cancellation-safety guard: if this future is dropped before normal
        // completion, finalize the claimed attempt and clear `self.active` so
        // `cancel()` and future `open_attempt()` calls never wedge.
        let claim_guard = ClaimedAttemptGuard::new(&self.active, attempt.clone());

        // From this point on, the attempt is atomically claimed: ANY disconnect
        // or error consumes it. Always clear display and wipe secrets on exit.
        let reason = self
            .run_claimed_desktop_exchange(&attempt, &relay, &channel, deadline, &mut stream)
            .await;

        claim_guard.finish(reason);
        if reason == DesktopCloseReason::Delivered {
            let _ = stream.shutdown().await;
        } else {
            // Drop without calling `shutdown()` so `tokio_rustls::TlsStream`
            // cannot flush any buffered Frame 4 ciphertext onto the wire after
            // an abort or release failure.
            drop(stream);
        }
        DesktopConnectionOutcome::AttemptConcluded(reason)
    }

    fn try_claim_attempt(
        &self,
        relay: &CanonicalRelayAddress,
    ) -> Result<(Arc<ActiveDesktopAttempt>, Instant), DesktopRejectReason> {
        if !self.is_enabled() {
            return Err(DesktopRejectReason::FeatureDisabled);
        }
        let guard = self
            .active
            .lock()
            .expect("interactive coordinator lock is not poisoned");
        let Some(attempt) = guard.as_ref() else {
            return Err(DesktopRejectReason::NoLiveAttempt);
        };
        if !attempt.owner_alive.load(Ordering::Acquire) {
            return Err(DesktopRejectReason::UiClosed);
        }
        if !attempt.offered_relays.contains(relay) {
            return Err(DesktopRejectReason::RelayNotOffered);
        }

        let now = Instant::now();
        let Some(current_expiry) = self.liveness.outstanding_expiry(&attempt.invite_token, now)
        else {
            return Err(DesktopRejectReason::InviteNotLive);
        };

        // Atomic check-and-transition AwaitingPeer -> Claimed under release lock.
        {
            let mut release = attempt
                .release
                .lock()
                .expect("interactive release lock is not poisoned");
            match release.lifecycle {
                AttemptLifecycle::AwaitingPeer => {
                    if !self.is_enabled() {
                        return Err(DesktopRejectReason::FeatureDisabled);
                    }
                    if !attempt.owner_alive.load(Ordering::Acquire) {
                        return Err(DesktopRejectReason::UiClosed);
                    }
                    release.lifecycle = AttemptLifecycle::Claimed;
                }
                AttemptLifecycle::Claimed | AttemptLifecycle::Releasing => {
                    return Err(DesktopRejectReason::AlreadyClaimed);
                }
                AttemptLifecycle::Closed(_) => {
                    return Err(DesktopRejectReason::NoLiveAttempt);
                }
            }
        }

        let deadline = (now + self.timings.verification_timeout).min(current_expiry);
        let _ = attempt.state_tx.send(DesktopUiState::Handshaking {
            role: InteractiveRole::DesktopServer,
            selected_relay: relay.clone(),
            deadline,
        });

        Ok((attempt.clone(), deadline))
    }

    async fn run_claimed_desktop_exchange<S>(
        &self,
        attempt: &Arc<ActiveDesktopAttempt>,
        relay: &CanonicalRelayAddress,
        channel: &InteractiveServerChannel,
        deadline: Instant,
        stream: &mut S,
    ) -> DesktopCloseReason
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut gate = self.gate.clone();
        let mut liveness_rx = self.liveness.subscribe();

        // Helper closure checking immediate abort conditions before each step.
        if let Some(reason) = self.check_desktop_live(attempt, deadline) {
            return reason;
        }

        // Draw X (10B) and salt (32B) from OS CSPRNG.
        let mut x = WipedArray::new([0_u8; SHARE_LEN]);
        let mut salt = WipedArray::new([0_u8; SALT_LEN]);
        if self.rng.fill_x(x.as_mut_bytes()).is_err()
            || self.rng.fill_salt(salt.as_mut_bytes()).is_err()
        {
            return DesktopCloseReason::RngFailed;
        }

        let laptop_pin = channel.laptop_pin();
        let m = build_transcript_m(&TranscriptInputs {
            binding: channel.binding(),
            desktop_pin: &self.server_pin,
            laptop_pin: &laptop_pin,
            relay,
        });
        let commitment = compute_commitment(m.as_slice(), x.as_bytes(), salt.as_bytes());

        // Frame 1 (D -> L): 0x01 || C (bounded by separate network deadline & abort).
        let step_deadline = (Instant::now() + self.timings.network_deadline).min(deadline);
        match run_until_desktop_abort(
            self,
            attempt,
            &mut gate,
            &mut liveness_rx,
            step_deadline,
            deadline,
            write_commitment_frame(stream, &commitment),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return DesktopCloseReason::Disconnected,
            Err(reason) => return reason,
        }

        // Frame 2 (L -> D): 0x02 || Y (bounded by separate network deadline & abort).
        let step_deadline = (Instant::now() + self.timings.network_deadline).min(deadline);
        let y = match run_until_desktop_abort(
            self,
            attempt,
            &mut gate,
            &mut liveness_rx,
            step_deadline,
            deadline,
            read_response_frame(stream),
        )
        .await
        {
            Ok(Ok(y)) => y,
            Ok(Err(WireError::Io(_))) => return DesktopCloseReason::Disconnected,
            Ok(Err(_)) => return DesktopCloseReason::ProtocolError,
            Err(reason) => return reason,
        };

        // Frame 3 (D -> L): 0x03 || X || salt.
        let step_deadline = (Instant::now() + self.timings.network_deadline).min(deadline);
        match run_until_desktop_abort(
            self,
            attempt,
            &mut gate,
            &mut liveness_rx,
            step_deadline,
            deadline,
            write_opening_frame(stream, x.as_bytes(), salt.as_bytes()),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return DesktopCloseReason::Disconnected,
            Err(reason) => return reason,
        }

        // Derive both directional codes; reveal ONLY d_to_l to D's owning UI!
        let codes = derive_directional_codes(x.as_bytes(), y.as_bytes());
        drop(x);
        drop(y);
        drop(salt);
        drop(m);

        if let Some(reason) = self.check_desktop_live(attempt, deadline) {
            return reason;
        }

        // Install `code_tx` only when entering `ShowingFirstCode` so submissions
        // during `AwaitingPeer` and `Handshaking` return `NotAwaitingCode`.
        let (code_tx, mut code_rx) = mpsc::channel(4);
        *attempt
            .code_tx
            .lock()
            .expect("interactive code channel lock is not poisoned") = Some(code_tx);

        let _ = attempt.state_tx.send(DesktopUiState::ShowingFirstCode {
            role: InteractiveRole::DesktopServer,
            selected_relay: relay.clone(),
            d_to_l_code: codes.d_to_l.grouped(),
            deadline,
        });

        // Await owner's L -> D entry while monitoring stream (any byte from L is
        // unexpected / bogus success!), deadline, cancel, UI drop, setting
        // disable, and invite invalidation.
        let mut peer_probe = [0_u8; 1];
        let deadline_sleep = tokio::time::sleep_until(deadline);
        tokio::pin!(deadline_sleep);

        let reply_tx = loop {
            let abort_wait = attempt.abort_notify.notified();
            tokio::pin!(abort_wait);
            abort_wait.as_mut().enable();
            if let Some(reason) = self.check_desktop_live(attempt, deadline) {
                return reason;
            }

            tokio::select! {
                biased;
                () = &mut abort_wait => {
                    return attempt
                        .current_abort()
                        .unwrap_or(DesktopCloseReason::Cancelled);
                }
                changed = gate.changed() => {
                    if changed.is_err() || !*gate.borrow() {
                        return DesktopCloseReason::FeatureDisabled;
                    }
                }
                changed = liveness_rx.changed() => {
                    if changed.is_err() || self.liveness.outstanding_expiry(&attempt.invite_token, Instant::now()).is_none() {
                        return DesktopCloseReason::InviteInvalidated;
                    }
                }
                () = &mut deadline_sleep => {
                    return DesktopCloseReason::TimedOut;
                }
                read_res = stream.read(&mut peer_probe) => {
                    // L MUST NOT send any further bytes after Frame 2!
                    // 0 bytes = peer disconnected; >0 bytes = bogus success / unexpected frame!
                    return match read_res {
                        Ok(0) | Err(_) => DesktopCloseReason::Disconnected,
                        Ok(_) => DesktopCloseReason::ProtocolError,
                    };
                }
                maybe_sub = code_rx.recv() => {
                    let Some(sub) = maybe_sub else {
                        return DesktopCloseReason::Cancelled;
                    };
                    // Constant-time comparison on complete L -> D entry!
                    if !codes.l_to_d.ct_eq(&sub.code) {
                        let _ = sub.reply.send(Err(CodeSubmissionError::WrongCode));
                        return DesktopCloseReason::WrongCode;
                    }
                    break sub.reply;
                }
            }
        };

        // Stop accepting code submissions as soon as we leave `ShowingFirstCode`
        // (entering `Releasing`), so concurrent/late calls return `NotAwaitingCode`.
        *attempt
            .code_tx
            .lock()
            .expect("interactive code channel lock is not poisoned") = None;
        drop(code_rx);

        // ---- Serialized Release (Frame 4: 0x04 || F(invite)) ----
        // Encode Frame 4 ONLY after D's local code check passed!
        let Ok(frame4) = encode_invite_frame(attempt.invite_text.as_str()) else {
            let _ = reply_tx.send(Err(CodeSubmissionError::Closed(CloseNotice::ProtocolError)));
            return DesktopCloseReason::ProtocolError;
        };

        // Atomically verify liveness & enter Releasing under the serialized
        // release mutex (serialized against cancel, UI drop, disable, and
        // invite invalidation).
        let may_have_left = {
            let mut release = attempt
                .release
                .lock()
                .expect("interactive release lock is not poisoned");
            if let Some(abort_reason) = release.abort_reason {
                let _ = reply_tx.send(Err(CodeSubmissionError::Closed(abort_reason.to_notice())));
                return abort_reason;
            }
            if !attempt.owner_alive.load(Ordering::Acquire) {
                release.abort_reason = Some(DesktopCloseReason::UiClosed);
                let _ = reply_tx.send(Err(CodeSubmissionError::Closed(CloseNotice::UiClosed)));
                return DesktopCloseReason::UiClosed;
            }
            if !*gate.borrow() {
                release.abort_reason = Some(DesktopCloseReason::FeatureDisabled);
                let _ = reply_tx.send(Err(CodeSubmissionError::Closed(
                    CloseNotice::FeatureDisabled,
                )));
                return DesktopCloseReason::FeatureDisabled;
            }
            let now = Instant::now();
            if now >= deadline {
                release.abort_reason = Some(DesktopCloseReason::TimedOut);
                let _ = reply_tx.send(Err(CodeSubmissionError::Closed(CloseNotice::TimedOut)));
                return DesktopCloseReason::TimedOut;
            }
            if self
                .liveness
                .outstanding_expiry(&attempt.invite_token, now)
                .is_none()
            {
                release.abort_reason = Some(DesktopCloseReason::InviteInvalidated);
                let _ = reply_tx.send(Err(CodeSubmissionError::Closed(
                    CloseNotice::InviteInvalidated,
                )));
                return DesktopCloseReason::InviteInvalidated;
            }
            release.lifecycle = AttemptLifecycle::Releasing;
            release.may_have_left.clone()
        };

        // Write Frame 4 under network deadline while racing with abort signals!
        let write_deadline = (Instant::now() + self.timings.network_deadline).min(deadline);
        let write_result = run_until_desktop_abort(
            self,
            attempt,
            &mut gate,
            &mut liveness_rx,
            write_deadline,
            deadline,
            write_invite_frame_tracked(stream, &frame4, &may_have_left),
        )
        .await;

        match write_result {
            Ok(WriteInviteOutcome::Complete) => {
                // Check if an abort raced right as the write completed.
                let raced_abort = attempt
                    .release
                    .lock()
                    .expect("interactive release lock is not poisoned")
                    .abort_reason;
                if raced_abort.is_some() {
                    let _ = reply_tx.send(Ok(DesktopSubmitOutcome::UncertainDelivery));
                    DesktopCloseReason::UncertainDelivery
                } else {
                    let _ = reply_tx.send(Ok(DesktopSubmitOutcome::Delivered));
                    DesktopCloseReason::Delivered
                }
            }
            Ok(WriteInviteOutcome::FailedAfterBytesMayHaveLeft(_)) => {
                let _ = reply_tx.send(Ok(DesktopSubmitOutcome::UncertainDelivery));
                DesktopCloseReason::UncertainDelivery
            }
            Err(abort_reason) => {
                if may_have_left.load(Ordering::Acquire) {
                    let _ = reply_tx.send(Ok(DesktopSubmitOutcome::UncertainDelivery));
                    DesktopCloseReason::UncertainDelivery
                } else {
                    let _ =
                        reply_tx.send(Err(CodeSubmissionError::Closed(abort_reason.to_notice())));
                    abort_reason
                }
            }
        }
    }

    fn check_desktop_live(
        &self,
        attempt: &ActiveDesktopAttempt,
        deadline: Instant,
    ) -> Option<DesktopCloseReason> {
        if let Some(reason) = attempt.current_abort() {
            return Some(reason);
        }
        if !attempt.owner_alive.load(Ordering::Acquire) {
            return Some(DesktopCloseReason::UiClosed);
        }
        if !*self.gate.borrow() {
            return Some(DesktopCloseReason::FeatureDisabled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Some(DesktopCloseReason::TimedOut);
        }
        if self
            .liveness
            .outstanding_expiry(&attempt.invite_token, now)
            .is_none()
        {
            return Some(DesktopCloseReason::InviteInvalidated);
        }
        None
    }
}

async fn run_until_desktop_abort<F, T>(
    coordinator: &DesktopInteractiveCoordinator,
    attempt: &ActiveDesktopAttempt,
    gate: &mut watch::Receiver<bool>,
    liveness_rx: &mut watch::Receiver<u64>,
    step_deadline: Instant,
    overall_deadline: Instant,
    future: F,
) -> Result<T, DesktopCloseReason>
where
    F: std::future::Future<Output = T>,
{
    tokio::pin!(future);
    let step_sleep = tokio::time::sleep_until(step_deadline);
    tokio::pin!(step_sleep);
    loop {
        let abort_wait = attempt.abort_notify.notified();
        tokio::pin!(abort_wait);
        abort_wait.as_mut().enable();
        if let Some(reason) = coordinator.check_desktop_live(attempt, overall_deadline) {
            return Err(reason);
        }
        tokio::select! {
            biased;
            () = &mut abort_wait => {
                return Err(attempt.current_abort().unwrap_or(DesktopCloseReason::Cancelled));
            }
            changed = gate.changed() => {
                if changed.is_err() || !*gate.borrow() {
                    return Err(DesktopCloseReason::FeatureDisabled);
                }
            }
            changed = liveness_rx.changed() => {
                if changed.is_err() || coordinator.liveness.outstanding_expiry(&attempt.invite_token, Instant::now()).is_none() {
                    return Err(DesktopCloseReason::InviteInvalidated);
                }
            }
            () = &mut step_sleep => {
                return Err(DesktopCloseReason::TimedOut);
            }
            output = &mut future => {
                return Ok(output);
            }
        }
    }
}

fn clear_slot_if_same(slot: &StdMutex<Option<Arc<ActiveDesktopAttempt>>>, id: u64) {
    let mut guard = slot
        .lock()
        .expect("interactive coordinator lock is not poisoned");
    if guard.as_ref().is_some_and(|current| current.id == id) {
        *guard = None;
    }
}

struct ClaimedAttemptGuard<'a> {
    active: &'a StdMutex<Option<Arc<ActiveDesktopAttempt>>>,
    attempt: Option<Arc<ActiveDesktopAttempt>>,
}

impl<'a> ClaimedAttemptGuard<'a> {
    fn new(
        active: &'a StdMutex<Option<Arc<ActiveDesktopAttempt>>>,
        attempt: Arc<ActiveDesktopAttempt>,
    ) -> Self {
        Self {
            active,
            attempt: Some(attempt),
        }
    }

    fn finish(mut self, reason: DesktopCloseReason) {
        if let Some(attempt) = self.attempt.take() {
            attempt.finish(reason);
            clear_slot_if_same(self.active, attempt.id);
        }
    }
}

impl Drop for ClaimedAttemptGuard<'_> {
    fn drop(&mut self) {
        if let Some(attempt) = self.attempt.take() {
            let reason = {
                let release = attempt
                    .release
                    .lock()
                    .expect("interactive release lock is not poisoned");
                if matches!(release.lifecycle, AttemptLifecycle::Releasing)
                    && release.may_have_left.load(Ordering::Acquire)
                {
                    DesktopCloseReason::UncertainDelivery
                } else {
                    release
                        .abort_reason
                        .unwrap_or(DesktopCloseReason::Disconnected)
                }
            };
            attempt.finish(reason);
            clear_slot_if_same(self.active, attempt.id);
        }
    }
}

struct CoordinatorPreProofPolicy {
    coordinator: DesktopInteractiveCoordinator,
    relay: CanonicalRelayAddress,
}

impl fmt::Debug for CoordinatorPreProofPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoordinatorPreProofPolicy")
            .field("relay", &self.relay)
            .finish()
    }
}

impl InteractivePreProofPolicy for CoordinatorPreProofPolicy {
    fn check_admission(&self, _client_identity: &CanonicalIdentity) -> InteractiveAdmission {
        if !self.coordinator.is_enabled() {
            return InteractiveAdmission::FeatureDisabled;
        }
        let guard = self
            .coordinator
            .active
            .lock()
            .expect("interactive coordinator lock is not poisoned");
        let Some(attempt) = guard.as_ref() else {
            return InteractiveAdmission::NoLiveAttempt;
        };
        if !attempt.is_unclaimed_and_live() {
            return InteractiveAdmission::NoLiveAttempt;
        }
        if !attempt.offered_relays.contains(&self.relay) {
            return InteractiveAdmission::NoLiveAttempt;
        }
        if self
            .coordinator
            .liveness
            .outstanding_expiry(&attempt.invite_token, Instant::now())
            .is_none()
        {
            return InteractiveAdmission::NoLiveAttempt;
        }
        InteractiveAdmission::Admit
    }
}

/// Exclusive handle owned by the UI session that opened an interactive attempt
/// on `D`.
///
/// Dropping this handle signals UI closure and immediately terminates the
/// attempt (clearing displays and wiping secrets).
pub struct DesktopAttemptHandle {
    attempt_id: u64,
    owner: UiOwnerId,
    coordinator: DesktopInteractiveCoordinator,
    attempt: Arc<ActiveDesktopAttempt>,
    owner_alive: Arc<AtomicBool>,
    state_rx: watch::Receiver<DesktopUiState>,
}

impl DesktopAttemptHandle {
    pub const fn owner_id(&self) -> UiOwnerId {
        self.owner
    }

    pub fn state(&self) -> DesktopUiState {
        self.state_rx.borrow().clone()
    }

    pub fn subscribe_state(&self) -> watch::Receiver<DesktopUiState> {
        self.state_rx.clone()
    }

    /// Submits the user's `L -> D` entry as the owning UI.
    pub async fn submit_code(
        &self,
        raw_input: &str,
    ) -> Result<DesktopSubmitOutcome, CodeSubmissionError> {
        self.coordinator.submit_code_as(self.owner, raw_input).await
    }

    /// Cancels this attempt as the owning UI, serialized against release.
    pub async fn cancel(&self) -> CancelOutcome {
        self.coordinator.cancel_attempt_inner(&self.attempt).await
    }
}

impl fmt::Debug for DesktopAttemptHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopAttemptHandle")
            .field("attempt_id", &self.attempt_id)
            .field("owner", &self.owner)
            .field("state", &*self.state_rx.borrow())
            .finish()
    }
}

impl Drop for DesktopAttemptHandle {
    fn drop(&mut self) {
        self.owner_alive.store(false, Ordering::Release);
        if self.attempt.request_abort(DesktopCloseReason::UiClosed) {
            clear_slot_if_same(&self.coordinator.active, self.attempt_id);
        }
    }
}

// ============================================================================
// Laptop (L) interactive client state machine
// ============================================================================

/// Error returned before an interactive exchange starts on `L`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaptopStartError {
    FeatureDisabled,
    SelfPairingNotAllowed,
    TlsConfigFailed,
}

impl fmt::Display for LaptopStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FeatureDisabled => {
                "interactive pairing is turned off in Experimental settings on this server"
            }
            Self::SelfPairingNotAllowed => "a server cannot interactively pair with itself",
            Self::TlsConfigFailed => "failed to configure interactive TLS client",
        })
    }
}

impl std::error::Error for LaptopStartError {}

/// Terminal reason an interactive exchange on `L` closed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaptopCloseReason {
    /// Verified Invite delivered once; ready for ordinary preview, user
    /// confirmation, and fresh enrolment (delivery alone grants nothing).
    Delivered,
    Cancelled,
    UiClosed,
    FeatureDisabled,
    SelfPairingNotAllowed,
    HandshakeFailed,
    TimedOut,
    CommitmentMismatch,
    WrongCode,
    /// Received unexpected/early/oversized/malformed frame (including any frame
    /// arriving before `L`'s local `D -> L` check).
    ProtocolError,
    /// Delivered Invite failed canonical v2 decode, serving pin binding, or
    /// selected relay membership check.
    InvalidDeliveredInvite,
    Disconnected,
    RngFailed,
}

impl LaptopCloseReason {
    fn to_notice(self) -> CloseNotice {
        match self {
            Self::Delivered => CloseNotice::Delivered,
            Self::Cancelled => CloseNotice::Cancelled,
            Self::UiClosed => CloseNotice::UiClosed,
            Self::FeatureDisabled => CloseNotice::FeatureDisabled,
            Self::TimedOut => CloseNotice::TimedOut,
            Self::Disconnected => CloseNotice::Disconnected,
            Self::SelfPairingNotAllowed
            | Self::HandshakeFailed
            | Self::CommitmentMismatch
            | Self::WrongCode
            | Self::ProtocolError
            | Self::InvalidDeliveredInvite
            | Self::RngFailed => CloseNotice::ProtocolError,
        }
    }
}

/// UI-visible state exposed ONLY to `L`'s owning screen.
///
/// Hides BOTH codes in [`Self::AwaitingFirstCode`], reveals ONLY `l_to_d_code`
/// in [`Self::ShowingSecondCode`] after `L`'s local check succeeds, redacts
/// secrets in `Debug`, and clears the display on [`Self::Closed`].
#[derive(Clone, Eq, PartialEq)]
pub enum LaptopUiState {
    Handshaking {
        role: InteractiveRole,
        selected_relay: CanonicalRelayAddress,
    },
    AwaitingFirstCode {
        role: InteractiveRole,
        selected_relay: CanonicalRelayAddress,
        deadline: Instant,
    },
    ShowingSecondCode {
        role: InteractiveRole,
        selected_relay: CanonicalRelayAddress,
        l_to_d_code: WipedString,
        deadline: Instant,
    },
    Closed {
        reason: LaptopCloseReason,
    },
}

impl fmt::Debug for LaptopUiState {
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
                deadline,
            } => f
                .debug_struct("AwaitingFirstCode")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("deadline", deadline)
                .finish(),
            Self::ShowingSecondCode {
                role,
                selected_relay,
                l_to_d_code,
                deadline,
            } => f
                .debug_struct("ShowingSecondCode")
                .field("role", role)
                .field("selected_relay", selected_relay)
                .field("l_to_d_code", l_to_d_code)
                .field("deadline", deadline)
                .finish(),
            Self::Closed { reason } => f.debug_struct("Closed").field("reason", reason).finish(),
        }
    }
}

/// A validated v2 Invite delivered once to `L` after `L`'s local `D -> L` check
/// and serving-pin + selected-relay verification.
///
/// Delivery alone neither spends the Invite nor enrols `L`; callers MUST show
/// the ordinary preview, obtain explicit user confirmation, and redeem over
/// fresh authenticated enrolment connections.
#[derive(Clone)]
pub struct DeliveredInvite {
    pub invite: InviteV2,
    pub raw_text: WipedString,
    pub preview: InvitePreview,
    pub serving_identity: CanonicalIdentity,
    pub selected_relay: CanonicalRelayAddress,
}

impl fmt::Debug for DeliveredInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeliveredInvite")
            .field("invite", &self.invite)
            .field("raw_text", &self.raw_text)
            .field("preview", &self.preview)
            .field("serving_identity", &self.serving_identity)
            .field("selected_relay", &self.selected_relay)
            .finish()
    }
}

/// Outcome of submitting the `D -> L` code on `L`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaptopSubmitOutcome {
    /// Local `D -> L` check matched; `L` has revealed `L -> D` on its screen
    /// and is now waiting for Frame 4 from `D`.
    VerifiedRevealSecondCode,
}

struct LaptopCodeSubmission {
    code: VerificationCode,
    reply: oneshot::Sender<Result<LaptopSubmitOutcome, CodeSubmissionError>>,
}

struct LaptopSharedControl {
    owner: UiOwnerId,
    owner_alive: Arc<AtomicBool>,
    state_tx: watch::Sender<LaptopUiState>,
    abort_notify: Arc<Notify>,
    abort_reason: StdMutex<Option<LaptopCloseReason>>,
    code_tx: StdMutex<Option<mpsc::Sender<LaptopCodeSubmission>>>,
}

impl LaptopSharedControl {
    fn request_abort(&self, reason: LaptopCloseReason) {
        {
            let mut slot = self
                .abort_reason
                .lock()
                .expect("laptop abort lock is not poisoned");
            if slot.is_none() {
                *slot = Some(reason);
            }
        }
        self.abort_notify.notify_waiters();
    }

    fn current_abort(&self) -> Option<LaptopCloseReason> {
        *self
            .abort_reason
            .lock()
            .expect("laptop abort lock is not poisoned")
    }
}

/// Exclusive handle owned by the UI session running an interactive attempt on `L`.
///
/// Dropping this handle signals UI closure and immediately terminates the
/// exchange, wiping secrets and clearing displays.
pub struct LaptopAttemptHandle {
    control: Arc<LaptopSharedControl>,
    state_rx: watch::Receiver<LaptopUiState>,
}

impl LaptopAttemptHandle {
    pub fn owner_id(&self) -> UiOwnerId {
        self.control.owner
    }

    pub fn state(&self) -> LaptopUiState {
        self.state_rx.borrow().clone()
    }

    pub fn subscribe_state(&self) -> watch::Receiver<LaptopUiState> {
        self.state_rx.clone()
    }

    /// Submits the user-typed `D -> L` code on behalf of `owner`.
    pub async fn submit_code_as(
        &self,
        owner: UiOwnerId,
        raw_input: &str,
    ) -> Result<LaptopSubmitOutcome, CodeSubmissionError> {
        if owner != self.control.owner {
            return Err(CodeSubmissionError::NotAttemptOwner);
        }
        let parsed = VerificationCode::parse(raw_input).map_err(CodeSubmissionError::Malformed)?;
        let tx = self
            .control
            .code_tx
            .lock()
            .expect("laptop code tx lock is not poisoned")
            .clone();
        let Some(tx) = tx else {
            return match self.state() {
                LaptopUiState::Closed { reason } => {
                    Err(CodeSubmissionError::Closed(reason.to_notice()))
                }
                _ => Err(CodeSubmissionError::NotAwaitingCode),
            };
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        if tx
            .send(LaptopCodeSubmission {
                code: parsed,
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            return match self.state() {
                LaptopUiState::Closed { reason } => {
                    Err(CodeSubmissionError::Closed(reason.to_notice()))
                }
                _ => Err(CodeSubmissionError::NotAwaitingCode),
            };
        }
        match reply_rx.await {
            Ok(outcome) => outcome,
            Err(_) => match self.state() {
                LaptopUiState::Closed { reason } => {
                    Err(CodeSubmissionError::Closed(reason.to_notice()))
                }
                _ => Err(CodeSubmissionError::NotAwaitingCode),
            },
        }
    }

    /// Submits the user-typed `D -> L` code as the owning UI.
    pub async fn submit_code(
        &self,
        raw_input: &str,
    ) -> Result<LaptopSubmitOutcome, CodeSubmissionError> {
        self.submit_code_as(self.control.owner, raw_input).await
    }

    /// Cancels this exchange on behalf of `owner`.
    pub fn cancel_as(&self, owner: UiOwnerId) -> Result<(), CodeSubmissionError> {
        if owner != self.control.owner {
            return Err(CodeSubmissionError::NotAttemptOwner);
        }
        self.control.request_abort(LaptopCloseReason::Cancelled);
        Ok(())
    }

    /// Cancels this exchange as the owning UI.
    pub fn cancel(&self) {
        self.control.request_abort(LaptopCloseReason::Cancelled);
    }
}

impl fmt::Debug for LaptopAttemptHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaptopAttemptHandle")
            .field("owner", &self.control.owner)
            .field("state", &*self.state_rx.borrow())
            .finish()
    }
}

impl Drop for LaptopAttemptHandle {
    fn drop(&mut self) {
        self.control.owner_alive.store(false, Ordering::Release);
        self.control.request_abort(LaptopCloseReason::UiClosed);
    }
}

/// Configuration for initiating one locked interactive verification exchange on `L`.
#[derive(Clone)]
pub struct LaptopInteractiveSpec {
    pub owner: UiOwnerId,
    pub expected_serving_pin: Fingerprint,
    pub selected_relay: CanonicalRelayAddress,
    pub gate: watch::Receiver<bool>,
    pub timings: InteractiveTimings,
    pub rng: Arc<dyn InteractiveRng>,
    /// Whether `expected_serving_pin` is already an enrolled Peer on `L`, used
    /// solely to populate `InvitePreview.reaches_here`.
    pub reaches_here: bool,
}

impl fmt::Debug for LaptopInteractiveSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaptopInteractiveSpec")
            .field("owner", &self.owner)
            .field("expected_serving_pin", &self.expected_serving_pin)
            .field("selected_relay", &self.selected_relay)
            .field("interactive_pairing_enabled", &*self.gate.borrow())
            .field("timings", &self.timings)
            .finish()
    }
}

/// Drives the locked single-connection `L` protocol task paired with a
/// [`LaptopAttemptHandle`].
pub struct LaptopInteractiveRunner {
    spec: LaptopInteractiveSpec,
    control: Arc<LaptopSharedControl>,
}

impl fmt::Debug for LaptopInteractiveRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaptopInteractiveRunner")
            .field("spec", &self.spec)
            .finish()
    }
}

/// Creates a paired (`LaptopAttemptHandle`, `LaptopInteractiveRunner`) after
/// checking `L`'s local `interactive_pairing` gate and rejecting self-pairing.
pub fn prepare_laptop_attempt(
    laptop_pin: Fingerprint,
    spec: LaptopInteractiveSpec,
) -> Result<(LaptopAttemptHandle, LaptopInteractiveRunner), LaptopStartError> {
    if !*spec.gate.borrow() {
        return Err(LaptopStartError::FeatureDisabled);
    }
    if spec.expected_serving_pin == laptop_pin {
        return Err(LaptopStartError::SelfPairingNotAllowed);
    }
    let (state_tx, state_rx) = watch::channel(LaptopUiState::Handshaking {
        role: InteractiveRole::LaptopClient,
        selected_relay: spec.selected_relay.clone(),
    });
    let control = Arc::new(LaptopSharedControl {
        owner: spec.owner,
        owner_alive: Arc::new(AtomicBool::new(true)),
        state_tx,
        abort_notify: Arc::new(Notify::new()),
        abort_reason: StdMutex::new(None),
        code_tx: StdMutex::new(None),
    });
    let handle = LaptopAttemptHandle {
        control: control.clone(),
        state_rx,
    };
    let runner = LaptopInteractiveRunner { spec, control };
    Ok((handle, runner))
}

impl LaptopInteractiveRunner {
    /// Dials ONE locked carried stream using `dial` within `network_deadline`
    /// while racing against cancellation, UI closure, and disabling
    /// `interactive_pairing`, then runs [`Self::run_over_stream`] on that single
    /// connection with no retry or fallback.
    pub async fn run_with_dialer<F, Fut, S, E>(
        self,
        signer: &IdentitySigner,
        dial: F,
    ) -> Result<DeliveredInvite, LaptopCloseReason>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<S, E>>,
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let guard = LaptopRunnerGuard::new(self.control.clone());
        let mut gate = self.spec.gate.clone();
        let dial_deadline = Instant::now() + self.spec.timings.network_deadline;
        let stream =
            match run_until_laptop_abort(&self.control, &mut gate, dial_deadline, dial()).await {
                Ok(Ok(stream)) => stream,
                Ok(Err(_)) => return guard.finish_err(LaptopCloseReason::Disconnected),
                Err(reason) => return guard.finish_err(reason),
            };
        guard.disarm();
        self.run_over_stream(signer, stream).await
    }

    /// Performs the fresh PQ mTLS 1.3 handshake over `shaman-interactive/1` on
    /// `stream` (one locked connection, no retry or fallback) and runs the
    /// four-frame verification exchange.
    pub async fn run_over_stream<S>(
        self,
        signer: &IdentitySigner,
        stream: S,
    ) -> Result<DeliveredInvite, LaptopCloseReason>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let guard = LaptopRunnerGuard::new(self.control.clone());
        if !*self.spec.gate.borrow() {
            return guard.finish_err(LaptopCloseReason::FeatureDisabled);
        }
        let tls = match interactive_client_config(self.spec.expected_serving_pin, signer) {
            Ok(tls) => tls,
            Err(InteractiveChannelError::SelfPairingNotAllowed) => {
                return guard.finish_err(LaptopCloseReason::SelfPairingNotAllowed);
            }
            Err(_) => return guard.finish_err(LaptopCloseReason::HandshakeFailed),
        };
        let connector = TlsConnector::from(tls.config);
        let server_name = rustls::pki_types::ServerName::try_from(SERVING_IDENTITY_NAME)
            .expect("static serving identity name is valid DNS name");
        let mut gate = self.spec.gate.clone();
        let hs_deadline = Instant::now() + self.spec.timings.network_deadline;
        let connected = match run_until_laptop_abort(
            &self.control,
            &mut gate,
            hs_deadline,
            connector.connect(server_name, stream),
        )
        .await
        {
            Ok(Ok(tls_stream)) => tls_stream,
            Ok(Err(_)) => return guard.finish_err(LaptopCloseReason::HandshakeFailed),
            Err(reason) => return guard.finish_err(reason),
        };

        let channel = match InteractiveClientChannel::from_client_connection(
            connected.get_ref().1,
            self.spec.expected_serving_pin,
            signer.fingerprint(),
        ) {
            Ok(channel) => channel,
            Err(InteractiveChannelError::SelfPairingNotAllowed) => {
                return guard.finish_err(LaptopCloseReason::SelfPairingNotAllowed);
            }
            Err(_) => return guard.finish_err(LaptopCloseReason::HandshakeFailed),
        };

        guard.disarm();
        self.run_verified_channel(channel, connected).await
    }

    /// Runs the four-frame `L` state machine over an already-verified
    /// [`InteractiveClientChannel`] and stream.
    pub async fn run_verified_channel<S>(
        mut self,
        channel: InteractiveClientChannel,
        mut stream: S,
    ) -> Result<DeliveredInvite, LaptopCloseReason>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let guard = LaptopRunnerGuard::new(self.control.clone());
        let result = self.drive_verified_channel(&channel, &mut stream).await;
        match result {
            Ok(delivered) => {
                let _ = stream.shutdown().await;
                guard.finish_delivered();
                Ok(delivered)
            }
            Err(reason) => {
                drop(stream);
                guard.finish_err(reason)
            }
        }
    }

    async fn drive_verified_channel<S>(
        &mut self,
        channel: &InteractiveClientChannel,
        stream: &mut S,
    ) -> Result<DeliveredInvite, LaptopCloseReason>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut gate = self.spec.gate.clone();
        if let Some(reason) = check_laptop_live(&self.control, &gate, None) {
            return Err(reason);
        }
        let desktop_pin = channel.desktop_pin();
        let laptop_pin = channel.laptop_pin();
        if desktop_pin == laptop_pin {
            return Err(LaptopCloseReason::SelfPairingNotAllowed);
        }
        if desktop_pin != self.spec.expected_serving_pin {
            return Err(LaptopCloseReason::HandshakeFailed);
        }

        let m = build_transcript_m(&TranscriptInputs {
            binding: channel.binding(),
            desktop_pin: &desktop_pin,
            laptop_pin: &laptop_pin,
            relay: &self.spec.selected_relay,
        });

        // Frame 1 (D -> L): 0x01 || C (under separate network deadline).
        let step_deadline = Instant::now() + self.spec.timings.network_deadline;
        let commitment = match run_until_laptop_abort(
            &self.control,
            &mut gate,
            step_deadline,
            read_commitment_frame(stream),
        )
        .await
        {
            Ok(Ok(c)) => c,
            Ok(Err(WireError::Io(_))) => return Err(LaptopCloseReason::Disconnected),
            Ok(Err(_)) => return Err(LaptopCloseReason::ProtocolError),
            Err(reason) => return Err(reason),
        };

        // Draw Y (10 bytes) ONLY AFTER receiving and fixing C!
        let mut y = WipedArray::new([0_u8; SHARE_LEN]);
        if self.spec.rng.fill_y(y.as_mut_bytes()).is_err() {
            return Err(LaptopCloseReason::RngFailed);
        }

        // Frame 2 (L -> D): 0x02 || Y (under separate network deadline).
        let step_deadline = Instant::now() + self.spec.timings.network_deadline;
        match run_until_laptop_abort(
            &self.control,
            &mut gate,
            step_deadline,
            write_response_frame(stream, y.as_bytes()),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(LaptopCloseReason::Disconnected),
            Err(reason) => return Err(reason),
        }

        // Frame 3 (D -> L): 0x03 || X || salt (under separate network deadline).
        let step_deadline = Instant::now() + self.spec.timings.network_deadline;
        let (x, salt) = match run_until_laptop_abort(
            &self.control,
            &mut gate,
            step_deadline,
            read_opening_frame(stream),
        )
        .await
        {
            Ok(Ok(opening)) => opening,
            Ok(Err(WireError::Io(_))) => return Err(LaptopCloseReason::Disconnected),
            Ok(Err(_)) => return Err(LaptopCloseReason::ProtocolError),
            Err(reason) => return Err(reason),
        };

        // Verify C against L's own M BEFORE prompting!
        if !verify_commitment(&commitment, m.as_slice(), x.as_bytes(), salt.as_bytes()) {
            return Err(LaptopCloseReason::CommitmentMismatch);
        }

        let codes = derive_directional_codes(x.as_bytes(), y.as_bytes());
        drop(x);
        drop(y);
        drop(salt);
        drop(m);

        let deadline = Instant::now() + self.spec.timings.verification_timeout;
        if let Some(reason) = check_laptop_live(&self.control, &gate, Some(deadline)) {
            return Err(reason);
        }

        // Step 1 on L: install `code_tx` only now (submissions during
        // `Handshaking` return `NotAwaitingCode`) and hide BOTH codes until
        // local check succeeds!
        let (code_tx, mut code_rx) = mpsc::channel(4);
        *self
            .control
            .code_tx
            .lock()
            .expect("laptop code tx lock is not poisoned") = Some(code_tx);
        let _ = self
            .control
            .state_tx
            .send(LaptopUiState::AwaitingFirstCode {
                role: InteractiveRole::LaptopClient,
                selected_relay: self.spec.selected_relay.clone(),
                deadline,
            });

        let mut early_probe = [0_u8; 1];
        let deadline_sleep = tokio::time::sleep_until(deadline);
        tokio::pin!(deadline_sleep);

        loop {
            let abort_wait = self.control.abort_notify.notified();
            tokio::pin!(abort_wait);
            abort_wait.as_mut().enable();
            if let Some(reason) = check_laptop_live(&self.control, &gate, Some(deadline)) {
                return Err(reason);
            }
            tokio::select! {
                biased;
                () = &mut abort_wait => {
                    return Err(self.control.current_abort().unwrap_or(LaptopCloseReason::Cancelled));
                }
                changed = gate.changed() => {
                    if changed.is_err() || !*gate.borrow() {
                        return Err(LaptopCloseReason::FeatureDisabled);
                    }
                }
                () = &mut deadline_sleep => {
                    return Err(LaptopCloseReason::TimedOut);
                }
                read_res = stream.read(&mut early_probe) => {
                    // ZERO acceptance before L checks! An honest D cannot send
                    // Frame 4 (or any byte) before L reveals L -> D.
                    return Err(match read_res {
                        Ok(0) | Err(_) => LaptopCloseReason::Disconnected,
                        Ok(_) => LaptopCloseReason::ProtocolError,
                    });
                }
                maybe_sub = code_rx.recv() => {
                    let Some(sub) = maybe_sub else {
                        return Err(LaptopCloseReason::Cancelled);
                    };
                    if !codes.d_to_l.ct_eq(&sub.code) {
                        let _ = sub.reply.send(Err(CodeSubmissionError::WrongCode));
                        return Err(LaptopCloseReason::WrongCode);
                    }
                    let _ = sub.reply.send(Ok(LaptopSubmitOutcome::VerifiedRevealSecondCode));
                    break;
                }
            }
        }

        // Stop accepting further code submissions once Step 1 passed.
        *self
            .control
            .code_tx
            .lock()
            .expect("laptop code tx lock is not poisoned") = None;
        drop(code_rx);

        if let Some(reason) = check_laptop_live(&self.control, &gate, Some(deadline)) {
            return Err(reason);
        }

        // Step 2 on L: reveal ONLY l_to_d and await Frame 4 (0x04 || F(invite)).
        let _ = self
            .control
            .state_tx
            .send(LaptopUiState::ShowingSecondCode {
                role: InteractiveRole::LaptopClient,
                selected_relay: self.spec.selected_relay.clone(),
                l_to_d_code: codes.l_to_d.grouped(),
                deadline,
            });
        drop(codes);

        // Wait for the first byte of Frame 4 under the human verification
        // deadline (while the user types L -> D on D), then read the remainder
        // under the separate network deadline so stalled partial writes abort
        // promptly.
        let mut first_byte = [0_u8; 1];
        let first_tag = match run_until_laptop_abort(
            &self.control,
            &mut gate,
            deadline,
            stream.read_exact(&mut first_byte),
        )
        .await
        {
            Ok(Ok(_)) => first_byte[0],
            Ok(Err(_)) => return Err(LaptopCloseReason::Disconnected),
            Err(reason) => return Err(reason),
        };

        let frame_deadline = (Instant::now() + self.spec.timings.network_deadline).min(deadline);
        let raw_invite = match run_until_laptop_abort(
            &self.control,
            &mut gate,
            frame_deadline,
            read_invite_frame_after_tag(stream, first_tag),
        )
        .await
        {
            Ok(Ok(raw)) => raw,
            Ok(Err(WireError::Io(_))) => return Err(LaptopCloseReason::Disconnected),
            Ok(Err(_)) => return Err(LaptopCloseReason::ProtocolError),
            Err(reason) => return Err(reason),
        };

        // Final local gate / cancel / deadline recheck before accepting!
        if let Some(reason) = check_laptop_live(&self.control, &gate, Some(deadline)) {
            return Err(reason);
        }

        // Strict canonical v2 decode + serving pin match + selected relay check!
        let parsed = parse_invite_v2(raw_invite.as_str())
            .map_err(|_| LaptopCloseReason::InvalidDeliveredInvite)?;
        if parsed.serving_pin != desktop_pin {
            return Err(LaptopCloseReason::InvalidDeliveredInvite);
        }
        let carries_selected_relay = parsed.ways.iter().any(|way| {
            matches!(way, Way::Relay(address) if address == self.spec.selected_relay.as_str())
        });
        if !carries_selected_relay {
            return Err(LaptopCloseReason::InvalidDeliveredInvite);
        }

        let preview = parsed.preview(self.spec.reaches_here);
        Ok(DeliveredInvite {
            invite: parsed,
            raw_text: raw_invite,
            preview,
            serving_identity: channel.desktop_identity().clone(),
            selected_relay: self.spec.selected_relay.clone(),
        })
    }
}

struct LaptopRunnerGuard {
    control: Option<Arc<LaptopSharedControl>>,
}

impl LaptopRunnerGuard {
    fn new(control: Arc<LaptopSharedControl>) -> Self {
        Self {
            control: Some(control),
        }
    }

    fn disarm(mut self) {
        self.control = None;
    }

    fn finish_delivered(mut self) {
        if let Some(control) = self.control.take() {
            *control
                .code_tx
                .lock()
                .expect("laptop code tx lock is not poisoned") = None;
            let _ = control.state_tx.send(LaptopUiState::Closed {
                reason: LaptopCloseReason::Delivered,
            });
        }
    }

    fn finish_err<T>(mut self, reason: LaptopCloseReason) -> Result<T, LaptopCloseReason> {
        if let Some(control) = self.control.take() {
            *control
                .code_tx
                .lock()
                .expect("laptop code tx lock is not poisoned") = None;
            let _ = control.state_tx.send(LaptopUiState::Closed { reason });
        }
        Err(reason)
    }
}

impl Drop for LaptopRunnerGuard {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            *control
                .code_tx
                .lock()
                .expect("laptop code tx lock is not poisoned") = None;
            let reason = control
                .current_abort()
                .unwrap_or(LaptopCloseReason::Disconnected);
            let _ = control.state_tx.send(LaptopUiState::Closed { reason });
        }
    }
}

fn check_laptop_live(
    control: &LaptopSharedControl,
    gate: &watch::Receiver<bool>,
    deadline: Option<Instant>,
) -> Option<LaptopCloseReason> {
    if let Some(reason) = control.current_abort() {
        return Some(reason);
    }
    if !control.owner_alive.load(Ordering::Acquire) {
        return Some(LaptopCloseReason::UiClosed);
    }
    if !*gate.borrow() {
        return Some(LaptopCloseReason::FeatureDisabled);
    }
    if let Some(deadline) = deadline
        && Instant::now() >= deadline
    {
        return Some(LaptopCloseReason::TimedOut);
    }
    None
}

async fn run_until_laptop_abort<F, T>(
    control: &LaptopSharedControl,
    gate: &mut watch::Receiver<bool>,
    step_deadline: Instant,
    future: F,
) -> Result<T, LaptopCloseReason>
where
    F: std::future::Future<Output = T>,
{
    tokio::pin!(future);
    let step_sleep = tokio::time::sleep_until(step_deadline);
    tokio::pin!(step_sleep);
    loop {
        let abort_wait = control.abort_notify.notified();
        tokio::pin!(abort_wait);
        abort_wait.as_mut().enable();
        if let Some(reason) = check_laptop_live(control, gate, Some(step_deadline)) {
            return Err(reason);
        }
        tokio::select! {
            biased;
            () = &mut abort_wait => {
                return Err(control.current_abort().unwrap_or(LaptopCloseReason::Cancelled));
            }
            changed = gate.changed() => {
                if changed.is_err() || !*gate.borrow() {
                    return Err(LaptopCloseReason::FeatureDisabled);
                }
            }
            () = &mut step_sleep => {
                return Err(LaptopCloseReason::TimedOut);
            }
            output = &mut future => {
                return Ok(output);
            }
        }
    }
}
