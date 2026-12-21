//! Staged Server integration for experimental interactive pairing
//! (`shaman-interactive/1`, ADR-0118, #1143).
//!
//! Bridges [`PqServingCore`]'s v2 Invite ledger and the Server's immediate
//! `interactive_pairing` setting gate to [`DesktopInteractiveCoordinator`] and
//! [`prepare_laptop_attempt`], keeping the interactive channel completely
//! isolated from Serving application routes and enrolment until the coordinated
//! UI/cutover wiring (#1144, #1146).

#![cfg_attr(not(test), allow(dead_code))]

use std::{
    collections::BTreeSet,
    fmt,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, Weak},
};

use shaman_identity::Fingerprint;
use shaman_pairing::{
    invite_v2::InviteToken,
    pq::interactive::{
        CancelOutcome, CanonicalRelayAddress, CodeSubmissionError, DeliveredInvite,
        DesktopAttemptHandle, DesktopAttemptSpec, DesktopCloseReason, DesktopConnectionOutcome,
        DesktopInteractiveCoordinator, DesktopSubmitOutcome, DesktopUiState, InteractiveRng,
        InteractiveRole, InteractiveTimings, InviteLiveness, LaptopAttemptHandle,
        LaptopCloseReason, LaptopInteractiveRunner, LaptopInteractiveSpec, LaptopStartError,
        LaptopSubmitOutcome, LaptopUiState, OpenAttemptError, OsInteractiveRng, UiOwnerId,
        WipedString, prepare_laptop_attempt,
    },
};
use shaman_protocol::{
    InviteText,
    interactive_pairing::{
        CancelInteractiveRequest, InteractiveCodeError, InteractiveCodeSubmitError,
        InteractiveDesktopCancelAnswer, InteractiveDesktopCancelOutcome,
        InteractiveDesktopCloseReason, InteractiveDesktopState, InteractiveDesktopSubmitAnswer,
        InteractiveDesktopSubmitOutcome, InteractiveLaptopCancelAnswer,
        InteractiveLaptopCloseReason, InteractiveLaptopState, InteractiveLaptopSubmitAnswer,
        InteractiveLaptopSubmitOutcome, InteractivePairingRole, OpenInteractiveDesktopRequest,
        RedactedInteractiveCode, StartInteractiveLaptopRequest, SubmitInteractiveCodeRequest,
    },
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{oneshot, watch},
    task::JoinHandle,
    time::Instant,
};

use super::pq_enrolment::PqServingCore;

/// [`InviteLiveness`] adapter backed by [`PqServingCore`]'s v2 Invite ledger.
///
/// Any redemption (`Commit`), supersession (`issue_invite`), discard, trust
/// clear, or expiry immediately invalidates the Invite for pending interactive
/// verification exchanges.
#[derive(Clone)]
pub(crate) struct PqServingInviteLiveness {
    core: PqServingCore,
}

impl PqServingInviteLiveness {
    pub(crate) fn new(core: PqServingCore) -> Self {
        Self { core }
    }
}

impl fmt::Debug for PqServingInviteLiveness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PqServingInviteLiveness")
            .field("serving_pin", &self.core.fingerprint())
            .finish()
    }
}

impl InviteLiveness for PqServingInviteLiveness {
    fn outstanding_expiry(&self, token: &InviteToken, now: Instant) -> Option<Instant> {
        self.core.outstanding_invite_expiry(token, now)
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        self.core.subscribe_invite_changes()
    }
}

/// Staged Serving-side interactive pairing coordinator bound to a
/// [`PqServingCore`] and the local `interactive_pairing` setting gate.
#[derive(Clone)]
pub(crate) struct PqInteractiveServing {
    core: PqServingCore,
    gate: watch::Receiver<bool>,
    coordinator: DesktopInteractiveCoordinator,
}

impl PqInteractiveServing {
    pub(crate) fn new(core: PqServingCore, gate: watch::Receiver<bool>) -> Self {
        Self::with_timings_and_rng(
            core,
            gate,
            InteractiveTimings::default(),
            Arc::new(OsInteractiveRng::default()),
        )
    }

    pub(crate) fn with_timings_and_rng(
        core: PqServingCore,
        gate: watch::Receiver<bool>,
        timings: InteractiveTimings,
        rng: Arc<dyn InteractiveRng>,
    ) -> Self {
        let liveness = Arc::new(PqServingInviteLiveness::new(core.clone()));
        let coordinator = DesktopInteractiveCoordinator::with_timings_and_rng(
            core.fingerprint(),
            gate.clone(),
            liveness,
            timings,
            rng,
        );
        Self {
            core,
            gate,
            coordinator,
        }
    }

    pub(crate) fn coordinator(&self) -> &DesktopInteractiveCoordinator {
        &self.coordinator
    }

    /// Explicitly opens one UI-owned interactive pairing attempt on `D` across
    /// `offered_relays`.
    pub(crate) fn open_attempt(
        &self,
        owner: UiOwnerId,
        invite_text: WipedString,
        offered_relays: BTreeSet<CanonicalRelayAddress>,
    ) -> Result<DesktopAttemptHandle, OpenAttemptError> {
        self.coordinator.open_attempt(DesktopAttemptSpec {
            owner,
            invite_text,
            offered_relays,
        })
    }

    /// Accepts one carried stream over `relay` onto the isolated
    /// `shaman-interactive/1` verification channel.
    ///
    /// Serves NO application routes and NO enrolment; proves both identities
    /// afresh and atomically claims the open attempt immediately before Frame 1.
    pub(crate) async fn accept_interactive_stream<S>(
        &self,
        relay: CanonicalRelayAddress,
        stream: S,
    ) -> DesktopConnectionOutcome
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        self.coordinator
            .accept_tls_stream(self.core.signer(), relay, stream)
            .await
    }

    /// Prepares one locked client-side (`L`) interactive verification attempt
    /// enforcing this Server's local `interactive_pairing` setting and
    /// rejecting self-pairing.
    pub(crate) fn prepare_laptop_attempt(
        &self,
        owner: UiOwnerId,
        expected_serving_pin: Fingerprint,
        selected_relay: CanonicalRelayAddress,
        timings: InteractiveTimings,
        rng: Arc<dyn InteractiveRng>,
    ) -> Result<(LaptopAttemptHandle, LaptopInteractiveRunner), LaptopStartError> {
        let reaches_here = self.core.peer_by_pin(&expected_serving_pin).is_some();
        prepare_laptop_attempt(
            self.core.fingerprint(),
            LaptopInteractiveSpec {
                owner,
                expected_serving_pin,
                selected_relay,
                gate: self.gate.clone(),
                timings,
                rng,
                reaches_here,
            },
        )
    }

    pub(crate) fn core(&self) -> &PqServingCore {
        &self.core
    }
}

/// Async stream carried over a Relay for the isolated `shaman-interactive/1`
/// channel.
pub(crate) trait InteractiveStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> InteractiveStream for T {}

pub(crate) type BoxedInteractiveStream = Box<dyn InteractiveStream>;

/// Callback dialing ONE locked carried stream to `(expected_serving_pin, selected_relay)`.
pub(crate) type InteractiveDialFn = Arc<
    dyn Fn(
            Fingerprint,
            CanonicalRelayAddress,
        ) -> Pin<Box<dyn Future<Output = Result<BoxedInteractiveStream, String>> + Send>>
        + Send
        + Sync,
>;

/// Loopback administration bridge binding [`PqInteractiveServing`] and the
/// Server's live `interactive_pairing` setting watch channel to the loopback
/// [`InviteLiveness`] adapter backed directly by a live [`super::ServingController`].
#[derive(Clone)]
struct ServingControllerInviteLiveness {
    serving: super::ServingController,
}

impl fmt::Debug for ServingControllerInviteLiveness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServingControllerInviteLiveness").finish()
    }
}

impl InviteLiveness for ServingControllerInviteLiveness {
    fn outstanding_expiry(&self, token: &InviteToken, now: Instant) -> Option<Instant> {
        self.serving
            .outstanding_invite_expiry(token, now.into_std())
            .map(Instant::from_std)
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        self.serving.subscribe_invite_changes()
    }
}

struct LiveInteractiveBacking {
    serving: super::ServingController,
    coordinator: StdMutex<Option<(Fingerprint, DesktopInteractiveCoordinator)>>,
}

struct ByteStreamAdapter(Box<dyn crate::pairing::ByteStream>);

impl tokio::io::AsyncRead for ByteStreamAdapter {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for ByteStreamAdapter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        Pin::new(&mut *self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_shutdown(cx)
    }
}

/// Server-level bridge connecting [`PqInteractiveServing`] (or live
/// [`super::ServingController`]) to the loopback
/// HTTP+SSE routes in `server::interactive_pairing`.
#[derive(Clone)]
pub(crate) struct InteractivePairingBridge {
    gate: watch::Receiver<bool>,
    pq: Option<PqInteractiveServing>,
    live: Option<Arc<LiveInteractiveBacking>>,
    timings: InteractiveTimings,
    rng: Arc<dyn InteractiveRng>,
    dial_stream: Option<InteractiveDialFn>,
    active_laptop: Arc<StdMutex<Option<Weak<LaptopAttemptHandle>>>>,
}

impl fmt::Debug for InteractivePairingBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InteractivePairingBridge")
            .field("enabled", &*self.gate.borrow())
            .field("pq_attached", &self.pq.is_some())
            .field("timings", &self.timings)
            .finish()
    }
}

/// Staged configuration hook allowing a Server (tests today, cutover #1146 in
/// production) to bind a live [`PqServingCore`] and carried-stream dialler to
/// the Server's immediate `interactive_pairing` setting watch channel.
#[derive(Clone)]
pub(crate) struct InteractivePairingHook {
    pub(crate) core: PqServingCore,
    pub(crate) timings: InteractiveTimings,
    pub(crate) rng: Arc<dyn InteractiveRng>,
    pub(crate) dial_stream: Option<InteractiveDialFn>,
    /// Populated when the Server starts so tests can deliver inbound carried
    /// streams directly to the Server's live [`PqInteractiveServing`].
    pub(crate) bound: Arc<StdMutex<Option<PqInteractiveServing>>>,
}

impl fmt::Debug for InteractivePairingHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InteractivePairingHook")
            .field("serving_pin", &self.core.fingerprint())
            .field("timings", &self.timings)
            .finish()
    }
}

/// Owning handle for an active Laptop (`L`) interactive exchange exposed over
/// loopback SSE. Dropping this struct drops the sole strong
/// [`Arc<LaptopAttemptHandle>`], immediately signalling `UiClosed` to
/// [`LaptopInteractiveRunner`] and aborting the background runner task.
pub(crate) struct ActiveLaptopStreamHandle {
    handle: Arc<LaptopAttemptHandle>,
    delivered_rx: Option<oneshot::Receiver<DeliveredInvite>>,
    task: Option<JoinHandle<()>>,
    active_slot: Arc<StdMutex<Option<Weak<LaptopAttemptHandle>>>>,
}

impl ActiveLaptopStreamHandle {
    pub(crate) fn subscribe_state(&self) -> watch::Receiver<LaptopUiState> {
        self.handle.subscribe_state()
    }

    pub(crate) async fn take_delivered(&mut self) -> Option<DeliveredInvite> {
        match self.delivered_rx.take() {
            Some(rx) => rx.await.ok(),
            None => None,
        }
    }
}

impl Drop for ActiveLaptopStreamHandle {
    fn drop(&mut self) {
        // Clear weak slot first so no new submission races with teardown.
        {
            let mut slot = self
                .active_slot
                .lock()
                .expect("interactive laptop slot lock is not poisoned");
            if slot
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|existing| Arc::ptr_eq(&existing, &self.handle))
            {
                *slot = None;
            }
        }
        // Drop the task handle (leaving it to observe `UiClosed` when
        // `self.handle` drops immediately after this Drop body finishes).
        let _ = self.task.take();
    }
}

/// Refusal returned when opening a Desktop or Laptop interactive attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InteractiveOpenFailure {
    FeatureDisabled,
    NotAvailable,
    AttemptAlreadyOpen,
    InvalidInput(String),
    SelfPairingNotAllowed,
    InviteNotLive,
}

impl InteractiveOpenFailure {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::FeatureDisabled => {
                "Interactive pairing is turned off in Experimental settings on this server."
                    .to_owned()
            }
            Self::NotAvailable => {
                "Interactive pairing is unavailable on this server. Check its identity and relay setup."
                    .to_owned()
            }
            Self::AttemptAlreadyOpen => {
                "An interactive pairing attempt is already open. Finish it or cancel it first."
                    .to_owned()
            }
            Self::InvalidInput(msg) => msg.clone(),
            Self::SelfPairingNotAllowed => {
                "A server cannot interactively pair with itself.".to_owned()
            }
            Self::InviteNotLive => "This invite is no longer live.".to_owned(),
        }
    }
}

impl InteractivePairingBridge {
    /// Builds a live production bridge wired to `serving` (lazily obtaining the
    /// Server's PQ identity, live invite ledger liveness, and Relay dialling
    /// only when `interactive_pairing` is enabled and an attempt is opened).
    pub(crate) fn live(serving: super::ServingController, gate: watch::Receiver<bool>) -> Self {
        Self {
            gate,
            pq: None,
            live: Some(Arc::new(LiveInteractiveBacking {
                serving,
                coordinator: StdMutex::new(None),
            })),
            timings: InteractiveTimings::default(),
            rng: Arc::new(OsInteractiveRng::default()),
            dial_stream: None,
            active_laptop: Arc::new(StdMutex::new(None)),
        }
    }

    /// Builds a bridge bound to a live [`PqInteractiveServing`] and `gate`.
    pub(crate) fn from_hook(hook: &InteractivePairingHook, gate: watch::Receiver<bool>) -> Self {
        let pq = PqInteractiveServing::with_timings_and_rng(
            hook.core.clone(),
            gate.clone(),
            hook.timings,
            hook.rng.clone(),
        );
        *hook
            .bound
            .lock()
            .expect("interactive hook bound lock is not poisoned") = Some(pq.clone());
        Self {
            gate,
            pq: Some(pq),
            live: None,
            timings: hook.timings,
            rng: hook.rng.clone(),
            dial_stream: hook.dial_stream.clone(),
            active_laptop: Arc::new(StdMutex::new(None)),
        }
    }

    fn live_coordinator_if_attached(&self) -> Option<DesktopInteractiveCoordinator> {
        if let Some(pq) = &self.pq {
            return Some(pq.coordinator().clone());
        }
        self.live.as_ref().and_then(|live| {
            live.coordinator
                .lock()
                .expect("live interactive coordinator lock is not poisoned")
                .as_ref()
                .map(|(_, coord)| coord.clone())
        })
    }

    async fn ensure_live_desktop_coordinator(
        &self,
    ) -> Result<DesktopInteractiveCoordinator, InteractiveOpenFailure> {
        if let Some(pq) = &self.pq {
            return Ok(pq.coordinator().clone());
        }
        let Some(live) = &self.live else {
            return Err(InteractiveOpenFailure::NotAvailable);
        };
        let signer = live
            .serving
            .identity_key()
            .signer()
            .await
            .map_err(|_| InteractiveOpenFailure::NotAvailable)?;
        let pin = signer.fingerprint();
        let mut guard = live
            .coordinator
            .lock()
            .expect("live interactive coordinator lock is not poisoned");
        if let Some((existing_pin, coord)) = guard.as_ref()
            && *existing_pin == pin
        {
            return Ok(coord.clone());
        }
        let liveness = Arc::new(ServingControllerInviteLiveness {
            serving: live.serving.clone(),
        });
        let coordinator = DesktopInteractiveCoordinator::with_timings_and_rng(
            pin,
            self.gate.clone(),
            liveness,
            self.timings,
            self.rng.clone(),
        );
        live.serving.attach_interactive(coordinator.clone());
        *guard = Some((pin, coordinator.clone()));
        Ok(coordinator)
    }

    pub(crate) fn is_enabled(&self) -> bool {
        *self.gate.borrow()
    }

    /// Explicitly opens ONE Desktop (`D`) attempt owned by `request.owner_id`.
    pub(crate) async fn open_desktop(
        &self,
        request: OpenInteractiveDesktopRequest,
    ) -> Result<DesktopAttemptHandle, InteractiveOpenFailure> {
        if !self.is_enabled() {
            return Err(InteractiveOpenFailure::FeatureDisabled);
        }
        let coordinator = self.ensure_live_desktop_coordinator().await?;
        let mut offered = BTreeSet::new();
        for addr in request.offered_relays {
            let parsed = CanonicalRelayAddress::parse(addr).map_err(|_| {
                InteractiveOpenFailure::InvalidInput(
                    "interactive pairing requires canonical relay addresses".to_owned(),
                )
            })?;
            offered.insert(parsed);
        }
        if offered.is_empty() {
            return Err(InteractiveOpenFailure::InvalidInput(
                "interactive pairing requires at least one offered relay".to_owned(),
            ));
        }
        coordinator
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::from_uuid(request.owner_id),
                invite_text: WipedString::new(request.invite.0),
                offered_relays: offered,
            })
            .map_err(|err| match err {
                OpenAttemptError::FeatureDisabled => InteractiveOpenFailure::FeatureDisabled,
                OpenAttemptError::AttemptAlreadyOpen => InteractiveOpenFailure::AttemptAlreadyOpen,
                OpenAttemptError::InvalidInvite => {
                    InteractiveOpenFailure::InvalidInput(err.to_string())
                }
                OpenAttemptError::NoOfferedRelay => {
                    InteractiveOpenFailure::InvalidInput(err.to_string())
                }
                OpenAttemptError::InviteNotLive => InteractiveOpenFailure::InviteNotLive,
            })
    }

    /// Submits `L -> D` code on `D` enforcing owning `owner_id`.
    pub(crate) async fn submit_desktop_code(
        &self,
        request: SubmitInteractiveCodeRequest,
    ) -> InteractiveDesktopSubmitAnswer {
        let Some(coordinator) = self.live_coordinator_if_attached() else {
            return InteractiveDesktopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::NotAwaitingCode,
            };
        };
        match coordinator
            .submit_code_as(
                UiOwnerId::from_uuid(request.owner_id),
                request.code.canonical(),
            )
            .await
        {
            Ok(DesktopSubmitOutcome::Delivered) => InteractiveDesktopSubmitAnswer::Ok {
                outcome: InteractiveDesktopSubmitOutcome::Delivered,
            },
            Ok(DesktopSubmitOutcome::UncertainDelivery) => InteractiveDesktopSubmitAnswer::Ok {
                outcome: InteractiveDesktopSubmitOutcome::UncertainDelivery,
            },
            Err(err) => InteractiveDesktopSubmitAnswer::Err {
                error: code_submission_error_to_wire(err),
            },
        }
    }

    /// Cancels `D`'s active attempt enforcing owning `owner_id`, serialized
    /// against Invite release.
    pub(crate) async fn cancel_desktop(
        &self,
        request: CancelInteractiveRequest,
    ) -> InteractiveDesktopCancelAnswer {
        let Some(coordinator) = self.live_coordinator_if_attached() else {
            return InteractiveDesktopCancelAnswer::Err {
                error: InteractiveCodeSubmitError::NotAwaitingCode,
            };
        };
        match coordinator
            .cancel_as(UiOwnerId::from_uuid(request.owner_id))
            .await
        {
            Ok(CancelOutcome::CancelledBeforeRelease) => InteractiveDesktopCancelAnswer::Ok {
                outcome: InteractiveDesktopCancelOutcome::CancelledBeforeRelease,
            },
            Ok(CancelOutcome::UncertainDelivery) => InteractiveDesktopCancelAnswer::Ok {
                outcome: InteractiveDesktopCancelOutcome::UncertainDelivery,
            },
            Ok(CancelOutcome::AlreadyClosed(reason)) => InteractiveDesktopCancelAnswer::Ok {
                outcome: InteractiveDesktopCancelOutcome::AlreadyClosed {
                    reason: desktop_close_reason_to_wire(reason),
                },
            },
            Err(err) => InteractiveDesktopCancelAnswer::Err {
                error: code_submission_error_to_wire(err),
            },
        }
    }

    /// Starts ONE locked Laptop (`L`) interactive exchange owned by `request.owner_id`.
    pub(crate) async fn start_laptop(
        &self,
        request: StartInteractiveLaptopRequest,
    ) -> Result<ActiveLaptopStreamHandle, InteractiveOpenFailure> {
        if !self.is_enabled() {
            return Err(InteractiveOpenFailure::FeatureDisabled);
        }
        let expected_pin = Fingerprint::from_hex(&request.expected_serving_pin).map_err(|_| {
            InteractiveOpenFailure::InvalidInput(
                "selected server does not have a valid full identity fingerprint".to_owned(),
            )
        })?;
        let selected_relay =
            CanonicalRelayAddress::parse(&request.selected_relay).map_err(|_| {
                InteractiveOpenFailure::InvalidInput(
                    "selected relay address is not in canonical form".to_owned(),
                )
            })?;

        let (signer, reaches_here, dial_stream): (
            shaman_identity::IdentitySigner,
            bool,
            InteractiveDialFn,
        ) = if let Some(pq) = &self.pq {
            let Some(dial) = self.dial_stream.clone() else {
                return Err(InteractiveOpenFailure::NotAvailable);
            };
            (
                pq.core().signer().clone(),
                pq.core().peer_by_pin(&expected_pin).is_some(),
                dial,
            )
        } else if let Some(live) = &self.live {
            let signer = live
                .serving
                .identity_key()
                .signer()
                .await
                .map_err(|_| InteractiveOpenFailure::NotAvailable)?;
            let Some(relays) = live.serving.relays().get().cloned() else {
                return Err(InteractiveOpenFailure::NotAvailable);
            };
            let reaches_here = live.serving.is_enrolled_peer(expected_pin);
            let dial: InteractiveDialFn = Arc::new(move |pin, relay| {
                let relays = relays.clone();
                Box::pin(async move {
                    let (_tx, rx) = watch::channel(());
                    let stream = relays
                        .join(relay.as_str().to_owned(), pin, crate::pairing::Wanted(rx))
                        .await
                        .map_err(|err| err.to_string())?;
                    Ok(Box::new(ByteStreamAdapter(stream)) as Box<dyn InteractiveStream>)
                })
            });
            (signer, reaches_here, dial)
        } else {
            return Err(InteractiveOpenFailure::NotAvailable);
        };

        let (handle, runner) = prepare_laptop_attempt(
            signer.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::from_uuid(request.owner_id),
                expected_serving_pin: expected_pin,
                selected_relay: selected_relay.clone(),
                reaches_here,
                gate: self.gate.clone(),
                timings: self.timings,
                rng: self.rng.clone(),
            },
        )
        .map_err(|err| match err {
            LaptopStartError::FeatureDisabled => InteractiveOpenFailure::FeatureDisabled,
            LaptopStartError::SelfPairingNotAllowed => {
                InteractiveOpenFailure::SelfPairingNotAllowed
            }
            LaptopStartError::TlsConfigFailed => {
                InteractiveOpenFailure::InvalidInput(err.to_string())
            }
        })?;

        let handle = Arc::new(handle);
        {
            let mut slot = self
                .active_laptop
                .lock()
                .expect("interactive laptop slot lock is not poisoned");
            if slot
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|existing| !matches!(existing.state(), LaptopUiState::Closed { .. }))
            {
                return Err(InteractiveOpenFailure::AttemptAlreadyOpen);
            }
            *slot = Some(Arc::downgrade(&handle));
        }

        let (delivered_tx, delivered_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let outcome = runner
                .run_with_dialer(&signer, || dial_stream(expected_pin, selected_relay))
                .await;
            if let Ok(delivered) = outcome {
                let _ = delivered_tx.send(delivered);
            }
        });

        Ok(ActiveLaptopStreamHandle {
            handle,
            delivered_rx: Some(delivered_rx),
            task: Some(task),
            active_slot: self.active_laptop.clone(),
        })
    }

    /// Submits `D -> L` code on `L` enforcing owning `owner_id`.
    pub(crate) async fn submit_laptop_code(
        &self,
        request: SubmitInteractiveCodeRequest,
    ) -> InteractiveLaptopSubmitAnswer {
        let handle = {
            let slot = self
                .active_laptop
                .lock()
                .expect("interactive laptop slot lock is not poisoned");
            slot.as_ref().and_then(Weak::upgrade)
        };
        let Some(handle) = handle else {
            return InteractiveLaptopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::NotAwaitingCode,
            };
        };
        match handle
            .submit_code_as(
                UiOwnerId::from_uuid(request.owner_id),
                request.code.canonical(),
            )
            .await
        {
            Ok(LaptopSubmitOutcome::VerifiedRevealSecondCode) => {
                InteractiveLaptopSubmitAnswer::Ok {
                    outcome: InteractiveLaptopSubmitOutcome::VerifiedRevealSecondCode,
                }
            }
            Err(err) => InteractiveLaptopSubmitAnswer::Err {
                error: code_submission_error_to_wire(err),
            },
        }
    }

    /// Cancels `L`'s active exchange enforcing owning `owner_id`.
    pub(crate) fn cancel_laptop(
        &self,
        request: CancelInteractiveRequest,
    ) -> InteractiveLaptopCancelAnswer {
        let handle = {
            let slot = self
                .active_laptop
                .lock()
                .expect("interactive laptop slot lock is not poisoned");
            slot.as_ref().and_then(Weak::upgrade)
        };
        let Some(handle) = handle else {
            return InteractiveLaptopCancelAnswer::Err {
                error: InteractiveCodeSubmitError::NotAwaitingCode,
            };
        };
        match handle.cancel_as(UiOwnerId::from_uuid(request.owner_id)) {
            Ok(()) => InteractiveLaptopCancelAnswer::Ok,
            Err(err) => InteractiveLaptopCancelAnswer::Err {
                error: code_submission_error_to_wire(err),
            },
        }
    }
}

pub(crate) fn role_to_wire(role: InteractiveRole) -> InteractivePairingRole {
    match role {
        InteractiveRole::DesktopServer => InteractivePairingRole::DesktopServer,
        InteractiveRole::LaptopClient => InteractivePairingRole::LaptopClient,
    }
}

pub(crate) fn desktop_close_reason_to_wire(
    reason: DesktopCloseReason,
) -> InteractiveDesktopCloseReason {
    match reason {
        DesktopCloseReason::Delivered => InteractiveDesktopCloseReason::Delivered,
        DesktopCloseReason::UncertainDelivery => InteractiveDesktopCloseReason::UncertainDelivery,
        DesktopCloseReason::Cancelled => InteractiveDesktopCloseReason::Cancelled,
        DesktopCloseReason::UiClosed => InteractiveDesktopCloseReason::UiClosed,
        DesktopCloseReason::FeatureDisabled => InteractiveDesktopCloseReason::FeatureDisabled,
        DesktopCloseReason::InviteInvalidated => InteractiveDesktopCloseReason::InviteInvalidated,
        DesktopCloseReason::TimedOut => InteractiveDesktopCloseReason::TimedOut,
        DesktopCloseReason::WrongCode => InteractiveDesktopCloseReason::WrongCode,
        DesktopCloseReason::Disconnected => InteractiveDesktopCloseReason::Disconnected,
        DesktopCloseReason::ProtocolError => InteractiveDesktopCloseReason::ProtocolError,
        DesktopCloseReason::RngFailed => InteractiveDesktopCloseReason::RngFailed,
    }
}

pub(crate) fn laptop_close_reason_to_wire(
    reason: LaptopCloseReason,
) -> InteractiveLaptopCloseReason {
    match reason {
        LaptopCloseReason::Delivered => InteractiveLaptopCloseReason::Delivered,
        LaptopCloseReason::Cancelled => InteractiveLaptopCloseReason::Cancelled,
        LaptopCloseReason::UiClosed => InteractiveLaptopCloseReason::UiClosed,
        LaptopCloseReason::FeatureDisabled => InteractiveLaptopCloseReason::FeatureDisabled,
        LaptopCloseReason::SelfPairingNotAllowed => {
            InteractiveLaptopCloseReason::SelfPairingNotAllowed
        }
        LaptopCloseReason::HandshakeFailed => InteractiveLaptopCloseReason::HandshakeFailed,
        LaptopCloseReason::TimedOut => InteractiveLaptopCloseReason::TimedOut,
        LaptopCloseReason::CommitmentMismatch => InteractiveLaptopCloseReason::CommitmentMismatch,
        LaptopCloseReason::WrongCode => InteractiveLaptopCloseReason::WrongCode,
        LaptopCloseReason::ProtocolError => InteractiveLaptopCloseReason::ProtocolError,
        LaptopCloseReason::InvalidDeliveredInvite => {
            InteractiveLaptopCloseReason::InvalidDeliveredInvite
        }
        LaptopCloseReason::Disconnected => InteractiveLaptopCloseReason::Disconnected,
        LaptopCloseReason::RngFailed => InteractiveLaptopCloseReason::RngFailed,
    }
}

fn remaining_ms_until(deadline: Instant) -> u64 {
    let remaining = deadline.saturating_duration_since(Instant::now());
    u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn desktop_ui_state_to_wire(state: &DesktopUiState) -> InteractiveDesktopState {
    match state {
        DesktopUiState::AwaitingPeer {
            role,
            offered_relays,
            invite_expires_at,
        } => InteractiveDesktopState::AwaitingPeer {
            role: role_to_wire(*role),
            offered_relays: offered_relays.iter().map(ToString::to_string).collect(),
            remaining_ms: remaining_ms_until(*invite_expires_at),
        },
        DesktopUiState::Handshaking {
            role,
            selected_relay,
            deadline,
        } => InteractiveDesktopState::Handshaking {
            role: role_to_wire(*role),
            selected_relay: selected_relay.to_string(),
            remaining_ms: remaining_ms_until(*deadline),
        },
        DesktopUiState::ShowingFirstCode {
            role,
            selected_relay,
            d_to_l_code,
            deadline,
        } => InteractiveDesktopState::ShowingFirstCode {
            role: role_to_wire(*role),
            selected_relay: selected_relay.to_string(),
            d_to_l_code: RedactedInteractiveCode::new(d_to_l_code.as_str()),
            remaining_ms: remaining_ms_until(*deadline),
        },
        DesktopUiState::Closed { reason } => InteractiveDesktopState::Closed {
            reason: desktop_close_reason_to_wire(*reason),
        },
    }
}

pub(crate) fn laptop_ui_state_to_wire(
    state: &LaptopUiState,
    delivered: Option<DeliveredInvite>,
) -> InteractiveLaptopState {
    match state {
        LaptopUiState::Handshaking {
            role,
            selected_relay,
        } => InteractiveLaptopState::Handshaking {
            role: role_to_wire(*role),
            selected_relay: selected_relay.to_string(),
        },
        LaptopUiState::AwaitingFirstCode {
            role,
            selected_relay,
            deadline,
        } => InteractiveLaptopState::AwaitingFirstCode {
            role: role_to_wire(*role),
            selected_relay: selected_relay.to_string(),
            remaining_ms: remaining_ms_until(*deadline),
        },
        LaptopUiState::ShowingSecondCode {
            role,
            selected_relay,
            l_to_d_code,
            deadline,
        } => InteractiveLaptopState::ShowingSecondCode {
            role: role_to_wire(*role),
            selected_relay: selected_relay.to_string(),
            l_to_d_code: RedactedInteractiveCode::new(l_to_d_code.as_str()),
            remaining_ms: remaining_ms_until(*deadline),
        },
        LaptopUiState::Closed {
            reason: LaptopCloseReason::Delivered,
        } => match delivered {
            Some(delivered) => InteractiveLaptopState::Delivered {
                invite: InviteText(delivered.raw_text.as_str().to_owned()),
                preview: delivered.preview,
                selected_relay: delivered.selected_relay.to_string(),
            },
            None => InteractiveLaptopState::Closed {
                reason: InteractiveLaptopCloseReason::ProtocolError,
            },
        },
        LaptopUiState::Closed { reason } => InteractiveLaptopState::Closed {
            reason: laptop_close_reason_to_wire(*reason),
        },
    }
}

pub(crate) fn code_submission_error_to_wire(
    error: CodeSubmissionError,
) -> InteractiveCodeSubmitError {
    match error {
        CodeSubmissionError::Malformed(problem) => InteractiveCodeSubmitError::Malformed {
            problem: match problem {
                shaman_pairing::pq::interactive::VerificationCodeError::WrongLength => {
                    InteractiveCodeError::WrongLength
                }
                shaman_pairing::pq::interactive::VerificationCodeError::LookAlike => {
                    InteractiveCodeError::LookAlike
                }
                shaman_pairing::pq::interactive::VerificationCodeError::NotInAlphabet => {
                    InteractiveCodeError::NotInAlphabet
                }
            },
        },
        CodeSubmissionError::NotAttemptOwner => InteractiveCodeSubmitError::NotAttemptOwner,
        CodeSubmissionError::NotAwaitingCode => InteractiveCodeSubmitError::NotAwaitingCode,
        CodeSubmissionError::WrongCode => InteractiveCodeSubmitError::WrongCode,
        CodeSubmissionError::Closed(notice) => InteractiveCodeSubmitError::Closed {
            notice: notice.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use shaman_identity::{IdentityKind, testing::deterministic_signer};
    use shaman_pairing::{
        PairingProtocol,
        pq::interactive::{
            DesktopCloseReason, DesktopUiState, INTERACTIVE_VERIFICATION_TIMEOUT,
            LaptopCloseReason, LaptopUiState, OpenAttemptError,
        },
    };
    use shaman_protocol::{PeerGrantPreset, Way};

    use super::*;

    fn relay(addr: &str) -> CanonicalRelayAddress {
        CanonicalRelayAddress::parse(addr).expect("canonical relay")
    }

    fn ok_or_panic<T>(res: std::result::Result<T, shaman_pairing::PairingFailure>) -> T {
        match res {
            Ok(v) => v,
            Err(err) => panic!(
                "unexpected PairingFailure ({:?}): {}",
                err.code, err.message
            ),
        }
    }

    #[tokio::test]
    async fn live_serving_core_invite_supersession_and_redemption_abort_pending_interactive_attempt()
     {
        let desktop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HardwareMlDsa87, [0x11; 32]),
            "desktop-box",
            PairingProtocol::CURRENT,
        );
        let (gate_tx, gate_rx) = watch::channel(true);
        let interactive = PqInteractiveServing::new(desktop_core.clone(), gate_rx);

        let relay_addr = relay("https://relay.example.com");
        let (_inv1, inv1_text) = ok_or_panic(desktop_core.issue_invite(
            vec![Way::Relay(relay_addr.to_string())],
            PeerGrantPreset::Operate.grant(),
            Duration::from_secs(600),
        ));

        let owner = UiOwnerId::fresh();
        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let handle = interactive
            .open_attempt(
                owner,
                WipedString::new((*inv1_text).to_owned()),
                offered.clone(),
            )
            .expect("open attempt");
        let mut state_rx = handle.subscribe_state();

        // Superseding the invite on PqServingCore immediately aborts the pending interactive attempt!
        let (_inv2, inv2_text) = ok_or_panic(desktop_core.issue_invite(
            vec![Way::Relay(relay_addr.to_string())],
            PeerGrantPreset::Operate.grant(),
            Duration::from_secs(600),
        ));

        state_rx
            .wait_for(|s| {
                matches!(
                    s,
                    DesktopUiState::Closed {
                        reason: DesktopCloseReason::InviteInvalidated
                    }
                )
            })
            .await
            .expect("state updated on supersession");
        drop(handle);

        // Opening with the superseded invite must fail with InviteNotLive.
        assert_eq!(
            interactive
                .open_attempt(
                    UiOwnerId::fresh(),
                    WipedString::new((*inv1_text).to_owned()),
                    offered.clone(),
                )
                .unwrap_err(),
            OpenAttemptError::InviteNotLive
        );

        // Opening with the fresh invite succeeds, and turning interactive_pairing off
        // aborts the attempt WITHOUT invalidating inv2 in PqServingCore!
        let handle2 = interactive
            .open_attempt(
                UiOwnerId::fresh(),
                WipedString::new((*inv2_text).to_owned()),
                offered.clone(),
            )
            .expect("open attempt for inv2");
        let mut state_rx2 = handle2.subscribe_state();

        gate_tx.send(false).expect("disable interactive_pairing");
        state_rx2
            .wait_for(|s| {
                matches!(
                    s,
                    DesktopUiState::Closed {
                        reason: DesktopCloseReason::FeatureDisabled
                    }
                )
            })
            .await
            .expect("state updated on disable");
        drop(handle2);

        // Ordinary invite inv2 remains live in the ledger!
        assert!(
            desktop_core
                .outstanding_invite_expiry(&_inv2.token, Instant::now())
                .is_some(),
            "disabling interactive_pairing must not disturb ordinary invites"
        );

        // Re-enable interactive_pairing and verify actual Commit redemption on
        // PqServingCore aborts a pending interactive attempt (while Prepare
        // reserves nothing and leaves the attempt open).
        gate_tx.send(true).expect("re-enable interactive_pairing");
        let direct_server =
            crate::serving::pq_enrolment::PqDirectServer::start_with_core(desktop_core.clone())
                .await
                .expect("start direct PQ server");
        let redeemer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x99; 32]);

        let handle3 = interactive
            .open_attempt(
                UiOwnerId::fresh(),
                WipedString::new((*inv2_text).to_owned()),
                offered.clone(),
            )
            .expect("reopen attempt for inv2");
        let mut state_rx3 = handle3.subscribe_state();

        ok_or_panic(
            shaman_pairing::pq::dial_enroll_prepare_direct(
                direct_server.addr(),
                &_inv2,
                &redeemer,
                PairingProtocol::CURRENT,
            )
            .await,
        );
        assert!(
            matches!(handle3.state(), DesktopUiState::AwaitingPeer { .. }),
            "Prepare alone must not invalidate or abort the pending interactive attempt"
        );

        ok_or_panic(
            shaman_pairing::pq::dial_enroll_commit_direct(
                direct_server.addr(),
                &_inv2,
                &redeemer,
                PairingProtocol::CURRENT,
                Some("redeeming-laptop".to_owned()),
                None,
            )
            .await,
        );
        state_rx3
            .wait_for(|s| {
                matches!(
                    s,
                    DesktopUiState::Closed {
                        reason: DesktopCloseReason::InviteInvalidated
                    }
                )
            })
            .await
            .expect("Commit redemption aborts pending interactive attempt");
        drop(handle3);

        assert_eq!(
            interactive
                .open_attempt(
                    UiOwnerId::fresh(),
                    WipedString::new((*inv2_text).to_owned()),
                    offered,
                )
                .unwrap_err(),
            OpenAttemptError::InviteNotLive
        );
        direct_server.shutdown();
    }

    #[tokio::test]
    async fn end_to_end_serving_and_laptop_delivery_leaves_invite_unspent_and_no_peer_enrolled() {
        let desktop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HardwareMlDsa87, [0x21; 32]),
            "desktop-box",
            PairingProtocol::CURRENT,
        );
        let laptop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x22; 32]),
            "laptop-box",
            PairingProtocol::CURRENT,
        );

        let (_d_gate_tx, d_gate_rx) = watch::channel(true);
        let (_l_gate_tx, l_gate_rx) = watch::channel(true);

        let d_interactive = PqInteractiveServing::new(desktop_core.clone(), d_gate_rx);
        let l_interactive = PqInteractiveServing::new(laptop_core.clone(), l_gate_rx);

        let relay_addr = relay("https://relay.example.com");
        let (issued_invite, invite_text) = ok_or_panic(desktop_core.issue_invite(
            vec![Way::Relay(relay_addr.to_string())],
            PeerGrantPreset::Operate.grant(),
            Duration::from_secs(600),
        ));

        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let d_handle = d_interactive
            .open_attempt(
                UiOwnerId::fresh(),
                WipedString::new((*invite_text).to_owned()),
                offered,
            )
            .expect("open D attempt");
        let mut d_state_rx = d_handle.subscribe_state();

        let (l_handle, l_runner) = l_interactive
            .prepare_laptop_attempt(
                UiOwnerId::fresh(),
                desktop_core.fingerprint(),
                relay_addr.clone(),
                InteractiveTimings::default(),
                Arc::new(OsInteractiveRng::default()),
            )
            .expect("prepare L attempt");
        let mut l_state_rx = l_handle.subscribe_state();

        let (d_stream, l_stream) = tokio::io::duplex(64 * 1024);
        let d_task = {
            let d_interactive = d_interactive.clone();
            let relay_addr = relay_addr.clone();
            tokio::spawn(async move {
                d_interactive
                    .accept_interactive_stream(relay_addr, d_stream)
                    .await
            })
        };
        let l_task = {
            let l_signer = laptop_core.signer().clone();
            tokio::spawn(async move { l_runner.run_over_stream(&l_signer, l_stream).await })
        };

        // 1. D shows D -> L code; L waits for D -> L (hiding both codes).
        let d_to_l = {
            let state = d_state_rx
                .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
                .await
                .expect("D reached ShowingFirstCode");
            match &*state {
                DesktopUiState::ShowingFirstCode { d_to_l_code, .. } => {
                    d_to_l_code.as_str().to_owned()
                }
                _ => unreachable!(),
            }
        };
        l_state_rx
            .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
            .await
            .expect("L reached AwaitingFirstCode");

        // 2. User types D -> L on L; L verifies locally and reveals L -> D.
        l_handle
            .submit_code(&d_to_l)
            .await
            .expect("L verified D -> L");
        let l_to_d = {
            let state = l_state_rx
                .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
                .await
                .expect("L reached ShowingSecondCode");
            match &*state {
                LaptopUiState::ShowingSecondCode { l_to_d_code, .. } => {
                    l_to_d_code.as_str().to_owned()
                }
                _ => unreachable!(),
            }
        };

        // 3. User types L -> D on D; D verifies locally and releases Invite.
        d_handle
            .submit_code(&l_to_d)
            .await
            .expect("D verified L -> D and delivered");

        let d_outcome = d_task.await.expect("D task joined");
        let delivered = l_task
            .await
            .expect("L task joined")
            .expect("L received validated invite");

        assert_eq!(
            d_outcome,
            DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::Delivered)
        );
        assert_eq!(delivered.invite, issued_invite);
        assert_eq!(delivered.raw_text.as_str(), &*invite_text);
        assert_eq!(delivered.selected_relay, relay_addr);

        // Displays cleared on close!
        assert_eq!(
            d_handle.state(),
            DesktopUiState::Closed {
                reason: DesktopCloseReason::Delivered
            }
        );
        assert_eq!(
            l_handle.state(),
            LaptopUiState::Closed {
                reason: LaptopCloseReason::Delivered
            }
        );

        // Delivery alone grants NOTHING: invite is still outstanding, zero peers enrolled!
        assert!(
            desktop_core
                .outstanding_invite_expiry(&issued_invite.token, Instant::now())
                .is_some(),
            "delivery alone must not spend the invite"
        );
        assert!(
            desktop_core.list_peers().is_empty(),
            "delivery alone must not enroll any peer"
        );
        assert!(
            laptop_core.remotes().list().is_empty(),
            "delivery alone must not save any remote"
        );
    }

    #[tokio::test]
    async fn serving_controller_set_interactive_pairing_updates_immediately_without_opening_attempt()
     {
        let root = tempfile::tempdir().expect("tempdir");
        let controller = crate::serving::ServingController::for_tests(
            root.path(),
            crate::serving::IdentityKey::new(root.path()),
            "http://127.0.0.1:9",
        );
        assert!(!controller.interactive_pairing_enabled());

        let desktop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HardwareMlDsa87, [0x31; 32]),
            "desktop-box",
            PairingProtocol::CURRENT,
        );
        let interactive =
            PqInteractiveServing::new(desktop_core, controller.subscribe_interactive_pairing());

        // Enabling interactive_pairing opens NO attempt by itself!
        controller.set_interactive_pairing(true);
        assert!(controller.interactive_pairing_enabled());
        assert!(interactive.coordinator().is_enabled());
        assert!(!interactive.coordinator().has_live_attempt());

        // Disabling immediately flips the gate back to false.
        controller.set_interactive_pairing(false);
        assert!(!controller.interactive_pairing_enabled());
        assert!(!interactive.coordinator().is_enabled());
    }

    #[tokio::test(start_paused = true)]
    async fn paused_clock_enforces_shorter_of_two_minutes_and_remaining_invite_life() {
        let desktop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HardwareMlDsa87, [0x41; 32]),
            "desktop-box",
            PairingProtocol::CURRENT,
        );
        let laptop_signer =
            deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x42; 32]);
        let (_d_gate_tx, d_gate_rx) = watch::channel(true);
        let (_l_gate_tx, l_gate_rx) = watch::channel(true);
        let d_interactive = PqInteractiveServing::new(desktop_core.clone(), d_gate_rx);

        // Case 1: Remaining invite life (45s) < 2 minutes (120s) -> clamped to 45s!
        let relay_addr = relay("https://relay.example.com");
        let (_, invite_text) = ok_or_panic(desktop_core.issue_invite(
            vec![Way::Relay(relay_addr.to_string())],
            PeerGrantPreset::Operate.grant(),
            Duration::from_secs(45),
        ));
        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let d_handle = d_interactive
            .open_attempt(
                UiOwnerId::fresh(),
                WipedString::new((*invite_text).to_owned()),
                offered.clone(),
            )
            .unwrap();
        let mut d_state = d_handle.subscribe_state();

        let (_l_handle, l_runner) = prepare_laptop_attempt(
            laptop_signer.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: desktop_core.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: l_gate_rx.clone(),
                timings: InteractiveTimings::default(),
                rng: Arc::new(OsInteractiveRng::default()),
                reaches_here: false,
            },
        )
        .unwrap();

        let (d_io, l_io) = tokio::io::duplex(64 * 1024);
        let d_task = tokio::spawn({
            let d_interactive = d_interactive.clone();
            let relay_addr = relay_addr.clone();
            async move {
                d_interactive
                    .accept_interactive_stream(relay_addr, d_io)
                    .await
            }
        });
        let l_task = tokio::spawn({
            let laptop_signer = laptop_signer.clone();
            async move { l_runner.run_over_stream(&laptop_signer, l_io).await }
        });

        let start = Instant::now();
        let deadline = match &*d_state
            .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
            .await
            .unwrap()
        {
            DesktopUiState::ShowingFirstCode { deadline, .. } => *deadline,
            _ => unreachable!(),
        };
        assert!(deadline <= start + Duration::from_secs(45));

        tokio::time::advance(Duration::from_secs(46)).await;
        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::TimedOut)
        );
        let _ = l_task.await;
        drop(d_handle);

        // Case 2: Remaining invite life (10 min) > 2 minutes -> clamped to 2 minutes (120s)!
        let (_, invite_text2) = ok_or_panic(desktop_core.issue_invite(
            vec![Way::Relay(relay_addr.to_string())],
            PeerGrantPreset::Operate.grant(),
            Duration::from_secs(600),
        ));
        let d_handle2 = d_interactive
            .open_attempt(
                UiOwnerId::fresh(),
                WipedString::new((*invite_text2).to_owned()),
                offered,
            )
            .unwrap();
        let mut d_state2 = d_handle2.subscribe_state();
        let (_l_handle2, l_runner2) = prepare_laptop_attempt(
            laptop_signer.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: desktop_core.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: l_gate_rx,
                timings: InteractiveTimings::default(),
                rng: Arc::new(OsInteractiveRng::default()),
                reaches_here: false,
            },
        )
        .unwrap();

        let (d_io2, l_io2) = tokio::io::duplex(64 * 1024);
        let d_task2 = tokio::spawn({
            let d_interactive = d_interactive.clone();
            let relay_addr = relay_addr.clone();
            async move {
                d_interactive
                    .accept_interactive_stream(relay_addr, d_io2)
                    .await
            }
        });
        let l_task2 =
            tokio::spawn(async move { l_runner2.run_over_stream(&laptop_signer, l_io2).await });

        let start2 = Instant::now();
        let deadline2 = match &*d_state2
            .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
            .await
            .unwrap()
        {
            DesktopUiState::ShowingFirstCode { deadline, .. } => *deadline,
            _ => unreachable!(),
        };
        assert!(deadline2 <= start2 + INTERACTIVE_VERIFICATION_TIMEOUT);

        tokio::time::advance(INTERACTIVE_VERIFICATION_TIMEOUT + Duration::from_secs(1)).await;
        assert_eq!(
            d_task2.await.unwrap(),
            DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::TimedOut)
        );
        let _ = l_task2.await;
    }

    async fn start_interactive_server(
        root: &std::path::Path,
        channel: &str,
        hook: InteractivePairingHook,
    ) -> (
        crate::server::RunningServer,
        crate::managed_client::Administration,
    ) {
        let timings = crate::server::ServerTimings {
            interactive_pairing_hook: Some(crate::server::InteractivePairingHookHandle(hook)),
            ..crate::server::ServerTimings::default()
        };
        let server = crate::server::spawn_with_providers_and_timings(
            crate::server::ServerConfig::new(root, channel)
                .expect("server config")
                .with_config_dir(root.join("config")),
            Vec::new(),
            timings,
        )
        .await
        .expect("start server");
        let (_, desc_rx) = watch::channel(server.descriptor().clone());
        let admin = crate::managed_client::Administration::new(
            crate::runtime::loopback_http_client(),
            desc_rx,
        );
        (server, admin)
    }

    #[tokio::test]
    async fn http_sse_both_screens_another_client_rejection_stale_handshake_delivery_without_enrolment_and_fresh_commit()
     {
        use shaman_protocol::{
            SettingMutation,
            interactive_pairing::{
                InteractiveCode, InteractiveCodeSubmitError, InteractiveDesktopCloseReason,
                InteractiveDesktopState, InteractiveDesktopSubmitAnswer,
                InteractiveDesktopSubmitOutcome, InteractiveLaptopState,
                InteractiveLaptopSubmitAnswer, InteractiveLaptopSubmitOutcome,
                OpenInteractiveDesktopRequest, StartInteractiveLaptopRequest,
                SubmitInteractiveCodeRequest,
            },
        };
        use uuid::Uuid;

        let desktop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HardwareMlDsa87, [0x51; 32]),
            "desktop-http",
            PairingProtocol::CURRENT,
        );
        let laptop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x52; 32]),
            "laptop-http",
            PairingProtocol::CURRENT,
        );
        let d_bound = Arc::new(StdMutex::new(None));
        let l_bound = Arc::new(StdMutex::new(None));

        let d_hook = InteractivePairingHook {
            core: desktop_core.clone(),
            timings: InteractiveTimings::default(),
            rng: Arc::new(OsInteractiveRng::default()),
            dial_stream: None,
            bound: d_bound.clone(),
        };
        let d_bound_for_dial = d_bound.clone();
        let l_hook = InteractivePairingHook {
            core: laptop_core.clone(),
            timings: InteractiveTimings::default(),
            rng: Arc::new(OsInteractiveRng::default()),
            dial_stream: Some(Arc::new(move |_pin, selected_relay| {
                let d_bound = d_bound_for_dial.clone();
                Box::pin(async move {
                    let pq = d_bound
                        .lock()
                        .unwrap()
                        .clone()
                        .ok_or_else(|| "desktop not bound".to_owned())?;
                    let (d_io, l_io) = tokio::io::duplex(64 * 1024);
                    tokio::spawn(async move {
                        let _ = pq.accept_interactive_stream(selected_relay, d_io).await;
                    });
                    Ok(Box::new(l_io) as BoxedInteractiveStream)
                })
            })),
            bound: l_bound,
        };

        let d_dir = tempfile::tempdir().unwrap();
        let l_dir = tempfile::tempdir().unwrap();
        let (d_server, d_admin) = start_interactive_server(d_dir.path(), "desktop", d_hook).await;
        let (l_server, l_admin) = start_interactive_server(l_dir.path(), "laptop", l_hook).await;

        let relay_addr = relay("https://relay.example.com");
        let (issued_invite, invite_text) = ok_or_panic(desktop_core.issue_invite(
            vec![Way::Relay(relay_addr.to_string())],
            PeerGrantPreset::Operate.grant(),
            Duration::from_secs(600),
        ));

        // 1. Default off: status reports disabled and open_desktop refuses without opening.
        assert!(!d_admin.interactive_pairing_status().await.unwrap().enabled);
        assert!(
            d_admin
                .open_interactive_desktop(OpenInteractiveDesktopRequest {
                    owner_id: Uuid::new_v4(),
                    invite: invite_text.clone(),
                    offered_relays: vec![relay_addr.to_string()],
                })
                .await
                .is_err()
        );

        // 2. Opt-in via real POST /v1/settings opens ZERO attempts by itself!
        d_admin
            .mutate_setting(SettingMutation::InteractivePairing { value: Some(true) })
            .await
            .unwrap();
        // The other machine still refuses even with a current destination.
        assert!(
            l_admin
                .start_interactive_laptop(StartInteractiveLaptopRequest {
                    owner_id: Uuid::new_v4(),
                    expected_serving_pin: desktop_core.fingerprint().to_hex(),
                    selected_relay: relay_addr.to_string(),
                })
                .await
                .is_err()
        );
        l_admin
            .mutate_setting(SettingMutation::InteractivePairing { value: Some(true) })
            .await
            .unwrap();
        assert!(d_admin.interactive_pairing_status().await.unwrap().enabled);
        let d_pq = d_bound.lock().unwrap().clone().unwrap();
        assert!(
            !d_pq.coordinator().has_live_attempt(),
            "opt-in alone must open no attempt"
        );

        // 3. Stale/unopened inbound handshake spends nothing and opens no attempt!
        let (stale_d, _stale_l) = tokio::io::duplex(1024);
        assert_eq!(
            d_pq.accept_interactive_stream(relay_addr.clone(), stale_d)
                .await,
            DesktopConnectionOutcome::RejectedWithoutSpending(
                shaman_pairing::pq::interactive::DesktopRejectReason::NoLiveAttempt
            )
        );

        async fn observer(server: &crate::server::RunningServer) -> reqwest::Response {
            let descriptor = server.descriptor();
            crate::runtime::loopback_http_client()
                .get(format!("{}/v1/events", descriptor.base_url))
                .bearer_auth(&descriptor.token)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
        }
        async fn assert_busy(response: &mut reqwest::Response, expected: bool) {
            let expected_event = format!(
                "event: {}\ndata: {expected}\n",
                shaman_protocol::interactive_pairing::INTERACTIVE_BUSY_EVENT
            );
            tokio::time::timeout(Duration::from_secs(3), async {
                let mut data = String::new();
                while !data.contains(&expected_event) {
                    let bytes = response
                        .chunk()
                        .await
                        .unwrap()
                        .expect("observer remains attached");
                    data.push_str(&String::from_utf8_lossy(&bytes));
                }
            })
            .await
            .expect("busy standing reaches observer");
        }
        let mut observers = [observer(&d_server).await, observer(&d_server).await];
        for response in &mut observers {
            assert_busy(response, false).await;
        }

        // 4. Explicit open on D, locked start on L!
        let d_owner = Uuid::new_v4();
        let l_owner = Uuid::new_v4();
        let intruder_owner = Uuid::new_v4();

        let mut d_stream = d_admin
            .open_interactive_desktop(OpenInteractiveDesktopRequest {
                owner_id: d_owner,
                invite: invite_text.clone(),
                offered_relays: vec![relay_addr.to_string()],
            })
            .await
            .expect("open desktop SSE");

        let first_d = d_stream.next().await.unwrap().unwrap();
        assert!(matches!(
            first_d,
            InteractiveDesktopState::AwaitingPeer { .. }
        ));

        for response in &mut observers {
            assert_busy(response, true).await;
        }
        let competing = StartInteractiveLaptopRequest {
            owner_id: intruder_owner,
            expected_serving_pin: desktop_core.fingerprint().to_hex(),
            selected_relay: relay_addr.to_string(),
        };
        let assert_competing = |error: anyhow::Error| {
            let refusal = error
                .downcast_ref::<shaman_protocol::SessionError>()
                .unwrap();
            assert_eq!(
                refusal.message,
                InteractiveOpenFailure::AttemptAlreadyOpen.message()
            );
        };
        assert_competing(
            d_admin
                .start_interactive_laptop(competing.clone())
                .await
                .err()
                .unwrap(),
        );

        // A relay that was listed as waiting but is absent from the invite
        // cannot claim the sender. Neither endpoint tries another address.
        let mut unmatched = l_admin
            .start_interactive_laptop(StartInteractiveLaptopRequest {
                selected_relay: "https://other.example.com".into(),
                ..competing.clone()
            })
            .await
            .unwrap();
        loop {
            match unmatched.next().await.unwrap().unwrap() {
                InteractiveLaptopState::Handshaking { selected_relay, .. } => {
                    assert_eq!(selected_relay, "https://other.example.com")
                }
                InteractiveLaptopState::Closed { .. } => break,
                _ => panic!("unoffered relay entered verification"),
            }
        }
        assert!(d_pq.coordinator().has_live_attempt());

        // Another attached client cannot open a competing attempt!
        assert!(
            d_admin
                .open_interactive_desktop(OpenInteractiveDesktopRequest {
                    owner_id: intruder_owner,
                    invite: invite_text.clone(),
                    offered_relays: vec![relay_addr.to_string()],
                })
                .await
                .is_err()
        );

        let mut l_stream = l_admin
            .start_interactive_laptop(StartInteractiveLaptopRequest {
                owner_id: l_owner,
                expected_serving_pin: desktop_core.fingerprint().to_hex(),
                selected_relay: relay_addr.to_string(),
            })
            .await
            .expect("start laptop SSE");

        assert_competing(
            l_admin
                .start_interactive_laptop(competing)
                .await
                .err()
                .unwrap(),
        );
        // Advance D to ShowingFirstCode and L to AwaitingFirstCode.
        let d_to_l = loop {
            match d_stream.next().await.unwrap().unwrap() {
                InteractiveDesktopState::ShowingFirstCode {
                    d_to_l_code,
                    selected_relay,
                    ..
                } => {
                    assert_eq!(selected_relay, relay_addr.as_str());
                    break d_to_l_code.as_str().to_owned();
                }
                InteractiveDesktopState::AwaitingPeer { .. }
                | InteractiveDesktopState::Handshaking { .. } => continue,
                other => panic!("unexpected D state: {other:?}"),
            }
        };
        loop {
            match l_stream.next().await.unwrap().unwrap() {
                InteractiveLaptopState::AwaitingFirstCode { selected_relay, .. } => {
                    assert_eq!(selected_relay, relay_addr.as_str());
                    break;
                }
                InteractiveLaptopState::Handshaking { .. } => continue,
                other => panic!("unexpected L state: {other:?}"),
            }
        }

        // 5. Another attached client trying to submit or cancel on D or L is rejected!
        let fake_code = InteractiveCode::parse("K7QF-2MXP").unwrap();
        assert_eq!(
            d_admin
                .submit_interactive_desktop_code(SubmitInteractiveCodeRequest {
                    owner_id: intruder_owner,
                    code: fake_code.clone(),
                })
                .await
                .unwrap(),
            InteractiveDesktopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::NotAttemptOwner
            }
        );
        assert_eq!(
            d_admin
                .cancel_interactive_desktop(CancelInteractiveRequest {
                    owner_id: intruder_owner,
                })
                .await
                .unwrap(),
            InteractiveDesktopCancelAnswer::Err {
                error: InteractiveCodeSubmitError::NotAttemptOwner
            }
        );
        assert_eq!(
            l_admin
                .submit_interactive_laptop_code(SubmitInteractiveCodeRequest {
                    owner_id: intruder_owner,
                    code: fake_code,
                })
                .await
                .unwrap(),
            InteractiveLaptopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::NotAttemptOwner
            }
        );
        assert_eq!(
            l_admin
                .cancel_interactive_laptop(CancelInteractiveRequest {
                    owner_id: intruder_owner,
                })
                .await
                .unwrap(),
            InteractiveLaptopCancelAnswer::Err {
                error: InteractiveCodeSubmitError::NotAttemptOwner
            }
        );

        // 6. Step 1: owning L submits D -> L, receives ShowingSecondCode { l_to_d }.
        assert_eq!(
            l_admin
                .submit_interactive_laptop_code(SubmitInteractiveCodeRequest {
                    owner_id: l_owner,
                    code: InteractiveCode::parse(&d_to_l).unwrap(),
                })
                .await
                .unwrap(),
            InteractiveLaptopSubmitAnswer::Ok {
                outcome: InteractiveLaptopSubmitOutcome::VerifiedRevealSecondCode
            }
        );
        let l_to_d = match l_stream.next().await.unwrap().unwrap() {
            InteractiveLaptopState::ShowingSecondCode { l_to_d_code, .. } => {
                l_to_d_code.as_str().to_owned()
            }
            other => panic!("expected ShowingSecondCode, got {other:?}"),
        };

        // 7. Step 2: owning D submits L -> D -> Delivered on both screens!
        assert_eq!(
            d_admin
                .submit_interactive_desktop_code(SubmitInteractiveCodeRequest {
                    owner_id: d_owner,
                    code: InteractiveCode::parse(&l_to_d).unwrap(),
                })
                .await
                .unwrap(),
            InteractiveDesktopSubmitAnswer::Ok {
                outcome: InteractiveDesktopSubmitOutcome::Delivered
            }
        );
        assert_eq!(
            d_stream.next().await.unwrap().unwrap(),
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::Delivered
            }
        );
        let (delivered_invite, delivered_preview) = match l_stream.next().await.unwrap().unwrap() {
            InteractiveLaptopState::Delivered {
                invite,
                preview,
                selected_relay,
            } => {
                assert_eq!(selected_relay, relay_addr.as_str());
                (invite, preview)
            }
            other => panic!("expected Delivered, got {other:?}"),
        };
        assert_eq!(delivered_invite.0, invite_text.0);
        assert_eq!(
            delivered_preview.fingerprint,
            desktop_core.fingerprint().to_hex()
        );

        for response in &mut observers {
            assert_busy(response, false).await;
        }
        drop(observers);
        // 8. Delivery alone grants NOTHING: zero peers enrolled, invite still Outstanding!
        assert!(desktop_core.list_peers().is_empty());
        assert!(laptop_core.remotes().list().is_empty());
        assert!(
            desktop_core
                .outstanding_invite_expiry(&issued_invite.token, Instant::now())
                .is_some()
        );

        // 9. After user confirmation on preview, redeem afresh over Prepare + Commit!
        let direct =
            crate::serving::pq_enrolment::PqDirectServer::start_with_core(desktop_core.clone())
                .await
                .unwrap();
        let parsed = shaman_pairing::invite_v2::parse_invite_v2(&delivered_invite.0).unwrap();
        ok_or_panic(
            shaman_pairing::pq::dial_enroll_prepare_direct(
                direct.addr(),
                &parsed,
                laptop_core.signer(),
                PairingProtocol::CURRENT,
            )
            .await,
        );
        ok_or_panic(
            shaman_pairing::pq::dial_enroll_commit_direct(
                direct.addr(),
                &parsed,
                laptop_core.signer(),
                PairingProtocol::CURRENT,
                Some("laptop-http".to_owned()),
                None,
            )
            .await,
        );
        assert_eq!(desktop_core.list_peers().len(), 1);
        assert!(
            desktop_core
                .outstanding_invite_expiry(&issued_invite.token, Instant::now())
                .is_none(),
            "Commit spends the invite"
        );

        direct.shutdown();
        d_server.shutdown().await.unwrap();
        l_server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn http_sse_ui_closure_toggle_off_network_deadline_wrong_code_and_no_validity_extension()
    {
        use shaman_protocol::{
            SettingMutation,
            interactive_pairing::{
                InteractiveCode, InteractiveCodeSubmitError, InteractiveDesktopCloseReason,
                InteractiveDesktopState, InteractiveLaptopCloseReason, InteractiveLaptopState,
                InteractiveLaptopSubmitAnswer, OpenInteractiveDesktopRequest,
                StartInteractiveLaptopRequest, SubmitInteractiveCodeRequest,
            },
        };
        use uuid::Uuid;

        let desktop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HardwareMlDsa87, [0x61; 32]),
            "desktop-edge",
            PairingProtocol::CURRENT,
        );
        let laptop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x62; 32]),
            "laptop-edge",
            PairingProtocol::CURRENT,
        );
        let d_bound = Arc::new(StdMutex::new(None));
        let stall_dial = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let timings = InteractiveTimings {
            verification_timeout: Duration::from_secs(120),
            network_deadline: Duration::from_millis(120),
        };
        let d_hook = InteractivePairingHook {
            core: desktop_core.clone(),
            timings,
            rng: Arc::new(OsInteractiveRng::default()),
            dial_stream: None,
            bound: d_bound.clone(),
        };
        let d_bound_for_dial = d_bound.clone();
        let stall_for_dial = stall_dial.clone();
        let l_hook = InteractivePairingHook {
            core: laptop_core.clone(),
            timings,
            rng: Arc::new(OsInteractiveRng::default()),
            dial_stream: Some(Arc::new(move |_pin, selected_relay| {
                let d_bound = d_bound_for_dial.clone();
                let stall = stall_for_dial.load(std::sync::atomic::Ordering::Acquire);
                Box::pin(async move {
                    if stall {
                        std::future::pending::<()>().await;
                    }
                    let pq = d_bound
                        .lock()
                        .unwrap()
                        .clone()
                        .ok_or_else(|| "desktop not bound".to_owned())?;
                    let (d_io, l_io) = tokio::io::duplex(64 * 1024);
                    tokio::spawn(async move {
                        let _ = pq.accept_interactive_stream(selected_relay, d_io).await;
                    });
                    Ok(Box::new(l_io) as BoxedInteractiveStream)
                })
            })),
            bound: Arc::new(StdMutex::new(None)),
        };

        let d_dir = tempfile::tempdir().unwrap();
        let l_dir = tempfile::tempdir().unwrap();
        let (d_server, d_admin) = start_interactive_server(d_dir.path(), "d-edge", d_hook).await;
        let (l_server, l_admin) = start_interactive_server(l_dir.path(), "l-edge", l_hook).await;

        d_admin
            .mutate_setting(SettingMutation::InteractivePairing { value: Some(true) })
            .await
            .unwrap();
        l_admin
            .mutate_setting(SettingMutation::InteractivePairing { value: Some(true) })
            .await
            .unwrap();

        let relay_addr = relay("https://relay.example.com");
        let original_ttl = Duration::from_secs(30);
        let (issued_invite, invite_text) = ok_or_panic(desktop_core.issue_invite(
            vec![Way::Relay(relay_addr.to_string())],
            PeerGrantPreset::Operate.grant(),
            original_ttl,
        ));
        let original_expiry = desktop_core
            .outstanding_invite_expiry(&issued_invite.token, Instant::now())
            .expect("outstanding expiry");

        // 1. Stalled dial hits separate network_deadline promptly (120ms, NOT 120s)!
        stall_dial.store(true, std::sync::atomic::Ordering::Release);
        let mut stalled_l = l_admin
            .start_interactive_laptop(StartInteractiveLaptopRequest {
                owner_id: Uuid::new_v4(),
                expected_serving_pin: desktop_core.fingerprint().to_hex(),
                selected_relay: relay_addr.to_string(),
            })
            .await
            .unwrap();
        let deadline_reason = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match stalled_l.next().await.unwrap().unwrap() {
                    InteractiveLaptopState::Closed { reason } => break reason,
                    _ => continue,
                }
            }
        })
        .await
        .expect("network deadline must fire promptly");
        assert_eq!(deadline_reason, InteractiveLaptopCloseReason::TimedOut);
        drop(stalled_l);
        stall_dial.store(false, std::sync::atomic::Ordering::Release);

        // 2. UI closure on D (dropping SSE stream) terminates L promptly!
        let mut d_stream = d_admin
            .open_interactive_desktop(OpenInteractiveDesktopRequest {
                owner_id: Uuid::new_v4(),
                invite: invite_text.clone(),
                offered_relays: vec![relay_addr.to_string()],
            })
            .await
            .unwrap();
        let _ = d_stream.next().await.unwrap().unwrap();
        let mut l_stream = l_admin
            .start_interactive_laptop(StartInteractiveLaptopRequest {
                owner_id: Uuid::new_v4(),
                expected_serving_pin: desktop_core.fingerprint().to_hex(),
                selected_relay: relay_addr.to_string(),
            })
            .await
            .unwrap();
        loop {
            if matches!(
                l_stream.next().await.unwrap().unwrap(),
                InteractiveLaptopState::AwaitingFirstCode { .. }
            ) {
                break;
            }
        }
        // Drop D's SSE stream -> simulates closing /serve or SSH disconnect!
        drop(d_stream);
        let l_close = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match l_stream.next().await.unwrap().unwrap() {
                    InteractiveLaptopState::Closed { reason } => break reason,
                    _ => continue,
                }
            }
        })
        .await
        .expect("L sees disconnect promptly after D UI closes");
        assert_eq!(l_close, InteractiveLaptopCloseReason::Disconnected);
        drop(l_stream);

        // 3. Reopening on the same invite after failure NEVER extends invite validity,
        //    and one well-formed wrong entry on L ends the attempt cleanly!
        tokio::time::sleep(Duration::from_millis(50)).await;
        let d_owner2 = Uuid::new_v4();
        let l_owner2 = Uuid::new_v4();
        let mut d_stream2 = d_admin
            .open_interactive_desktop(OpenInteractiveDesktopRequest {
                owner_id: d_owner2,
                invite: invite_text.clone(),
                offered_relays: vec![relay_addr.to_string()],
            })
            .await
            .unwrap();
        let _ = d_stream2.next().await.unwrap().unwrap();
        let mut l_stream2 = l_admin
            .start_interactive_laptop(StartInteractiveLaptopRequest {
                owner_id: l_owner2,
                expected_serving_pin: desktop_core.fingerprint().to_hex(),
                selected_relay: relay_addr.to_string(),
            })
            .await
            .unwrap();
        let d_to_l2 = loop {
            match d_stream2.next().await.unwrap().unwrap() {
                InteractiveDesktopState::ShowingFirstCode {
                    d_to_l_code,
                    remaining_ms,
                    ..
                } => {
                    let current_expiry = desktop_core
                        .outstanding_invite_expiry(&issued_invite.token, Instant::now())
                        .expect("invite still valid");
                    assert_eq!(
                        current_expiry, original_expiry,
                        "retrying interactive pairing must never extend invite validity"
                    );
                    assert!(remaining_ms <= 30_000);
                    break d_to_l_code.as_str().to_owned();
                }
                _ => continue,
            }
        };
        loop {
            if matches!(
                l_stream2.next().await.unwrap().unwrap(),
                InteractiveLaptopState::AwaitingFirstCode { .. }
            ) {
                break;
            }
        }
        // Construct a guaranteed-different well-formed 8-char code.
        let wrong_code_str = if d_to_l2 == "2222-2222" {
            "3333-3333"
        } else {
            "2222-2222"
        };
        assert_eq!(
            l_admin
                .submit_interactive_laptop_code(SubmitInteractiveCodeRequest {
                    owner_id: l_owner2,
                    code: InteractiveCode::parse(wrong_code_str).unwrap(),
                })
                .await
                .unwrap(),
            InteractiveLaptopSubmitAnswer::Err {
                error: InteractiveCodeSubmitError::WrongCode
            }
        );
        assert_eq!(
            l_stream2.next().await.unwrap().unwrap(),
            InteractiveLaptopState::Closed {
                reason: InteractiveLaptopCloseReason::WrongCode
            }
        );
        assert_eq!(
            d_stream2.next().await.unwrap().unwrap(),
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::Disconnected
            }
        );
        drop(d_stream2);
        drop(l_stream2);

        // 4. Toggle interactive_pairing off via real POST /v1/settings aborts live exchange
        //    immediately while leaving the full invite completely usable!
        let mut d_stream3 = d_admin
            .open_interactive_desktop(OpenInteractiveDesktopRequest {
                owner_id: Uuid::new_v4(),
                invite: invite_text.clone(),
                offered_relays: vec![relay_addr.to_string()],
            })
            .await
            .unwrap();
        let _ = d_stream3.next().await.unwrap().unwrap();
        d_admin
            .mutate_setting(SettingMutation::InteractivePairing { value: Some(false) })
            .await
            .unwrap();
        assert_eq!(
            d_stream3.next().await.unwrap().unwrap(),
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::FeatureDisabled
            }
        );
        drop(d_stream3);

        // Full invite STILL redeems over fresh direct PQ enrolment while interactive_pairing == false!
        let direct =
            crate::serving::pq_enrolment::PqDirectServer::start_with_core(desktop_core.clone())
                .await
                .unwrap();
        ok_or_panic(
            shaman_pairing::pq::dial_enroll_commit_direct(
                direct.addr(),
                &issued_invite,
                laptop_core.signer(),
                PairingProtocol::CURRENT,
                Some("laptop-full-invite".to_owned()),
                None,
            )
            .await,
        );
        assert_eq!(desktop_core.list_peers().len(), 1);

        direct.shutdown();
        d_server.shutdown().await.unwrap();
        l_server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn http_sse_toggle_off_during_frame4_delivery_reports_uncertain_delivery_and_laptop_rejects_wrong_pin_or_relay()
     {
        use std::task::{Context, Poll};

        use shaman_pairing::{
            invite_v2::{InviteV2, encode_invite_v2},
            pq::interactive::{
                InteractiveServerChannel, InteractiveServerTls, interactive_server_config,
                read_response_frame, write_commitment_frame, write_invite_frame_tracked,
                write_opening_frame,
            },
        };
        use shaman_protocol::{
            SettingMutation,
            interactive_pairing::{
                InteractiveCode, InteractiveDesktopCloseReason, InteractiveDesktopState,
                InteractiveDesktopSubmitAnswer, InteractiveDesktopSubmitOutcome,
                InteractiveLaptopCloseReason, InteractiveLaptopState,
                InteractiveLaptopSubmitAnswer, InteractiveLaptopSubmitOutcome,
                OpenInteractiveDesktopRequest, StartInteractiveLaptopRequest,
                SubmitInteractiveCodeRequest,
            },
        };
        use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
        use uuid::Uuid;

        /// Wrapper around a duplex stream that allows one chunk of Frame 4
        /// ciphertext to enter the transport, signals `bytes_entered`, and then
        /// pauses until `release_pause` is notified so a concurrent setting
        /// toggle deterministically lands mid-delivery!
        struct MidDeliveryStallStream {
            inner: tokio::io::DuplexStream,
            arm: Arc<std::sync::atomic::AtomicBool>,
            bytes_entered: Arc<tokio::sync::Notify>,
            stalled: bool,
        }

        impl AsyncRead for MidDeliveryStallStream {
            fn poll_read(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &mut ReadBuf<'_>,
            ) -> Poll<std::io::Result<()>> {
                Pin::new(&mut self.inner).poll_read(cx, buf)
            }
        }

        impl AsyncWrite for MidDeliveryStallStream {
            fn poll_write(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<std::io::Result<usize>> {
                if self.arm.load(std::sync::atomic::Ordering::Acquire) {
                    if !self.stalled {
                        self.stalled = true;
                        let n = buf.len().min(1);
                        let res = Pin::new(&mut self.inner).poll_write(cx, &buf[..n]);
                        self.bytes_entered.notify_waiters();
                        return res;
                    }
                    return Poll::Pending;
                }
                Pin::new(&mut self.inner).poll_write(cx, buf)
            }

            fn poll_flush(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                if self.stalled {
                    return Poll::Pending;
                }
                Pin::new(&mut self.inner).poll_flush(cx)
            }

            fn poll_shutdown(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                Pin::new(&mut self.inner).poll_shutdown(cx)
            }
        }

        // ---- Part A: Toggle interactive_pairing off during Frame 4 delivery -> UncertainDelivery ----
        let desktop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HardwareMlDsa87, [0x71; 32]),
            "desktop-toggle",
            PairingProtocol::CURRENT,
        );
        let laptop_core = PqServingCore::new(
            deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x72; 32]),
            "laptop-toggle",
            PairingProtocol::CURRENT,
        );
        let d_bound = Arc::new(StdMutex::new(None));
        let arm_stall = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let bytes_entered = Arc::new(tokio::sync::Notify::new());

        let d_hook = InteractivePairingHook {
            core: desktop_core.clone(),
            timings: InteractiveTimings::default(),
            rng: Arc::new(OsInteractiveRng::default()),
            dial_stream: None,
            bound: d_bound.clone(),
        };
        let d_bound_dial = d_bound.clone();
        let arm_dial = arm_stall.clone();
        let entered_dial = bytes_entered.clone();
        let l_hook = InteractivePairingHook {
            core: laptop_core.clone(),
            timings: InteractiveTimings::default(),
            rng: Arc::new(OsInteractiveRng::default()),
            dial_stream: Some(Arc::new(move |_pin, selected_relay| {
                let d_bound = d_bound_dial.clone();
                let arm = arm_dial.clone();
                let entered = entered_dial.clone();
                Box::pin(async move {
                    let pq = d_bound.lock().unwrap().clone().unwrap();
                    let (d_raw, l_raw) = tokio::io::duplex(64 * 1024);
                    let d_wrapped = MidDeliveryStallStream {
                        inner: d_raw,
                        arm,
                        bytes_entered: entered,
                        stalled: false,
                    };
                    tokio::spawn(async move {
                        let _ = pq
                            .accept_interactive_stream(selected_relay, d_wrapped)
                            .await;
                    });
                    Ok(Box::new(l_raw) as BoxedInteractiveStream)
                })
            })),
            bound: Arc::new(StdMutex::new(None)),
        };

        let d_dir = tempfile::tempdir().unwrap();
        let l_dir = tempfile::tempdir().unwrap();
        let (d_server, d_admin) = start_interactive_server(d_dir.path(), "d-tog", d_hook).await;
        let (l_server, l_admin) = start_interactive_server(l_dir.path(), "l-tog", l_hook).await;

        d_admin
            .mutate_setting(SettingMutation::InteractivePairing { value: Some(true) })
            .await
            .unwrap();
        l_admin
            .mutate_setting(SettingMutation::InteractivePairing { value: Some(true) })
            .await
            .unwrap();

        let relay_addr = relay("https://relay.example.com");
        let (_, invite_text) = ok_or_panic(desktop_core.issue_invite(
            vec![Way::Relay(relay_addr.to_string())],
            PeerGrantPreset::Operate.grant(),
            Duration::from_secs(600),
        ));
        let d_owner = Uuid::new_v4();
        let l_owner = Uuid::new_v4();
        let mut d_stream = d_admin
            .open_interactive_desktop(OpenInteractiveDesktopRequest {
                owner_id: d_owner,
                invite: invite_text,
                offered_relays: vec![relay_addr.to_string()],
            })
            .await
            .unwrap();
        let _ = d_stream.next().await.unwrap().unwrap();
        let mut l_stream = l_admin
            .start_interactive_laptop(StartInteractiveLaptopRequest {
                owner_id: l_owner,
                expected_serving_pin: desktop_core.fingerprint().to_hex(),
                selected_relay: relay_addr.to_string(),
            })
            .await
            .unwrap();

        let d_to_l = loop {
            match d_stream.next().await.unwrap().unwrap() {
                InteractiveDesktopState::ShowingFirstCode { d_to_l_code, .. } => {
                    break d_to_l_code.as_str().to_owned();
                }
                _ => continue,
            }
        };
        loop {
            if matches!(
                l_stream.next().await.unwrap().unwrap(),
                InteractiveLaptopState::AwaitingFirstCode { .. }
            ) {
                break;
            }
        }
        assert_eq!(
            l_admin
                .submit_interactive_laptop_code(SubmitInteractiveCodeRequest {
                    owner_id: l_owner,
                    code: InteractiveCode::parse(&d_to_l).unwrap(),
                })
                .await
                .unwrap(),
            InteractiveLaptopSubmitAnswer::Ok {
                outcome: InteractiveLaptopSubmitOutcome::VerifiedRevealSecondCode
            }
        );
        let l_to_d = match l_stream.next().await.unwrap().unwrap() {
            InteractiveLaptopState::ShowingSecondCode { l_to_d_code, .. } => {
                l_to_d_code.as_str().to_owned()
            }
            other => panic!("expected ShowingSecondCode, got {other:?}"),
        };

        // Arm the Frame 4 mid-delivery stall, then submit L -> D on D!
        arm_stall.store(true, std::sync::atomic::Ordering::Release);
        let submit_task = tokio::spawn({
            let d_admin = d_admin.clone();
            async move {
                d_admin
                    .submit_interactive_desktop_code(SubmitInteractiveCodeRequest {
                        owner_id: d_owner,
                        code: InteractiveCode::parse(&l_to_d).unwrap(),
                    })
                    .await
                    .unwrap()
            }
        });
        bytes_entered.notified().await;

        // Toggle `interactive_pairing` OFF via real POST /v1/settings while Frame 4 bytes are in flight!
        d_admin
            .mutate_setting(SettingMutation::InteractivePairing { value: Some(false) })
            .await
            .unwrap();

        let submit_answer = submit_task.await.unwrap();
        assert_eq!(
            submit_answer,
            InteractiveDesktopSubmitAnswer::Ok {
                outcome: InteractiveDesktopSubmitOutcome::UncertainDelivery
            }
        );
        assert_eq!(
            d_stream.next().await.unwrap().unwrap(),
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::UncertainDelivery
            }
        );

        drop(d_stream);
        drop(l_stream);
        d_server.shutdown().await.unwrap();
        l_server.shutdown().await.unwrap();

        // ---- Part B: Laptop rejects delivered invite carrying a different pin OR missing selected relay ----
        #[derive(Debug)]
        struct AlwaysAdmit;
        impl shaman_pairing::pq::interactive::InteractivePreProofPolicy for AlwaysAdmit {
            fn check_admission(
                &self,
                _: &shaman_identity::CanonicalIdentity,
            ) -> shaman_pairing::pq::interactive::InteractiveAdmission {
                shaman_pairing::pq::interactive::InteractiveAdmission::Admit
            }
        }

        let honest_d_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x81; 32]);
        let other_pin =
            deterministic_signer(IdentityKind::HardwareMlDsa87, [0x82; 32]).fingerprint();
        let selected_relay = relay("https://relay-selected.example.com");
        let other_relay = relay("https://relay-other.example.com");

        for bad_invite in [
            // Case 1: different serving pin inside delivered invite
            encode_invite_v2(&InviteV2 {
                serving_pin: other_pin,
                token: shaman_pairing::generate_invite_token().unwrap(),
                hostname: "wrong-pin".to_owned(),
                ways: vec![Way::Relay(selected_relay.to_string())],
            })
            .unwrap(),
            // Case 2: correct serving pin, but selected relay omitted from delivered invite
            encode_invite_v2(&InviteV2 {
                serving_pin: honest_d_signer.fingerprint(),
                token: shaman_pairing::generate_invite_token().unwrap(),
                hostname: "wrong-relay".to_owned(),
                ways: vec![Way::Relay(other_relay.to_string())],
            })
            .unwrap(),
        ] {
            let l_core_bad = PqServingCore::new(
                deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x83; 32]),
                "laptop-bad-check",
                PairingProtocol::CURRENT,
            );
            let d_signer = honest_d_signer.clone();
            let bad_invite_text = bad_invite.0.clone();
            let selected_for_server = selected_relay.clone();
            let d_to_l_slot: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));
            let send_frame4 = Arc::new(tokio::sync::Notify::new());
            let d_to_l_for_server = d_to_l_slot.clone();
            let send_frame4_for_server = send_frame4.clone();
            let l_hook_bad = InteractivePairingHook {
                core: l_core_bad.clone(),
                timings: InteractiveTimings::default(),
                rng: Arc::new(OsInteractiveRng::default()),
                dial_stream: Some(Arc::new(move |_pin, _relay| {
                    let d_signer = d_signer.clone();
                    let bad_invite_text = bad_invite_text.clone();
                    let selected_for_server = selected_for_server.clone();
                    let d_to_l_slot = d_to_l_for_server.clone();
                    let send_frame4 = send_frame4_for_server.clone();
                    Box::pin(async move {
                        let (d_raw, l_raw) = tokio::io::duplex(64 * 1024);
                        tokio::spawn(async move {
                            let InteractiveServerTls { config, .. } =
                                interactive_server_config(&d_signer, Arc::new(AlwaysAdmit))
                                    .unwrap();
                            let acceptor = tokio_rustls::TlsAcceptor::from(config);
                            let mut tls = acceptor.accept(d_raw).await.unwrap();
                            let channel = InteractiveServerChannel::from_server_connection(
                                tls.get_ref().1,
                                d_signer.fingerprint(),
                            )
                            .unwrap();
                            let x = [0x11_u8; 10];
                            let salt = [0x22_u8; 32];
                            let laptop_pin = channel.laptop_pin();
                            let m = shaman_pairing::pq::interactive::build_transcript_m(
                                &shaman_pairing::pq::interactive::TranscriptInputs {
                                    binding: channel.binding(),
                                    desktop_pin: &d_signer.fingerprint(),
                                    laptop_pin: &laptop_pin,
                                    relay: &selected_for_server,
                                },
                            );
                            let c = shaman_pairing::pq::interactive::compute_commitment(
                                m.as_slice(),
                                &x,
                                &salt,
                            );
                            write_commitment_frame(&mut tls, &c).await.unwrap();
                            let y = read_response_frame(&mut tls).await.unwrap();
                            let codes = shaman_pairing::pq::interactive::derive_directional_codes(
                                &x,
                                y.as_bytes(),
                            );
                            *d_to_l_slot.lock().unwrap() =
                                Some(codes.d_to_l.grouped().as_str().to_owned());
                            write_opening_frame(&mut tls, &x, &salt).await.unwrap();
                            // Wait deterministically until L enters Step 2 before sending bad Frame 4.
                            send_frame4.notified().await;
                            let frame4 = shaman_pairing::pq::interactive::encode_invite_frame(
                                &bad_invite_text,
                            )
                            .unwrap();
                            let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                            let _ = write_invite_frame_tracked(&mut tls, &frame4, &flag).await;
                        });
                        Ok(Box::new(l_raw) as BoxedInteractiveStream)
                    })
                })),
                bound: Arc::new(StdMutex::new(None)),
            };

            let dir = tempfile::tempdir().unwrap();
            let (l_srv, l_adm) = start_interactive_server(dir.path(), "l-bad", l_hook_bad).await;
            l_adm
                .mutate_setting(SettingMutation::InteractivePairing { value: Some(true) })
                .await
                .unwrap();
            let l_owner = Uuid::new_v4();
            let mut l_stream = l_adm
                .start_interactive_laptop(StartInteractiveLaptopRequest {
                    owner_id: l_owner,
                    expected_serving_pin: honest_d_signer.fingerprint().to_hex(),
                    selected_relay: selected_relay.to_string(),
                })
                .await
                .unwrap();
            loop {
                if matches!(
                    l_stream.next().await.unwrap().unwrap(),
                    InteractiveLaptopState::AwaitingFirstCode { .. }
                ) {
                    break;
                }
            }
            let d_to_l = d_to_l_slot.lock().unwrap().clone().unwrap();
            assert_eq!(
                l_adm
                    .submit_interactive_laptop_code(SubmitInteractiveCodeRequest {
                        owner_id: l_owner,
                        code: InteractiveCode::parse(&d_to_l).unwrap(),
                    })
                    .await
                    .unwrap(),
                InteractiveLaptopSubmitAnswer::Ok {
                    outcome: InteractiveLaptopSubmitOutcome::VerifiedRevealSecondCode
                }
            );
            assert!(matches!(
                l_stream.next().await.unwrap().unwrap(),
                InteractiveLaptopState::ShowingSecondCode { .. }
            ));
            send_frame4.notify_one();
            assert_eq!(
                l_stream.next().await.unwrap().unwrap(),
                InteractiveLaptopState::Closed {
                    reason: InteractiveLaptopCloseReason::InvalidDeliveredInvite
                },
                "L must NEVER accept an invite with a different pin or missing selected relay"
            );
            assert!(l_core_bad.remotes().list().is_empty());
            drop(l_stream);
            l_srv.shutdown().await.unwrap();
        }
    }
}
