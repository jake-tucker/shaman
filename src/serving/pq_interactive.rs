//! Staged Server integration for experimental interactive pairing
//! (`shaman-interactive/1`, ADR-0118, #1143).
//!
//! Bridges [`PqServingCore`]'s v2 Invite ledger and the Server's immediate
//! `interactive_pairing` setting gate to [`DesktopInteractiveCoordinator`] and
//! [`prepare_laptop_attempt`], keeping the interactive channel completely
//! isolated from Serving application routes and enrolment until the coordinated
//! UI/cutover wiring (#1144, #1146).

#![cfg_attr(not(test), allow(dead_code))]

use std::{collections::BTreeSet, fmt, sync::Arc};

use shaman_identity::Fingerprint;
use shaman_pairing::{
    invite_v2::InviteToken,
    pq::interactive::{
        CanonicalRelayAddress, DesktopAttemptHandle, DesktopAttemptSpec, DesktopConnectionOutcome,
        DesktopInteractiveCoordinator, InteractiveRng, InteractiveTimings, InviteLiveness,
        LaptopAttemptHandle, LaptopInteractiveRunner, LaptopInteractiveSpec, LaptopStartError,
        OpenAttemptError, OsInteractiveRng, UiOwnerId, WipedString, prepare_laptop_attempt,
    },
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::watch,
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
}
