//! Synthetic-channel adversarial, contention, ownership, partial-write, and
//! transition-by-transition abort tests for `shaman-interactive/1` (#1143).

use std::{
    collections::BTreeSet,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use shaman_identity::{
    CallbackSigner, Fingerprint, IdentityKind, IdentitySigner, testing::deterministic_signer,
};
use shaman_protocol::Way;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf},
    sync::{Notify, watch},
    time::Instant,
};

use super::*;
use crate::invite_v2::{InviteToken, InviteV2, encode_invite_v2};

fn test_signers() -> (IdentitySigner, IdentitySigner, IdentitySigner) {
    (
        deterministic_signer(IdentityKind::HardwareMlDsa87, [0x11; 32]),
        deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x22; 32]),
        deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x33; 32]),
    )
}

fn relay(addr: &str) -> CanonicalRelayAddress {
    CanonicalRelayAddress::parse(addr).expect("canonical relay")
}

fn make_invite(
    serving_pin: Fingerprint,
    relays: &[&str],
    token_byte: u8,
) -> (InviteV2, WipedString) {
    let invite = InviteV2 {
        serving_pin,
        token: InviteToken::from_bytes([token_byte; 32]),
        hostname: "desktop-workstation".to_owned(),
        ways: relays.iter().map(|r| Way::Relay((*r).to_owned())).collect(),
    };
    let text = encode_invite_v2(&invite).expect("encode invite v2");
    (invite, WipedString::new((*text).to_owned()))
}

#[derive(Debug)]
struct FixedRng {
    x: [u8; SHARE_LEN],
    salt: [u8; SALT_LEN],
    y: [u8; SHARE_LEN],
}

impl InteractiveRng for FixedRng {
    fn fill_x(&self, dest: &mut [u8; SHARE_LEN]) -> Result<(), RngError> {
        *dest = self.x;
        Ok(())
    }
    fn fill_salt(&self, dest: &mut [u8; SALT_LEN]) -> Result<(), RngError> {
        *dest = self.salt;
        Ok(())
    }
    fn fill_y(&self, dest: &mut [u8; SHARE_LEN]) -> Result<(), RngError> {
        *dest = self.y;
        Ok(())
    }
}

#[derive(Debug)]
struct FakeLiveness {
    state: StdMutex<Option<(InviteToken, Instant)>>,
    tx: watch::Sender<u64>,
}

impl FakeLiveness {
    fn live(token: InviteToken, expires_at: Instant) -> Arc<Self> {
        Arc::new(Self {
            state: StdMutex::new(Some((token, expires_at))),
            tx: watch::channel(0).0,
        })
    }

    fn invalidate(&self) {
        *self.state.lock().unwrap() = None;
        self.tx.send_modify(|e| *e += 1);
    }
}

impl InviteLiveness for FakeLiveness {
    fn outstanding_expiry(&self, token: &InviteToken, now: Instant) -> Option<Instant> {
        let guard = self.state.lock().unwrap();
        let (live_token, expires_at) = guard.as_ref()?;
        (live_token == token && now < *expires_at).then_some(*expires_at)
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        self.tx.subscribe()
    }
}

fn normal_timings() -> InteractiveTimings {
    InteractiveTimings {
        verification_timeout: Duration::from_secs(10),
        network_deadline: Duration::from_secs(5),
    }
}

fn short_expiry_timings() -> InteractiveTimings {
    InteractiveTimings {
        verification_timeout: Duration::from_millis(60),
        network_deadline: Duration::from_millis(30),
    }
}

struct RecordingStream<S> {
    inner: S,
    written: Arc<StdMutex<Vec<u8>>>,
}

impl<S> RecordingStream<S> {
    fn new(inner: S) -> (Self, Arc<StdMutex<Vec<u8>>>) {
        let written = Arc::new(StdMutex::new(Vec::new()));
        (
            Self {
                inner,
                written: written.clone(),
            },
            written,
        )
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for RecordingStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for RecordingStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &poll {
            self.written.lock().unwrap().extend_from_slice(&buf[..*n]);
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct OneByteStream<S> {
    inner: S,
}

impl<S: AsyncRead + Unpin> AsyncRead for OneByteStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let cap = buf.remaining().min(1);
        let mut slice = buf.take(cap);
        match Pin::new(&mut self.inner).poll_read(cx, &mut slice) {
            Poll::Ready(Ok(())) => {
                let n = slice.filled().len();
                buf.advance(n);
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for OneByteStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let slice = &buf[..buf.len().min(1)];
        Pin::new(&mut self.inner).poll_write(cx, slice)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct FailAfterBytesStream<S> {
    inner: S,
    remaining_allowed: usize,
    pause_on_byte: Option<(usize, Arc<Notify>)>,
    written: usize,
}

impl<S: AsyncRead + Unpin> AsyncRead for FailAfterBytesStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for FailAfterBytesStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some((trigger, reached)) = &self.pause_on_byte
            && self.written >= *trigger
        {
            reached.notify_one();
            return Poll::Pending;
        }
        if self.remaining_allowed == 0 {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "injected write failure",
            )));
        }
        let mut max = buf.len().min(self.remaining_allowed);
        if let Some((trigger, _)) = &self.pause_on_byte {
            max = max.min(trigger.saturating_sub(self.written));
        }
        match Pin::new(&mut self.inner).poll_write(cx, &buf[..max]) {
            Poll::Ready(Ok(n)) => {
                self.remaining_allowed -= n;
                self.written += n;
                Poll::Ready(Ok(n))
            }
            other => other,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn live_state_machine_emits_exact_deterministic_wire_bytes_and_zero_invite_before_check() {
    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let binding = ChannelBinding::from_bytes([0x10; 32]);
    let x = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23];
    let y = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa];
    let salt = [0xaa; SALT_LEN];
    let relay_addr = relay("https://relay.example.com");
    let (invite, invite_text) = make_invite(d_id.fingerprint(), &[relay_addr.as_str()], 0x5a);

    let m = build_transcript_m(&TranscriptInputs {
        binding: &binding,
        desktop_pin: &d_id.fingerprint(),
        laptop_pin: &l_id.fingerprint(),
        relay: &relay_addr,
    });
    let expected_f1 = encode_commitment_frame(&compute_commitment(m.as_slice(), &x, &salt));
    let expected_f2 = encode_response_frame(&y);
    let expected_f3 = encode_opening_frame(&x, &salt);
    let expected_f4 = encode_invite_frame(invite_text.as_str()).unwrap();
    let expected_codes = derive_directional_codes(&x, &y);

    let rng = Arc::new(FixedRng { x, salt, y });
    let (_d_gate_tx, d_gate_rx) = watch::channel(true);
    let (_l_gate_tx, l_gate_rx) = watch::channel(true);
    let liveness = FakeLiveness::live(
        invite.token.clone(),
        Instant::now() + Duration::from_secs(600),
    );
    let coordinator = DesktopInteractiveCoordinator::with_timings_and_rng(
        d_id.fingerprint(),
        d_gate_rx,
        liveness,
        normal_timings(),
        rng.clone(),
    );

    let mut offered = BTreeSet::new();
    offered.insert(relay_addr.clone());
    let d_handle = coordinator
        .open_attempt(DesktopAttemptSpec {
            owner: UiOwnerId::fresh(),
            invite_text: invite_text.clone(),
            offered_relays: offered,
        })
        .unwrap();
    let mut d_state = d_handle.subscribe_state();

    let (l_handle, l_runner) = prepare_laptop_attempt(
        l_id.fingerprint(),
        LaptopInteractiveSpec {
            owner: UiOwnerId::fresh(),
            expected_serving_pin: d_id.fingerprint(),
            selected_relay: relay_addr.clone(),
            gate: l_gate_rx,
            timings: normal_timings(),
            rng,
            reaches_here: false,
        },
    )
    .unwrap();
    let mut l_state = l_handle.subscribe_state();

    let (d_raw, l_raw) = tokio::io::duplex(64 * 1024);
    let (d_stream, d_written) = RecordingStream::new(d_raw);
    let (l_stream, l_written) = RecordingStream::new(l_raw);

    let d_chan =
        InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding.clone())
            .unwrap();
    let l_chan =
        InteractiveClientChannel::for_test(d_id.clone(), l_id.fingerprint(), binding).unwrap();

    let d_task = tokio::spawn({
        let coordinator = coordinator.clone();
        let relay_addr = relay_addr.clone();
        async move {
            coordinator
                .handle_verified_channel(relay_addr, d_chan, d_stream)
                .await
        }
    });
    let l_task = tokio::spawn(async move { l_runner.run_verified_channel(l_chan, l_stream).await });

    let shown_d_to_l = match &*d_state
        .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
        .await
        .unwrap()
    {
        DesktopUiState::ShowingFirstCode { d_to_l_code, .. } => d_to_l_code.as_str().to_owned(),
        _ => unreachable!(),
    };
    assert_eq!(shown_d_to_l, expected_codes.d_to_l.grouped().as_str());
    assert_eq!(
        d_written.lock().unwrap().len(),
        FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN
    );

    l_state
        .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
        .await
        .unwrap();
    assert_eq!(
        l_handle.submit_code(&shown_d_to_l).await,
        Ok(LaptopSubmitOutcome::VerifiedRevealSecondCode)
    );
    let shown_l_to_d = match &*l_state
        .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
        .await
        .unwrap()
    {
        LaptopUiState::ShowingSecondCode { l_to_d_code, .. } => l_to_d_code.as_str().to_owned(),
        _ => unreachable!(),
    };
    assert_eq!(shown_l_to_d, expected_codes.l_to_d.grouped().as_str());
    assert_eq!(
        d_written.lock().unwrap().len(),
        FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN
    );

    assert_eq!(
        d_handle.submit_code(&shown_l_to_d).await,
        Ok(DesktopSubmitOutcome::Delivered)
    );
    assert_eq!(
        d_task.await.unwrap(),
        DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::Delivered)
    );
    let delivered = l_task.await.unwrap().expect("delivered");
    assert_eq!(delivered.raw_text.as_str(), invite_text.as_str());

    let mut expected_d_wire = Vec::new();
    expected_d_wire.extend_from_slice(&expected_f1);
    expected_d_wire.extend_from_slice(expected_f3.as_bytes());
    expected_d_wire.extend_from_slice(expected_f4.as_slice());
    assert_eq!(*d_written.lock().unwrap(), expected_d_wire);
    assert_eq!(*l_written.lock().unwrap(), expected_f2.as_bytes());
}

#[tokio::test]
async fn y_is_drawn_only_after_receiving_commitment_c() {
    #[derive(Debug)]
    struct OrderingRng {
        c_sent: Arc<AtomicBool>,
        y_drawn_after_c: Arc<AtomicBool>,
    }
    impl InteractiveRng for OrderingRng {
        fn fill_x(&self, _: &mut [u8; SHARE_LEN]) -> Result<(), RngError> {
            unreachable!()
        }
        fn fill_salt(&self, _: &mut [u8; SALT_LEN]) -> Result<(), RngError> {
            unreachable!()
        }
        fn fill_y(&self, dest: &mut [u8; SHARE_LEN]) -> Result<(), RngError> {
            self.y_drawn_after_c
                .store(self.c_sent.load(Ordering::Acquire), Ordering::Release);
            *dest = [0x42; SHARE_LEN];
            Ok(())
        }
    }

    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");
    let binding = ChannelBinding::from_bytes([0x11; 32]);

    let c_sent = Arc::new(AtomicBool::new(false));
    let y_drawn_after_c = Arc::new(AtomicBool::new(false));
    let rng = Arc::new(OrderingRng {
        c_sent: c_sent.clone(),
        y_drawn_after_c: y_drawn_after_c.clone(),
    });

    let (_gate_tx, gate_rx) = watch::channel(true);
    let (_l_handle, l_runner) = prepare_laptop_attempt(
        l_id.fingerprint(),
        LaptopInteractiveSpec {
            owner: UiOwnerId::fresh(),
            expected_serving_pin: d_id.fingerprint(),
            selected_relay: relay_addr.clone(),
            gate: gate_rx,
            timings: normal_timings(),
            rng,
            reaches_here: false,
        },
    )
    .unwrap();

    let (mut d_stream, l_stream) = tokio::io::duplex(4096);
    let l_chan =
        InteractiveClientChannel::for_test(d_id.clone(), l_id.fingerprint(), binding.clone())
            .unwrap();
    let l_task = tokio::spawn(async move { l_runner.run_verified_channel(l_chan, l_stream).await });

    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert!(!y_drawn_after_c.load(Ordering::Acquire));

    let x = [0x10; SHARE_LEN];
    let salt = [0x20; SALT_LEN];
    let m = build_transcript_m(&TranscriptInputs {
        binding: &binding,
        desktop_pin: &d_id.fingerprint(),
        laptop_pin: &l_id.fingerprint(),
        relay: &relay_addr,
    });
    let c = compute_commitment(m.as_slice(), &x, &salt);
    c_sent.store(true, Ordering::Release);
    write_commitment_frame(&mut d_stream, &c).await.unwrap();

    let mut f2 = [0_u8; FRAME_RESPONSE_LEN];
    d_stream.read_exact(&mut f2).await.unwrap();
    assert_eq!(f2[0], FRAME_RESPONSE);
    assert!(y_drawn_after_c.load(Ordering::Acquire));
    drop(d_stream);
    let _ = l_task.await;
}

#[tokio::test]
async fn replay_and_split_channel_mitm_abort_on_commitment_mismatch_before_prompting() {
    let (d_signer, l_signer, mitm_signer) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let mitm_id = mitm_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");

    for (case, victim_binding, attacker_d_pin, attacker_l_pin) in [
        (
            "replay_old_binding",
            ChannelBinding::from_bytes([0x02; 32]),
            d_id.fingerprint(),
            l_id.fingerprint(),
        ),
        (
            "split_channel_mitm",
            ChannelBinding::from_bytes([0x99; 32]),
            d_id.fingerprint(),
            mitm_id.fingerprint(),
        ),
    ] {
        let old_binding = ChannelBinding::from_bytes([0x01; 32]);
        let x = [0xaa; SHARE_LEN];
        let salt = [0xbb; SALT_LEN];
        let m_other = build_transcript_m(&TranscriptInputs {
            binding: &old_binding,
            desktop_pin: &attacker_d_pin,
            laptop_pin: &attacker_l_pin,
            relay: &relay_addr,
        });
        let c_other = compute_commitment(m_other.as_slice(), &x, &salt);

        let (_g_tx, g_rx) = watch::channel(true);
        let (l_handle, l_runner) = prepare_laptop_attempt(
            l_id.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: d_id.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: g_rx,
                timings: normal_timings(),
                rng: Arc::new(OsInteractiveRng::default()),
                reaches_here: false,
            },
        )
        .unwrap();
        let (mut attacker_stream, l_stream) = tokio::io::duplex(4096);
        let l_chan =
            InteractiveClientChannel::for_test(d_id.clone(), l_id.fingerprint(), victim_binding)
                .unwrap();
        let l_task =
            tokio::spawn(async move { l_runner.run_verified_channel(l_chan, l_stream).await });

        write_commitment_frame(&mut attacker_stream, &c_other)
            .await
            .unwrap();
        let mut f2 = [0_u8; FRAME_RESPONSE_LEN];
        attacker_stream.read_exact(&mut f2).await.unwrap();
        write_opening_frame(&mut attacker_stream, &x, &salt)
            .await
            .unwrap();

        assert_eq!(
            l_task.await.unwrap().unwrap_err(),
            LaptopCloseReason::CommitmentMismatch,
            "case: {case}"
        );
        assert_eq!(
            l_handle.state(),
            LaptopUiState::Closed {
                reason: LaptopCloseReason::CommitmentMismatch
            }
        );
    }
}

#[tokio::test]
async fn reflection_bogus_success_early_delivery_and_out_of_order_frames_are_rejected() {
    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");
    let binding = ChannelBinding::from_bytes([0x33; 32]);
    let (invite, invite_text) = make_invite(d_id.fingerprint(), &[relay_addr.as_str()], 0x77);

    // A. Reflection on D.
    {
        let (_g_tx, g_rx) = watch::channel(true);
        let liveness = FakeLiveness::live(
            invite.token.clone(),
            Instant::now() + Duration::from_secs(600),
        );
        let coord = DesktopInteractiveCoordinator::new(d_id.fingerprint(), g_rx, liveness);
        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let _d_handle = coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text: invite_text.clone(),
                offered_relays: offered,
            })
            .unwrap();
        let (d_raw, mut attacker) = tokio::io::duplex(4096);
        let (d_stream, d_written) = RecordingStream::new(d_raw);
        let d_chan =
            InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding.clone())
                .unwrap();
        let d_task = tokio::spawn({
            let coord = coord.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coord
                    .handle_verified_channel(relay_addr, d_chan, d_stream)
                    .await
            }
        });

        let mut f1 = [0_u8; FRAME_COMMITMENT_LEN];
        attacker.read_exact(&mut f1).await.unwrap();
        attacker.write_all(&f1).await.unwrap();
        attacker.flush().await.unwrap();

        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::ProtocolError)
        );
        assert_eq!(d_written.lock().unwrap().len(), FRAME_COMMITMENT_LEN);
    }

    // B. Bogus success assertions from L -> D aborts with ZERO invite bytes!
    for bogus in [
        vec![FRAME_INVITE],
        vec![0x05, 0x01],
        b"OK".to_vec(),
        vec![FRAME_RESPONSE; FRAME_RESPONSE_LEN],
    ] {
        let (_g_tx, g_rx) = watch::channel(true);
        let liveness = FakeLiveness::live(
            invite.token.clone(),
            Instant::now() + Duration::from_secs(600),
        );
        let coord = DesktopInteractiveCoordinator::new(d_id.fingerprint(), g_rx, liveness);
        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let d_handle = coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text: invite_text.clone(),
                offered_relays: offered,
            })
            .unwrap();
        let mut d_state = d_handle.subscribe_state();
        let (d_raw, mut attacker) = tokio::io::duplex(4096);
        let (d_stream, d_written) = RecordingStream::new(d_raw);
        let d_chan =
            InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding.clone())
                .unwrap();
        let d_task = tokio::spawn({
            let coord = coord.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coord
                    .handle_verified_channel(relay_addr, d_chan, d_stream)
                    .await
            }
        });

        let mut f1 = [0_u8; FRAME_COMMITMENT_LEN];
        attacker.read_exact(&mut f1).await.unwrap();
        write_response_frame(&mut attacker, &[0x55; SHARE_LEN])
            .await
            .unwrap();
        let mut f3 = [0_u8; FRAME_OPENING_LEN];
        attacker.read_exact(&mut f3).await.unwrap();
        d_state
            .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
            .await
            .unwrap();

        attacker.write_all(&bogus).await.unwrap();
        attacker.flush().await.unwrap();

        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::ProtocolError)
        );
        assert_eq!(
            d_written.lock().unwrap().len(),
            FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN
        );
    }

    // C. Early Frame 4 delivery on L before L checks D -> L -> ZERO acceptance!
    {
        let x = [0x11; SHARE_LEN];
        let salt = [0x22; SALT_LEN];
        let m = build_transcript_m(&TranscriptInputs {
            binding: &binding,
            desktop_pin: &d_id.fingerprint(),
            laptop_pin: &l_id.fingerprint(),
            relay: &relay_addr,
        });
        let c = compute_commitment(m.as_slice(), &x, &salt);
        let f4 = encode_invite_frame(invite_text.as_str()).unwrap();

        let (_g_tx, g_rx) = watch::channel(true);
        let (l_handle, l_runner) = prepare_laptop_attempt(
            l_id.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: d_id.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: g_rx,
                timings: normal_timings(),
                rng: Arc::new(OsInteractiveRng::default()),
                reaches_here: false,
            },
        )
        .unwrap();
        let mut l_state = l_handle.subscribe_state();
        let (mut attacker, l_stream) = tokio::io::duplex(4096);
        let l_chan =
            InteractiveClientChannel::for_test(d_id.clone(), l_id.fingerprint(), binding.clone())
                .unwrap();
        let l_task =
            tokio::spawn(async move { l_runner.run_verified_channel(l_chan, l_stream).await });

        write_commitment_frame(&mut attacker, &c).await.unwrap();
        let mut f2 = [0_u8; FRAME_RESPONSE_LEN];
        attacker.read_exact(&mut f2).await.unwrap();
        write_opening_frame(&mut attacker, &x, &salt).await.unwrap();
        l_state
            .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
            .await
            .unwrap();

        attacker.write_all(f4.as_slice()).await.unwrap();
        attacker.flush().await.unwrap();
        assert_eq!(
            l_task.await.unwrap().unwrap_err(),
            LaptopCloseReason::ProtocolError
        );
    }

    // D. Out-of-order Frame 3 where Frame 1 is expected.
    {
        let (_g_tx, g_rx) = watch::channel(true);
        let (_l_handle, l_runner) = prepare_laptop_attempt(
            l_id.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: d_id.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: g_rx,
                timings: normal_timings(),
                rng: Arc::new(OsInteractiveRng::default()),
                reaches_here: false,
            },
        )
        .unwrap();
        let (mut attacker, l_stream) = tokio::io::duplex(4096);
        let l_chan = InteractiveClientChannel::for_test(d_id, l_id.fingerprint(), binding).unwrap();
        let l_task =
            tokio::spawn(async move { l_runner.run_verified_channel(l_chan, l_stream).await });
        attacker
            .write_all(&[FRAME_OPENING; FRAME_OPENING_LEN])
            .await
            .unwrap();
        attacker.flush().await.unwrap();
        assert_eq!(
            l_task.await.unwrap().unwrap_err(),
            LaptopCloseReason::ProtocolError
        );
    }
}

#[tokio::test]
async fn mismatched_pin_missing_relay_whitespace_and_v1_delivered_invites_are_rejected() {
    let (d_signer, l_signer, wrong_d_signer) = test_signers();
    let d_id = d_signer.identity().clone();
    let wrong_d_id = wrong_d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let selected_relay = relay("https://relay.example.com");
    let other_relay = "https://other.example.com";
    let binding = ChannelBinding::from_bytes([0x66; 32]);
    let x = [0x12; SHARE_LEN];
    let y = [0x34; SHARE_LEN];
    let salt = [0x56; SALT_LEN];

    let (_, wrong_pin_invite) =
        make_invite(wrong_d_id.fingerprint(), &[selected_relay.as_str()], 1);
    let (_, wrong_relay_invite) = make_invite(d_id.fingerprint(), &[other_relay], 2);

    let m = build_transcript_m(&TranscriptInputs {
        binding: &binding,
        desktop_pin: &d_id.fingerprint(),
        laptop_pin: &l_id.fingerprint(),
        relay: &selected_relay,
    });
    let c = compute_commitment(m.as_slice(), &x, &salt);
    let codes = derive_directional_codes(&x, &y);

    for (label, raw_frame4) in [
        (
            "wrong_serving_pin",
            encode_invite_frame(wrong_pin_invite.as_str())
                .unwrap()
                .as_slice()
                .to_vec(),
        ),
        (
            "missing_selected_relay",
            encode_invite_frame(wrong_relay_invite.as_str())
                .unwrap()
                .as_slice()
                .to_vec(),
        ),
        ("whitespace_padded_noncanonical", {
            let mut f = vec![FRAME_INVITE];
            let padded = format!(" {} ", wrong_pin_invite.as_str());
            f.extend_from_slice(&(padded.len() as u32).to_be_bytes());
            f.extend_from_slice(padded.as_bytes());
            f
        }),
        ("legacy_v1_invite", {
            let mut f = vec![FRAME_INVITE];
            let v1 = b"shaman-v1-eyJ3IjpbXX0";
            f.extend_from_slice(&(v1.len() as u32).to_be_bytes());
            f.extend_from_slice(v1);
            f
        }),
    ] {
        let (_g_tx, g_rx) = watch::channel(true);
        let rng = Arc::new(FixedRng { x, salt, y });
        let (l_handle, l_runner) = prepare_laptop_attempt(
            l_id.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: d_id.fingerprint(),
                selected_relay: selected_relay.clone(),
                gate: g_rx,
                timings: normal_timings(),
                rng,
                reaches_here: false,
            },
        )
        .unwrap();
        let mut l_state = l_handle.subscribe_state();
        let (mut attacker, l_stream) = tokio::io::duplex(4096);
        let l_chan =
            InteractiveClientChannel::for_test(d_id.clone(), l_id.fingerprint(), binding.clone())
                .unwrap();
        let l_task =
            tokio::spawn(async move { l_runner.run_verified_channel(l_chan, l_stream).await });

        write_commitment_frame(&mut attacker, &c).await.unwrap();
        let mut f2 = [0_u8; FRAME_RESPONSE_LEN];
        attacker.read_exact(&mut f2).await.unwrap();
        write_opening_frame(&mut attacker, &x, &salt).await.unwrap();
        l_state
            .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
            .await
            .unwrap();
        l_handle
            .submit_code(codes.d_to_l.grouped().as_str())
            .await
            .unwrap();
        l_state
            .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
            .await
            .unwrap();

        attacker.write_all(&raw_frame4).await.unwrap();
        attacker.flush().await.unwrap();
        assert_eq!(
            l_task.await.unwrap().unwrap_err(),
            LaptopCloseReason::InvalidDeliveredInvite,
            "case: {label}"
        );
    }
}

#[tokio::test]
async fn atomic_claim_across_offered_relays_lets_only_one_contender_win_and_blocks_non_owners() {
    let (d_signer, l1_signer, l2_signer) = test_signers();
    let r1 = relay("https://relay-a.example.com");
    let r2 = relay("https://relay-b.example.com");
    let (invite, invite_text) =
        make_invite(d_signer.fingerprint(), &[r1.as_str(), r2.as_str()], 0x91);

    let (_d_gate_tx, d_gate_rx) = watch::channel(true);
    let (_l_gate_tx, l_gate_rx) = watch::channel(true);
    let liveness = FakeLiveness::live(
        invite.token.clone(),
        Instant::now() + Duration::from_secs(600),
    );
    let coord = DesktopInteractiveCoordinator::new(d_signer.fingerprint(), d_gate_rx, liveness);

    let mut offered = BTreeSet::new();
    offered.insert(r1.clone());
    offered.insert(r2.clone());
    let owner = UiOwnerId::fresh();
    let d_handle = coord
        .open_attempt(DesktopAttemptSpec {
            owner,
            invite_text: invite_text.clone(),
            offered_relays: offered.clone(),
        })
        .unwrap();

    // No takeover or silent replacement!
    assert_eq!(
        coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text: invite_text.clone(),
                offered_relays: offered,
            })
            .unwrap_err(),
        OpenAttemptError::AttemptAlreadyOpen
    );

    let c1_chan = InteractiveServerChannel::for_test(
        d_signer.fingerprint(),
        l1_signer.identity().clone(),
        ChannelBinding::from_bytes([0x01; 32]),
    )
    .unwrap();
    let c2_chan = InteractiveServerChannel::for_test(
        d_signer.fingerprint(),
        l2_signer.identity().clone(),
        ChannelBinding::from_bytes([0x02; 32]),
    )
    .unwrap();

    let (d1_io, l1_io) = tokio::io::duplex(64 * 1024);
    let (d2_io, l2_io) = tokio::io::duplex(64 * 1024);

    let (l1_handle, l1_runner) = prepare_laptop_attempt(
        l1_signer.fingerprint(),
        LaptopInteractiveSpec {
            owner: UiOwnerId::fresh(),
            expected_serving_pin: d_signer.fingerprint(),
            selected_relay: r1.clone(),
            gate: l_gate_rx.clone(),
            timings: normal_timings(),
            rng: Arc::new(OsInteractiveRng::default()),
            reaches_here: false,
        },
    )
    .unwrap();
    let (l2_handle, l2_runner) = prepare_laptop_attempt(
        l2_signer.fingerprint(),
        LaptopInteractiveSpec {
            owner: UiOwnerId::fresh(),
            expected_serving_pin: d_signer.fingerprint(),
            selected_relay: r2.clone(),
            gate: l_gate_rx,
            timings: normal_timings(),
            rng: Arc::new(OsInteractiveRng::default()),
            reaches_here: false,
        },
    )
    .unwrap();

    let l1_chan = InteractiveClientChannel::for_test(
        d_signer.identity().clone(),
        l1_signer.fingerprint(),
        ChannelBinding::from_bytes([0x01; 32]),
    )
    .unwrap();
    let l2_chan = InteractiveClientChannel::for_test(
        d_signer.identity().clone(),
        l2_signer.fingerprint(),
        ChannelBinding::from_bytes([0x02; 32]),
    )
    .unwrap();

    let d1_task = tokio::spawn({
        let coord = coord.clone();
        let r1 = r1.clone();
        async move { coord.handle_verified_channel(r1, c1_chan, d1_io).await }
    });
    let d2_task = tokio::spawn({
        let coord = coord.clone();
        let r2 = r2.clone();
        async move { coord.handle_verified_channel(r2, c2_chan, d2_io).await }
    });
    let l1_task = tokio::spawn(async move { l1_runner.run_verified_channel(l1_chan, l1_io).await });
    let l2_task = tokio::spawn(async move { l2_runner.run_verified_channel(l2_chan, l2_io).await });

    let mut d_state = d_handle.subscribe_state();
    let (winner_relay, d_to_l) = match &*d_state
        .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
        .await
        .unwrap()
    {
        DesktopUiState::ShowingFirstCode {
            selected_relay,
            d_to_l_code,
            ..
        } => (selected_relay.clone(), d_to_l_code.as_str().to_owned()),
        _ => unreachable!(),
    };

    // Another attached client (non-owner) is rejected without disturbing live attempt!
    let bystander = UiOwnerId::fresh();
    assert_eq!(
        coord.submit_code_as(bystander, "2222-2222").await,
        Err(CodeSubmissionError::NotAttemptOwner)
    );
    assert_eq!(
        coord.cancel_as(bystander).await,
        Err(CodeSubmissionError::NotAttemptOwner)
    );

    let (win_l_handle, win_l_task, lose_d_task, lose_l_task, win_d_task) = if winner_relay == r1 {
        (l1_handle, l1_task, d2_task, l2_task, d1_task)
    } else {
        (l2_handle, l2_task, d1_task, l1_task, d2_task)
    };

    assert_eq!(
        lose_d_task.await.unwrap(),
        DesktopConnectionOutcome::RejectedWithoutSpending(DesktopRejectReason::AlreadyClaimed)
    );
    assert!(lose_l_task.await.unwrap().is_err());

    assert_eq!(
        win_l_handle.submit_code_as(bystander, &d_to_l).await,
        Err(CodeSubmissionError::NotAttemptOwner)
    );
    assert_eq!(
        win_l_handle.cancel_as(bystander),
        Err(CodeSubmissionError::NotAttemptOwner)
    );

    // Malformed entry stays local without spending attempt.
    assert_eq!(
        win_l_handle.submit_code("BAD").await,
        Err(CodeSubmissionError::Malformed(
            VerificationCodeError::WrongLength
        ))
    );

    let mut win_l_state = win_l_handle.subscribe_state();
    win_l_state
        .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
        .await
        .unwrap();
    win_l_handle.submit_code(&d_to_l).await.unwrap();
    let l_to_d = match &*win_l_state
        .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
        .await
        .unwrap()
    {
        LaptopUiState::ShowingSecondCode { l_to_d_code, .. } => l_to_d_code.as_str().to_owned(),
        _ => unreachable!(),
    };

    assert_eq!(
        d_handle.submit_code("0000-0000").await,
        Err(CodeSubmissionError::Malformed(
            VerificationCodeError::LookAlike
        ))
    );
    assert_eq!(
        d_handle.submit_code(&l_to_d).await,
        Ok(DesktopSubmitOutcome::Delivered)
    );
    assert_eq!(
        win_d_task.await.unwrap(),
        DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::Delivered)
    );
    assert_eq!(
        win_l_task.await.unwrap().unwrap().raw_text.as_str(),
        invite_text.as_str()
    );
}

#[tokio::test]
async fn immediate_disconnect_after_claim_spends_attempt_and_rejects_stale_contender() {
    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");
    let (invite, invite_text) = make_invite(d_id.fingerprint(), &[relay_addr.as_str()], 0x44);

    let (_g_tx, g_rx) = watch::channel(true);
    let liveness = FakeLiveness::live(invite.token, Instant::now() + Duration::from_secs(600));
    let coord = DesktopInteractiveCoordinator::new(d_id.fingerprint(), g_rx, liveness);
    let mut offered = BTreeSet::new();
    offered.insert(relay_addr.clone());
    let d_handle = coord
        .open_attempt(DesktopAttemptSpec {
            owner: UiOwnerId::fresh(),
            invite_text,
            offered_relays: offered,
        })
        .unwrap();

    let (d_io, l_io) = tokio::io::duplex(4096);
    drop(l_io);
    let d_chan = InteractiveServerChannel::for_test(
        d_id.fingerprint(),
        l_id.clone(),
        ChannelBinding::from_bytes([0xaa; 32]),
    )
    .unwrap();
    assert_eq!(
        coord
            .handle_verified_channel(relay_addr.clone(), d_chan, d_io)
            .await,
        DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::Disconnected)
    );
    assert_eq!(
        d_handle.state(),
        DesktopUiState::Closed {
            reason: DesktopCloseReason::Disconnected
        }
    );

    let (d_io2, _l_io2) = tokio::io::duplex(4096);
    let d_chan2 = InteractiveServerChannel::for_test(
        d_id.fingerprint(),
        l_id,
        ChannelBinding::from_bytes([0xbb; 32]),
    )
    .unwrap();
    assert_eq!(
        coord
            .handle_verified_channel(relay_addr, d_chan2, d_io2)
            .await,
        DesktopConnectionOutcome::RejectedWithoutSpending(DesktopRejectReason::NoLiveAttempt)
    );
}

#[tokio::test]
async fn partial_one_byte_reads_and_writes_succeed_and_mid_frame4_failure_reports_uncertain_delivery()
 {
    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");
    let binding = ChannelBinding::from_bytes([0x77; 32]);
    let (invite, invite_text) = make_invite(d_id.fingerprint(), &[relay_addr.as_str()], 0x88);

    // 1-byte-at-a-time stream succeeds cleanly across all 4 frames.
    {
        let (_dg, d_gate) = watch::channel(true);
        let (_lg, l_gate) = watch::channel(true);
        let liveness = FakeLiveness::live(
            invite.token.clone(),
            Instant::now() + Duration::from_secs(600),
        );
        let coord = DesktopInteractiveCoordinator::new(d_id.fingerprint(), d_gate, liveness);
        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let d_handle = coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text: invite_text.clone(),
                offered_relays: offered,
            })
            .unwrap();
        let (l_handle, l_runner) = prepare_laptop_attempt(
            l_id.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: d_id.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: l_gate,
                timings: normal_timings(),
                rng: Arc::new(OsInteractiveRng::default()),
                reaches_here: false,
            },
        )
        .unwrap();
        let (d_raw, l_raw) = tokio::io::duplex(64 * 1024);
        let d_chan =
            InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding.clone())
                .unwrap();
        let l_chan =
            InteractiveClientChannel::for_test(d_id.clone(), l_id.fingerprint(), binding.clone())
                .unwrap();
        let d_task = tokio::spawn({
            let coord = coord.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coord
                    .handle_verified_channel(relay_addr, d_chan, OneByteStream { inner: d_raw })
                    .await
            }
        });
        let l_task = tokio::spawn(async move {
            l_runner
                .run_verified_channel(l_chan, OneByteStream { inner: l_raw })
                .await
        });

        let mut d_state = d_handle.subscribe_state();
        let mut l_state = l_handle.subscribe_state();
        let d_to_l = match &*d_state
            .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
            .await
            .unwrap()
        {
            DesktopUiState::ShowingFirstCode { d_to_l_code, .. } => d_to_l_code.as_str().to_owned(),
            _ => unreachable!(),
        };
        l_state
            .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
            .await
            .unwrap();
        l_handle.submit_code(&d_to_l).await.unwrap();
        let l_to_d = match &*l_state
            .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
            .await
            .unwrap()
        {
            LaptopUiState::ShowingSecondCode { l_to_d_code, .. } => l_to_d_code.as_str().to_owned(),
            _ => unreachable!(),
        };
        assert_eq!(
            d_handle.submit_code(&l_to_d).await,
            Ok(DesktopSubmitOutcome::Delivered)
        );
        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::Delivered)
        );
        assert_eq!(
            l_task.await.unwrap().unwrap().raw_text.as_str(),
            invite_text.as_str()
        );
    }

    // Any write error once Frame 4 release begins (even on the very first write
    // call, since layered transports such as TlsStream may encrypt/transmit
    // bytes before returning Err) reports UncertainDelivery!
    for (extra_bytes_into_frame4, expected_submit, expected_close) in [
        (
            0usize,
            Ok(DesktopSubmitOutcome::UncertainDelivery),
            DesktopCloseReason::UncertainDelivery,
        ),
        (
            12usize,
            Ok(DesktopSubmitOutcome::UncertainDelivery),
            DesktopCloseReason::UncertainDelivery,
        ),
    ] {
        let (_dg, d_gate) = watch::channel(true);
        let (_lg, l_gate) = watch::channel(true);
        let liveness = FakeLiveness::live(
            invite.token.clone(),
            Instant::now() + Duration::from_secs(600),
        );
        let coord = DesktopInteractiveCoordinator::new(d_id.fingerprint(), d_gate, liveness);
        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let d_handle = coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text: invite_text.clone(),
                offered_relays: offered,
            })
            .unwrap();
        let (l_handle, l_runner) = prepare_laptop_attempt(
            l_id.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: d_id.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: l_gate,
                timings: normal_timings(),
                rng: Arc::new(OsInteractiveRng::default()),
                reaches_here: false,
            },
        )
        .unwrap();
        let (d_raw, l_raw) = tokio::io::duplex(64 * 1024);
        let failing_d = FailAfterBytesStream {
            inner: d_raw,
            remaining_allowed: FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN + extra_bytes_into_frame4,
            pause_on_byte: None,
            written: 0,
        };
        let d_chan =
            InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding.clone())
                .unwrap();
        let l_chan =
            InteractiveClientChannel::for_test(d_id.clone(), l_id.fingerprint(), binding.clone())
                .unwrap();
        let d_task = tokio::spawn({
            let coord = coord.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coord
                    .handle_verified_channel(relay_addr, d_chan, failing_d)
                    .await
            }
        });
        let l_task =
            tokio::spawn(async move { l_runner.run_verified_channel(l_chan, l_raw).await });

        let mut d_state = d_handle.subscribe_state();
        let mut l_state = l_handle.subscribe_state();
        let d_to_l = match &*d_state
            .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
            .await
            .unwrap()
        {
            DesktopUiState::ShowingFirstCode { d_to_l_code, .. } => d_to_l_code.as_str().to_owned(),
            _ => unreachable!(),
        };
        l_state
            .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
            .await
            .unwrap();
        l_handle.submit_code(&d_to_l).await.unwrap();
        let l_to_d = match &*l_state
            .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
            .await
            .unwrap()
        {
            LaptopUiState::ShowingSecondCode { l_to_d_code, .. } => l_to_d_code.as_str().to_owned(),
            _ => unreachable!(),
        };

        assert_eq!(d_handle.submit_code(&l_to_d).await, expected_submit);
        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::AttemptConcluded(expected_close)
        );
        assert_eq!(
            l_task.await.unwrap().unwrap_err(),
            LaptopCloseReason::Disconnected
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum AbortTrigger {
    Cancel,
    UiDrop,
    DisableSetting,
    InvalidateInvite,
    ExpireDeadline,
}

impl AbortTrigger {
    fn expected_desktop_reason(self) -> DesktopCloseReason {
        match self {
            Self::Cancel => DesktopCloseReason::Cancelled,
            Self::UiDrop => DesktopCloseReason::UiClosed,
            Self::DisableSetting => DesktopCloseReason::FeatureDisabled,
            Self::InvalidateInvite => DesktopCloseReason::InviteInvalidated,
            Self::ExpireDeadline => DesktopCloseReason::TimedOut,
        }
    }
}

#[tokio::test]
async fn desktop_abort_triggers_work_at_every_transition_with_zero_invite_bytes_before_release() {
    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");
    let binding = ChannelBinding::from_bytes([0x55; 32]);
    let (invite, invite_text) = make_invite(d_id.fingerprint(), &[relay_addr.as_str()], 0xaa);

    for trigger in [
        AbortTrigger::Cancel,
        AbortTrigger::UiDrop,
        AbortTrigger::DisableSetting,
        AbortTrigger::InvalidateInvite,
        AbortTrigger::ExpireDeadline,
    ] {
        // Transition 1: While AwaitingPeer.
        {
            let (g_tx, g_rx) = watch::channel(true);
            let ttl = if matches!(trigger, AbortTrigger::ExpireDeadline) {
                Duration::from_millis(25)
            } else {
                Duration::from_secs(60)
            };
            let liveness = FakeLiveness::live(invite.token.clone(), Instant::now() + ttl);
            let coord = DesktopInteractiveCoordinator::with_timings_and_rng(
                d_id.fingerprint(),
                g_rx,
                liveness.clone(),
                normal_timings(),
                Arc::new(OsInteractiveRng::default()),
            );
            let mut offered = BTreeSet::new();
            offered.insert(relay_addr.clone());
            let handle = coord
                .open_attempt(DesktopAttemptSpec {
                    owner: UiOwnerId::fresh(),
                    invite_text: invite_text.clone(),
                    offered_relays: offered,
                })
                .unwrap();
            let mut state_rx = handle.subscribe_state();

            match trigger {
                AbortTrigger::Cancel => {
                    assert_eq!(handle.cancel().await, CancelOutcome::CancelledBeforeRelease);
                }
                AbortTrigger::UiDrop => drop(handle),
                AbortTrigger::DisableSetting => g_tx.send(false).unwrap(),
                AbortTrigger::InvalidateInvite => liveness.invalidate(),
                AbortTrigger::ExpireDeadline => {}
            }
            let expected = trigger.expected_desktop_reason();
            state_rx
                .wait_for(|s| matches!(s, DesktopUiState::Closed { reason } if *reason == expected))
                .await
                .expect("closed on AwaitingPeer trigger");
        }

        // Transition 2: During Handshaking (waiting for Frame 2 from L).
        {
            let (g_tx, g_rx) = watch::channel(true);
            let timings = if matches!(trigger, AbortTrigger::ExpireDeadline) {
                short_expiry_timings()
            } else {
                normal_timings()
            };
            let liveness = FakeLiveness::live(
                invite.token.clone(),
                Instant::now() + Duration::from_secs(60),
            );
            let coord = DesktopInteractiveCoordinator::with_timings_and_rng(
                d_id.fingerprint(),
                g_rx,
                liveness.clone(),
                timings,
                Arc::new(OsInteractiveRng::default()),
            );
            let mut offered = BTreeSet::new();
            offered.insert(relay_addr.clone());
            let handle = coord
                .open_attempt(DesktopAttemptSpec {
                    owner: UiOwnerId::fresh(),
                    invite_text: invite_text.clone(),
                    offered_relays: offered,
                })
                .unwrap();
            let (d_raw, mut silent_l) = tokio::io::duplex(4096);
            let (d_stream, d_written) = RecordingStream::new(d_raw);
            let d_chan = InteractiveServerChannel::for_test(
                d_id.fingerprint(),
                l_id.clone(),
                binding.clone(),
            )
            .unwrap();
            let d_task = tokio::spawn({
                let coord = coord.clone();
                let relay_addr = relay_addr.clone();
                async move {
                    coord
                        .handle_verified_channel(relay_addr, d_chan, d_stream)
                        .await
                }
            });

            let mut f1 = [0_u8; FRAME_COMMITMENT_LEN];
            silent_l.read_exact(&mut f1).await.unwrap();

            match trigger {
                AbortTrigger::Cancel => {
                    assert_eq!(handle.cancel().await, CancelOutcome::CancelledBeforeRelease);
                }
                AbortTrigger::UiDrop => drop(handle),
                AbortTrigger::DisableSetting => g_tx.send(false).unwrap(),
                AbortTrigger::InvalidateInvite => liveness.invalidate(),
                AbortTrigger::ExpireDeadline => {}
            }
            assert_eq!(
                d_task.await.unwrap(),
                DesktopConnectionOutcome::AttemptConcluded(trigger.expected_desktop_reason())
            );
            assert_eq!(d_written.lock().unwrap().len(), FRAME_COMMITMENT_LEN);
        }

        // Transition 3: During ShowingFirstCode (waiting for L -> D entry).
        {
            let (g_tx, g_rx) = watch::channel(true);
            let ttl = if matches!(trigger, AbortTrigger::ExpireDeadline) {
                Duration::from_millis(35)
            } else {
                Duration::from_secs(60)
            };
            let liveness = FakeLiveness::live(invite.token.clone(), Instant::now() + ttl);
            let coord = DesktopInteractiveCoordinator::with_timings_and_rng(
                d_id.fingerprint(),
                g_rx,
                liveness.clone(),
                normal_timings(),
                Arc::new(OsInteractiveRng::default()),
            );
            let mut offered = BTreeSet::new();
            offered.insert(relay_addr.clone());
            let handle = coord
                .open_attempt(DesktopAttemptSpec {
                    owner: UiOwnerId::fresh(),
                    invite_text: invite_text.clone(),
                    offered_relays: offered,
                })
                .unwrap();
            let mut d_state = handle.subscribe_state();
            let (d_raw, mut l_peer) = tokio::io::duplex(4096);
            let (d_stream, d_written) = RecordingStream::new(d_raw);
            let d_chan = InteractiveServerChannel::for_test(
                d_id.fingerprint(),
                l_id.clone(),
                binding.clone(),
            )
            .unwrap();
            let d_task = tokio::spawn({
                let coord = coord.clone();
                let relay_addr = relay_addr.clone();
                async move {
                    coord
                        .handle_verified_channel(relay_addr, d_chan, d_stream)
                        .await
                }
            });

            let mut f1 = [0_u8; FRAME_COMMITMENT_LEN];
            l_peer.read_exact(&mut f1).await.unwrap();
            write_response_frame(&mut l_peer, &[0x22; SHARE_LEN])
                .await
                .unwrap();
            let mut f3 = [0_u8; FRAME_OPENING_LEN];
            l_peer.read_exact(&mut f3).await.unwrap();
            d_state
                .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
                .await
                .unwrap();

            match trigger {
                AbortTrigger::Cancel => {
                    assert_eq!(handle.cancel().await, CancelOutcome::CancelledBeforeRelease);
                }
                AbortTrigger::UiDrop => drop(handle),
                AbortTrigger::DisableSetting => g_tx.send(false).unwrap(),
                AbortTrigger::InvalidateInvite => liveness.invalidate(),
                AbortTrigger::ExpireDeadline => {}
            }
            assert_eq!(
                d_task.await.unwrap(),
                DesktopConnectionOutcome::AttemptConcluded(trigger.expected_desktop_reason())
            );
            assert_eq!(
                d_written.lock().unwrap().len(),
                FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN
            );
        }
    }

    // Transition 4: Racing Cancel / Disable / Invalidation AFTER first byte of Frame 4 left -> UncertainDelivery!
    for mid_release_trigger in [
        AbortTrigger::Cancel,
        AbortTrigger::DisableSetting,
        AbortTrigger::InvalidateInvite,
    ] {
        let (g_tx, g_rx) = watch::channel(true);
        let liveness = FakeLiveness::live(
            invite.token.clone(),
            Instant::now() + Duration::from_secs(60),
        );
        let x = [0x01; SHARE_LEN];
        let y = [0x02; SHARE_LEN];
        let salt = [0x03; SALT_LEN];
        let codes = derive_directional_codes(&x, &y);
        let coord = DesktopInteractiveCoordinator::with_timings_and_rng(
            d_id.fingerprint(),
            g_rx,
            liveness.clone(),
            normal_timings(),
            Arc::new(FixedRng { x, salt, y }),
        );
        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let handle = coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text: invite_text.clone(),
                offered_relays: offered,
            })
            .unwrap();
        let mut d_state = handle.subscribe_state();

        let reached = Arc::new(Notify::new());
        let (d_raw, mut l_peer) = tokio::io::duplex(4096);
        let paused_stream = FailAfterBytesStream {
            inner: d_raw,
            remaining_allowed: usize::MAX,
            pause_on_byte: Some((
                FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN + 4,
                reached.clone(),
            )),
            written: 0,
        };
        let d_chan =
            InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding.clone())
                .unwrap();
        let d_task = tokio::spawn({
            let coord = coord.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coord
                    .handle_verified_channel(relay_addr, d_chan, paused_stream)
                    .await
            }
        });

        let mut f1 = [0_u8; FRAME_COMMITMENT_LEN];
        l_peer.read_exact(&mut f1).await.unwrap();
        write_response_frame(&mut l_peer, &y).await.unwrap();
        let mut f3 = [0_u8; FRAME_OPENING_LEN];
        l_peer.read_exact(&mut f3).await.unwrap();
        d_state
            .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
            .await
            .unwrap();

        let l_to_d = codes.l_to_d.grouped().as_str().to_owned();
        let submit_task = {
            let coord = coord.clone();
            let owner = handle.owner_id();
            tokio::spawn(async move { coord.submit_code_as(owner, &l_to_d).await })
        };

        reached.notified().await;

        match mid_release_trigger {
            AbortTrigger::Cancel => {
                assert_eq!(handle.cancel().await, CancelOutcome::UncertainDelivery);
            }
            AbortTrigger::DisableSetting => g_tx.send(false).unwrap(),
            AbortTrigger::InvalidateInvite => liveness.invalidate(),
            _ => unreachable!(),
        }

        assert_eq!(
            submit_task.await.unwrap(),
            Ok(DesktopSubmitOutcome::UncertainDelivery)
        );
        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::UncertainDelivery)
        );
    }
}

#[tokio::test]
async fn laptop_abort_triggers_work_at_every_transition_with_zero_acceptance() {
    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");
    let binding = ChannelBinding::from_bytes([0x88; 32]);
    let x = [0x15; SHARE_LEN];
    let y = [0x25; SHARE_LEN];
    let salt = [0x35; SALT_LEN];
    let m = build_transcript_m(&TranscriptInputs {
        binding: &binding,
        desktop_pin: &d_id.fingerprint(),
        laptop_pin: &l_id.fingerprint(),
        relay: &relay_addr,
    });
    let c = compute_commitment(m.as_slice(), &x, &salt);
    let codes = derive_directional_codes(&x, &y);

    {
        let (_g_tx, g_rx) = watch::channel(false);
        assert_eq!(
            prepare_laptop_attempt(
                l_id.fingerprint(),
                LaptopInteractiveSpec {
                    owner: UiOwnerId::fresh(),
                    expected_serving_pin: d_id.fingerprint(),
                    selected_relay: relay_addr.clone(),
                    gate: g_rx,
                    timings: normal_timings(),
                    rng: Arc::new(OsInteractiveRng::default()),
                    reaches_here: false,
                }
            )
            .unwrap_err(),
            LaptopStartError::FeatureDisabled
        );
    }

    for (trigger_kind, expected_reason) in [
        ("cancel", LaptopCloseReason::Cancelled),
        ("ui_drop", LaptopCloseReason::UiClosed),
        ("disable", LaptopCloseReason::FeatureDisabled),
        ("expire", LaptopCloseReason::TimedOut),
    ] {
        let timings = if trigger_kind == "expire" {
            short_expiry_timings()
        } else {
            normal_timings()
        };

        // Transition 1: Waiting for Frame 1.
        {
            let (g_tx, g_rx) = watch::channel(true);
            let (handle, runner) = prepare_laptop_attempt(
                l_id.fingerprint(),
                LaptopInteractiveSpec {
                    owner: UiOwnerId::fresh(),
                    expected_serving_pin: d_id.fingerprint(),
                    selected_relay: relay_addr.clone(),
                    gate: g_rx,
                    timings,
                    rng: Arc::new(FixedRng { x, salt, y }),
                    reaches_here: false,
                },
            )
            .unwrap();
            let (_d_silent, l_stream) = tokio::io::duplex(4096);
            let l_chan = InteractiveClientChannel::for_test(
                d_id.clone(),
                l_id.fingerprint(),
                binding.clone(),
            )
            .unwrap();
            let task =
                tokio::spawn(async move { runner.run_verified_channel(l_chan, l_stream).await });
            tokio::task::yield_now().await;
            match trigger_kind {
                "cancel" => handle.cancel(),
                "ui_drop" => drop(handle),
                "disable" => g_tx.send(false).unwrap(),
                "expire" => {}
                _ => unreachable!(),
            }
            assert_eq!(task.await.unwrap().unwrap_err(), expected_reason);
        }

        // Transition 2: Waiting for user D -> L entry (AwaitingFirstCode).
        {
            let (g_tx, g_rx) = watch::channel(true);
            let (handle, runner) = prepare_laptop_attempt(
                l_id.fingerprint(),
                LaptopInteractiveSpec {
                    owner: UiOwnerId::fresh(),
                    expected_serving_pin: d_id.fingerprint(),
                    selected_relay: relay_addr.clone(),
                    gate: g_rx,
                    timings,
                    rng: Arc::new(FixedRng { x, salt, y }),
                    reaches_here: false,
                },
            )
            .unwrap();
            let mut l_state = handle.subscribe_state();
            let (mut d_peer, l_stream) = tokio::io::duplex(4096);
            let l_chan = InteractiveClientChannel::for_test(
                d_id.clone(),
                l_id.fingerprint(),
                binding.clone(),
            )
            .unwrap();
            let task =
                tokio::spawn(async move { runner.run_verified_channel(l_chan, l_stream).await });

            write_commitment_frame(&mut d_peer, &c).await.unwrap();
            let mut f2 = [0_u8; FRAME_RESPONSE_LEN];
            d_peer.read_exact(&mut f2).await.unwrap();
            write_opening_frame(&mut d_peer, &x, &salt).await.unwrap();
            l_state
                .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
                .await
                .unwrap();

            match trigger_kind {
                "cancel" => handle.cancel(),
                "ui_drop" => drop(handle),
                "disable" => g_tx.send(false).unwrap(),
                "expire" => {}
                _ => unreachable!(),
            }
            assert_eq!(task.await.unwrap().unwrap_err(), expected_reason);
        }

        // Transition 3: Waiting for Frame 4 (ShowingSecondCode).
        {
            let (g_tx, g_rx) = watch::channel(true);
            let (handle, runner) = prepare_laptop_attempt(
                l_id.fingerprint(),
                LaptopInteractiveSpec {
                    owner: UiOwnerId::fresh(),
                    expected_serving_pin: d_id.fingerprint(),
                    selected_relay: relay_addr.clone(),
                    gate: g_rx,
                    timings,
                    rng: Arc::new(FixedRng { x, salt, y }),
                    reaches_here: false,
                },
            )
            .unwrap();
            let mut l_state = handle.subscribe_state();
            let (mut d_peer, l_stream) = tokio::io::duplex(4096);
            let l_chan = InteractiveClientChannel::for_test(
                d_id.clone(),
                l_id.fingerprint(),
                binding.clone(),
            )
            .unwrap();
            let task =
                tokio::spawn(async move { runner.run_verified_channel(l_chan, l_stream).await });

            write_commitment_frame(&mut d_peer, &c).await.unwrap();
            let mut f2 = [0_u8; FRAME_RESPONSE_LEN];
            d_peer.read_exact(&mut f2).await.unwrap();
            write_opening_frame(&mut d_peer, &x, &salt).await.unwrap();
            l_state
                .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
                .await
                .unwrap();
            handle
                .submit_code(codes.d_to_l.grouped().as_str())
                .await
                .unwrap();
            l_state
                .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
                .await
                .unwrap();

            match trigger_kind {
                "cancel" => handle.cancel(),
                "ui_drop" => drop(handle),
                "disable" => g_tx.send(false).unwrap(),
                "expire" => {}
                _ => unreachable!(),
            }
            assert_eq!(task.await.unwrap().unwrap_err(), expected_reason);
        }
    }
}

#[tokio::test]
async fn wrong_well_formed_code_immediately_spends_attempt_and_leaves_invite_usable_on_reopen() {
    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");
    let binding = ChannelBinding::from_bytes([0xab; 32]);
    let (invite, invite_text) = make_invite(d_id.fingerprint(), &[relay_addr.as_str()], 0xcd);
    let x = [0x00; SHARE_LEN];
    let y = [0x00; SHARE_LEN]; // both codes are 2222-2222
    let salt = [0x01; SALT_LEN];

    let (_dg, d_gate) = watch::channel(true);
    let (_lg, l_gate) = watch::channel(true);
    let liveness = FakeLiveness::live(
        invite.token.clone(),
        Instant::now() + Duration::from_secs(600),
    );
    let coord = DesktopInteractiveCoordinator::with_timings_and_rng(
        d_id.fingerprint(),
        d_gate,
        liveness.clone(),
        normal_timings(),
        Arc::new(FixedRng { x, salt, y }),
    );

    let mut offered = BTreeSet::new();
    offered.insert(relay_addr.clone());
    let d_handle = coord
        .open_attempt(DesktopAttemptSpec {
            owner: UiOwnerId::fresh(),
            invite_text: invite_text.clone(),
            offered_relays: offered.clone(),
        })
        .unwrap();
    let (l_handle, l_runner) = prepare_laptop_attempt(
        l_id.fingerprint(),
        LaptopInteractiveSpec {
            owner: UiOwnerId::fresh(),
            expected_serving_pin: d_id.fingerprint(),
            selected_relay: relay_addr.clone(),
            gate: l_gate.clone(),
            timings: normal_timings(),
            rng: Arc::new(FixedRng { x, salt, y }),
            reaches_here: false,
        },
    )
    .unwrap();
    let (d_raw, l_raw) = tokio::io::duplex(4096);
    let (d_stream, d_written) = RecordingStream::new(d_raw);
    let d_chan =
        InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding.clone())
            .unwrap();
    let l_chan =
        InteractiveClientChannel::for_test(d_id.clone(), l_id.fingerprint(), binding.clone())
            .unwrap();
    let d_task = tokio::spawn({
        let coord = coord.clone();
        let relay_addr = relay_addr.clone();
        async move {
            coord
                .handle_verified_channel(relay_addr, d_chan, d_stream)
                .await
        }
    });
    let l_task = tokio::spawn(async move { l_runner.run_verified_channel(l_chan, l_raw).await });

    let mut d_state = d_handle.subscribe_state();
    let mut l_state = l_handle.subscribe_state();
    d_state
        .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
        .await
        .unwrap();
    l_state
        .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
        .await
        .unwrap();

    // Wrong code on L immediately terminates attempt.
    assert_eq!(
        l_handle.submit_code("ZZZZ-ZZZZ").await,
        Err(CodeSubmissionError::WrongCode)
    );
    assert_eq!(
        l_task.await.unwrap().unwrap_err(),
        LaptopCloseReason::WrongCode
    );
    assert_eq!(
        d_task.await.unwrap(),
        DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::Disconnected)
    );
    assert_eq!(
        d_written.lock().unwrap().len(),
        FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN
    );
    drop(d_handle);

    // Reopen fresh attempt on same invite and test wrong code on D.
    let d_handle2 = coord
        .open_attempt(DesktopAttemptSpec {
            owner: UiOwnerId::fresh(),
            invite_text: invite_text.clone(),
            offered_relays: offered,
        })
        .unwrap();
    let (l_handle2, l_runner2) = prepare_laptop_attempt(
        l_id.fingerprint(),
        LaptopInteractiveSpec {
            owner: UiOwnerId::fresh(),
            expected_serving_pin: d_id.fingerprint(),
            selected_relay: relay_addr.clone(),
            gate: l_gate,
            timings: normal_timings(),
            rng: Arc::new(FixedRng { x, salt, y }),
            reaches_here: false,
        },
    )
    .unwrap();
    let (d_raw2, l_raw2) = tokio::io::duplex(4096);
    let (d_stream2, d_written2) = RecordingStream::new(d_raw2);
    let d_chan2 =
        InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding.clone())
            .unwrap();
    let l_chan2 = InteractiveClientChannel::for_test(d_id, l_id.fingerprint(), binding).unwrap();
    let d_task2 = tokio::spawn({
        let coord = coord.clone();
        let relay_addr = relay_addr.clone();
        async move {
            coord
                .handle_verified_channel(relay_addr, d_chan2, d_stream2)
                .await
        }
    });
    let l_task2 =
        tokio::spawn(async move { l_runner2.run_verified_channel(l_chan2, l_raw2).await });

    let mut d_state2 = d_handle2.subscribe_state();
    let mut l_state2 = l_handle2.subscribe_state();
    d_state2
        .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
        .await
        .unwrap();
    l_state2
        .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
        .await
        .unwrap();
    l_handle2.submit_code("2222-2222").await.unwrap();
    l_state2
        .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
        .await
        .unwrap();

    assert_eq!(
        d_handle2.submit_code("ZZZZ-ZZZZ").await,
        Err(CodeSubmissionError::WrongCode)
    );
    assert_eq!(
        d_task2.await.unwrap(),
        DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::WrongCode)
    );
    assert_eq!(
        d_written2.lock().unwrap().len(),
        FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN
    );
    assert_eq!(
        l_task2.await.unwrap().unwrap_err(),
        LaptopCloseReason::Disconnected
    );
    assert!(
        liveness
            .outstanding_expiry(&invite.token, Instant::now())
            .is_some()
    );
}

/// Transport wrapper used to pause or count writes on the underlying stream
/// beneath a real `tokio_rustls::TlsStream`.
struct GatedTlsTransport<S> {
    inner: S,
    gate_enabled: Arc<AtomicBool>,
    allow_after_gate: Arc<AtomicUsize>,
    bytes_written: Arc<AtomicUsize>,
    hit_pause: Arc<Notify>,
}

impl<S: AsyncRead + Unpin> AsyncRead for GatedTlsTransport<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for GatedTlsTransport<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.gate_enabled.load(Ordering::Acquire) {
            let allowed = self.allow_after_gate.load(Ordering::Acquire);
            if allowed == 0 {
                self.hit_pause.notify_one();
                return Poll::Pending;
            }
            let take = buf.len().min(allowed);
            match Pin::new(&mut self.inner).poll_write(cx, &buf[..take]) {
                Poll::Ready(Ok(n)) => {
                    self.allow_after_gate.fetch_sub(n, Ordering::AcqRel);
                    self.bytes_written.fetch_add(n, Ordering::AcqRel);
                    Poll::Ready(Ok(n))
                }
                other => other,
            }
        } else {
            match Pin::new(&mut self.inner).poll_write(cx, buf) {
                Poll::Ready(Ok(n)) => {
                    self.bytes_written.fetch_add(n, Ordering::AcqRel);
                    Poll::Ready(Ok(n))
                }
                other => other,
            }
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn mid_release_abort_over_real_tls_stream_reports_uncertain_delivery_and_never_flushes_frame4()
 {
    let (d_signer, l_signer, _) = test_signers();
    let relay_addr = relay("https://relay.example.com");
    let (invite, invite_text) = make_invite(d_signer.fingerprint(), &[relay_addr.as_str()], 0xee);

    // Test both 0 ciphertext bytes written (Frame 4 buffered inside rustls
    // ServerConnection) and partial (4 ciphertext bytes written) over a real
    // tokio_rustls::TlsStream.
    for allow_ciphertext_bytes in [0usize, 4usize] {
        let (_dg, d_gate) = watch::channel(true);
        let (_lg, l_gate) = watch::channel(true);
        let liveness = FakeLiveness::live(
            invite.token.clone(),
            Instant::now() + Duration::from_secs(600),
        );
        let coord = DesktopInteractiveCoordinator::with_timings_and_rng(
            d_signer.fingerprint(),
            d_gate,
            liveness,
            normal_timings(),
            Arc::new(OsInteractiveRng::default()),
        );
        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let d_handle = coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text: invite_text.clone(),
                offered_relays: offered,
            })
            .unwrap();
        let (l_handle, l_runner) = prepare_laptop_attempt(
            l_signer.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: d_signer.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: l_gate,
                timings: normal_timings(),
                rng: Arc::new(OsInteractiveRng::default()),
                reaches_here: false,
            },
        )
        .unwrap();

        let (d_raw, l_raw) = tokio::io::duplex(64 * 1024);
        let gate_enabled = Arc::new(AtomicBool::new(false));
        let allow_after_gate = Arc::new(AtomicUsize::new(allow_ciphertext_bytes));
        let bytes_written = Arc::new(AtomicUsize::new(0));
        let hit_pause = Arc::new(Notify::new());
        let gated_d = GatedTlsTransport {
            inner: d_raw,
            gate_enabled: gate_enabled.clone(),
            allow_after_gate: allow_after_gate.clone(),
            bytes_written: bytes_written.clone(),
            hit_pause: hit_pause.clone(),
        };

        let d_task = tokio::spawn({
            let coord = coord.clone();
            let d_signer = d_signer.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coord
                    .accept_tls_stream(&d_signer, relay_addr, gated_d)
                    .await
            }
        });
        let l_task = tokio::spawn({
            let l_signer = l_signer.clone();
            async move { l_runner.run_over_stream(&l_signer, l_raw).await }
        });

        let mut d_state = d_handle.subscribe_state();
        let mut l_state = l_handle.subscribe_state();
        let d_to_l = match &*d_state
            .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
            .await
            .unwrap()
        {
            DesktopUiState::ShowingFirstCode { d_to_l_code, .. } => d_to_l_code.as_str().to_owned(),
            _ => unreachable!(),
        };
        l_state
            .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
            .await
            .unwrap();
        l_handle.submit_code(&d_to_l).await.unwrap();
        let l_to_d = match &*l_state
            .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
            .await
            .unwrap()
        {
            LaptopUiState::ShowingSecondCode { l_to_d_code, .. } => l_to_d_code.as_str().to_owned(),
            _ => unreachable!(),
        };

        // Arm the transport gate right before D submits L -> D so Frame 4
        // stalls inside TlsStream::poll_write after at most
        // `allow_ciphertext_bytes` ciphertext bytes reach the wire.
        let bytes_before_frame4 = bytes_written.load(Ordering::Acquire);
        gate_enabled.store(true, Ordering::Release);

        let submit_task = {
            let coord = coord.clone();
            let owner = d_handle.owner_id();
            tokio::spawn(async move { coord.submit_code_as(owner, &l_to_d).await })
        };

        hit_pause.notified().await;
        let bytes_at_abort = bytes_written.load(Ordering::Acquire);
        assert_eq!(bytes_at_abort, bytes_before_frame4 + allow_ciphertext_bytes);

        // Re-open the gate right BEFORE cancelling: if handle_verified_channel
        // wrongly called `stream.shutdown().await`, rustls would flush the
        // buffered Frame 4 ciphertext onto the wire!
        gate_enabled.store(false, Ordering::Release);

        assert_eq!(d_handle.cancel().await, CancelOutcome::UncertainDelivery);
        assert_eq!(
            submit_task.await.unwrap(),
            Ok(DesktopSubmitOutcome::UncertainDelivery)
        );
        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::UncertainDelivery)
        );
        assert_eq!(
            bytes_written.load(Ordering::Acquire),
            bytes_at_abort,
            "aborting mid-release over TlsStream must drop without flushing buffered Frame 4 ciphertext"
        );
        assert_eq!(
            l_task.await.unwrap().unwrap_err(),
            LaptopCloseReason::Disconnected
        );
    }
}

#[tokio::test]
async fn submit_code_rejected_during_handshaking_and_releasing() {
    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");
    let binding = ChannelBinding::from_bytes([0x66; 32]);
    let (invite, invite_text) = make_invite(d_id.fingerprint(), &[relay_addr.as_str()], 0x77);
    let x = [0x01; SHARE_LEN];
    let y = [0x02; SHARE_LEN];
    let salt = [0x03; SALT_LEN];
    let codes = derive_directional_codes(&x, &y);

    let (_dg, d_gate) = watch::channel(true);
    let (_lg, l_gate) = watch::channel(true);
    let liveness = FakeLiveness::live(
        invite.token.clone(),
        Instant::now() + Duration::from_secs(600),
    );
    let coord = DesktopInteractiveCoordinator::with_timings_and_rng(
        d_id.fingerprint(),
        d_gate,
        liveness,
        normal_timings(),
        Arc::new(FixedRng { x, salt, y }),
    );
    let mut offered = BTreeSet::new();
    offered.insert(relay_addr.clone());
    let d_handle = coord
        .open_attempt(DesktopAttemptSpec {
            owner: UiOwnerId::fresh(),
            invite_text,
            offered_relays: offered,
        })
        .unwrap();
    let mut d_state = d_handle.subscribe_state();

    // 1. L in Handshaking rejects submit_code with NotAwaitingCode.
    {
        let (l_handle, l_runner) = prepare_laptop_attempt(
            l_id.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: d_id.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: l_gate.clone(),
                timings: normal_timings(),
                rng: Arc::new(FixedRng { x, salt, y }),
                reaches_here: false,
            },
        )
        .unwrap();
        let (_silent_d, l_raw) = tokio::io::duplex(4096);
        let l_chan =
            InteractiveClientChannel::for_test(d_id.clone(), l_id.fingerprint(), binding.clone())
                .unwrap();
        let l_task =
            tokio::spawn(async move { l_runner.run_verified_channel(l_chan, l_raw).await });
        assert!(matches!(
            l_handle.state(),
            LaptopUiState::Handshaking { .. }
        ));
        assert_eq!(
            l_handle.submit_code("2222-2222").await,
            Err(CodeSubmissionError::NotAwaitingCode)
        );
        l_handle.cancel();
        assert_eq!(
            l_task.await.unwrap().unwrap_err(),
            LaptopCloseReason::Cancelled
        );
    }

    // 2. D in Handshaking rejects submit_code with NotAwaitingCode, then D in
    //    Releasing also rejects a concurrent/second submit_code with NotAwaitingCode!
    let reached = Arc::new(Notify::new());
    let (d_raw, mut l_peer) = tokio::io::duplex(4096);
    let paused_stream = FailAfterBytesStream {
        inner: d_raw,
        remaining_allowed: usize::MAX,
        pause_on_byte: Some((
            FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN + 4,
            reached.clone(),
        )),
        written: 0,
    };
    let d_chan =
        InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding).unwrap();
    let d_task = tokio::spawn({
        let coord = coord.clone();
        let relay_addr = relay_addr.clone();
        async move {
            coord
                .handle_verified_channel(relay_addr, d_chan, paused_stream)
                .await
        }
    });

    let mut f1 = [0_u8; FRAME_COMMITMENT_LEN];
    l_peer.read_exact(&mut f1).await.unwrap();
    d_state
        .wait_for(|s| matches!(s, DesktopUiState::Handshaking { .. }))
        .await
        .unwrap();
    assert_eq!(
        d_handle.submit_code("2222-2222").await,
        Err(CodeSubmissionError::NotAwaitingCode)
    );

    // Advance D to ShowingFirstCode, submit correct code, pause inside Releasing.
    write_response_frame(&mut l_peer, &y).await.unwrap();
    let mut f3 = [0_u8; FRAME_OPENING_LEN];
    l_peer.read_exact(&mut f3).await.unwrap();
    d_state
        .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
        .await
        .unwrap();

    let l_to_d = codes.l_to_d.grouped().as_str().to_owned();
    let submit_task = {
        let coord = coord.clone();
        let owner = d_handle.owner_id();
        tokio::spawn(async move { coord.submit_code_as(owner, &l_to_d).await })
    };
    reached.notified().await;

    // While D is Releasing, another submit_code MUST immediately return NotAwaitingCode.
    assert_eq!(
        d_handle.submit_code("2222-2222").await,
        Err(CodeSubmissionError::NotAwaitingCode)
    );
    assert_eq!(
        coord.submit_code_as(d_handle.owner_id(), "ZZZZ-ZZZZ").await,
        Err(CodeSubmissionError::NotAwaitingCode)
    );

    assert_eq!(d_handle.cancel().await, CancelOutcome::UncertainDelivery);
    assert_eq!(
        submit_task.await.unwrap(),
        Ok(DesktopSubmitOutcome::UncertainDelivery)
    );
    assert_eq!(
        d_task.await.unwrap(),
        DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::UncertainDelivery)
    );
}

#[tokio::test]
async fn dropping_claimed_handle_verified_channel_unblocks_cancel_and_clears_slot() {
    let (d_signer, l_signer, _) = test_signers();
    let d_id = d_signer.identity().clone();
    let l_id = l_signer.identity().clone();
    let relay_addr = relay("https://relay.example.com");
    let binding = ChannelBinding::from_bytes([0x99; 32]);
    let (invite, invite_text) = make_invite(d_id.fingerprint(), &[relay_addr.as_str()], 0x9a);
    let x = [0x01; SHARE_LEN];
    let y = [0x02; SHARE_LEN];
    let salt = [0x03; SALT_LEN];
    let codes = derive_directional_codes(&x, &y);

    let (_dg, d_gate) = watch::channel(true);
    let liveness = FakeLiveness::live(
        invite.token.clone(),
        Instant::now() + Duration::from_secs(600),
    );
    let coord = DesktopInteractiveCoordinator::with_timings_and_rng(
        d_id.fingerprint(),
        d_gate,
        liveness,
        normal_timings(),
        Arc::new(FixedRng { x, salt, y }),
    );
    let mut offered = BTreeSet::new();
    offered.insert(relay_addr.clone());

    // Case 1: Abort task during ShowingFirstCode -> Disconnected, slot cleared, cancel returns cleanly.
    {
        let d_handle = coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text: invite_text.clone(),
                offered_relays: offered.clone(),
            })
            .unwrap();
        let mut d_state = d_handle.subscribe_state();
        let (d_raw, mut l_peer) = tokio::io::duplex(4096);
        let d_chan =
            InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding.clone())
                .unwrap();
        let d_task = tokio::spawn({
            let coord = coord.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coord
                    .handle_verified_channel(relay_addr, d_chan, d_raw)
                    .await
            }
        });
        let mut f1 = [0_u8; FRAME_COMMITMENT_LEN];
        l_peer.read_exact(&mut f1).await.unwrap();
        write_response_frame(&mut l_peer, &y).await.unwrap();
        let mut f3 = [0_u8; FRAME_OPENING_LEN];
        l_peer.read_exact(&mut f3).await.unwrap();
        d_state
            .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
            .await
            .unwrap();

        d_task.abort();
        let _ = d_task.await;

        assert_eq!(
            d_handle.cancel().await,
            CancelOutcome::AlreadyClosed(DesktopCloseReason::Disconnected)
        );
        assert!(!coord.has_live_attempt());
    }

    // Case 2: Abort task mid-Releasing -> UncertainDelivery, slot cleared, fresh attempt opens cleanly.
    {
        let d_handle = coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text: invite_text.clone(),
                offered_relays: offered.clone(),
            })
            .unwrap();
        let mut d_state = d_handle.subscribe_state();
        let reached = Arc::new(Notify::new());
        let (d_raw, mut l_peer) = tokio::io::duplex(4096);
        let paused_stream = FailAfterBytesStream {
            inner: d_raw,
            remaining_allowed: usize::MAX,
            pause_on_byte: Some((
                FRAME_COMMITMENT_LEN + FRAME_OPENING_LEN + 4,
                reached.clone(),
            )),
            written: 0,
        };
        let d_chan =
            InteractiveServerChannel::for_test(d_id.fingerprint(), l_id.clone(), binding).unwrap();
        let d_task = tokio::spawn({
            let coord = coord.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coord
                    .handle_verified_channel(relay_addr, d_chan, paused_stream)
                    .await
            }
        });
        let mut f1 = [0_u8; FRAME_COMMITMENT_LEN];
        l_peer.read_exact(&mut f1).await.unwrap();
        write_response_frame(&mut l_peer, &y).await.unwrap();
        let mut f3 = [0_u8; FRAME_OPENING_LEN];
        l_peer.read_exact(&mut f3).await.unwrap();
        d_state
            .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
            .await
            .unwrap();

        let l_to_d = codes.l_to_d.grouped().as_str().to_owned();
        let submit_task = {
            let coord = coord.clone();
            let owner = d_handle.owner_id();
            tokio::spawn(async move { coord.submit_code_as(owner, &l_to_d).await })
        };
        reached.notified().await;

        d_task.abort();
        let _ = d_task.await;

        assert_eq!(
            d_handle.cancel().await,
            CancelOutcome::AlreadyClosed(DesktopCloseReason::UncertainDelivery)
        );
        assert_eq!(
            submit_task.await.unwrap(),
            Err(CodeSubmissionError::Closed(CloseNotice::UncertainDelivery))
        );
        assert!(!coord.has_live_attempt());

        // Coordinator slot is clean and immediately accepts a fresh attempt!
        let _reopened = coord
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text,
                offered_relays: offered,
            })
            .expect("fresh attempt opens cleanly after task abort");
    }
}

fn counting_signer(inner: IdentitySigner) -> (IdentitySigner, Arc<AtomicU64>) {
    let count = Arc::new(AtomicU64::new(0));
    let counter = count.clone();
    let identity = inner.identity().clone();
    let signer = IdentitySigner::new(CallbackSigner::new(identity, move |msg| {
        counter.fetch_add(1, Ordering::AcqRel);
        inner.sign(msg)
    }));
    (signer, count)
}

#[tokio::test]
async fn accept_tls_stream_gates_before_server_pq_signing_and_preserves_reject_reasons() {
    let (raw_d_signer, l_signer, _) = test_signers();
    let (d_signer, server_signs) = counting_signer(raw_d_signer.clone());
    let relay_a = relay("https://relay-a.example.com");
    let relay_b = relay("https://relay-b.example.com");
    let (invite, invite_text) = make_invite(d_signer.fingerprint(), &[relay_a.as_str()], 0xb1);

    let (d_gate_tx, d_gate_rx) = watch::channel(false);
    let liveness = FakeLiveness::live(
        invite.token.clone(),
        Instant::now() + Duration::from_secs(600),
    );
    let coord = DesktopInteractiveCoordinator::with_timings_and_rng(
        d_signer.fingerprint(),
        d_gate_rx,
        liveness,
        normal_timings(),
        Arc::new(OsInteractiveRng::default()),
    );

    // 1. Disabled -> FeatureDisabled with ZERO server signing calls.
    {
        let (s_io, _c_io) = tokio::io::duplex(4096);
        assert_eq!(
            coord
                .accept_tls_stream(&d_signer, relay_a.clone(), s_io)
                .await,
            DesktopConnectionOutcome::RejectedWithoutSpending(DesktopRejectReason::FeatureDisabled)
        );
        assert_eq!(server_signs.load(Ordering::Acquire), 0);
    }

    // 2. Enabled but no attempt open -> NoLiveAttempt with ZERO server signing calls.
    d_gate_tx.send(true).unwrap();
    {
        let (s_io, _c_io) = tokio::io::duplex(4096);
        assert_eq!(
            coord
                .accept_tls_stream(&d_signer, relay_a.clone(), s_io)
                .await,
            DesktopConnectionOutcome::RejectedWithoutSpending(DesktopRejectReason::NoLiveAttempt)
        );
        assert_eq!(server_signs.load(Ordering::Acquire), 0);
    }

    // 3. Attempt open on relay_a, arrival on relay_b -> RelayNotOffered with ZERO server signing calls.
    let mut offered = BTreeSet::new();
    offered.insert(relay_a.clone());
    let d_handle = coord
        .open_attempt(DesktopAttemptSpec {
            owner: UiOwnerId::fresh(),
            invite_text,
            offered_relays: offered,
        })
        .unwrap();
    {
        let (s_io, _c_io) = tokio::io::duplex(4096);
        assert_eq!(
            coord
                .accept_tls_stream(&d_signer, relay_b.clone(), s_io)
                .await,
            DesktopConnectionOutcome::RejectedWithoutSpending(DesktopRejectReason::RelayNotOffered)
        );
        assert_eq!(server_signs.load(Ordering::Acquire), 0);
    }

    // 4. Self-pairing arrival via accept_tls_stream preserves SelfPairingNotAllowed (not HandshakeFailed)
    //    and leaves the attempt unspent.
    {
        let (s_io, c_io) = tokio::io::duplex(64 * 1024);
        let d_task = tokio::spawn({
            let coord = coord.clone();
            let d_signer = d_signer.clone();
            let relay_a = relay_a.clone();
            async move { coord.accept_tls_stream(&d_signer, relay_a, s_io).await }
        });
        let self_resolver = Arc::new(rustls::sign::SingleCertAndKey::from(
            crate::pq::certified_client_leaf(&raw_d_signer, None),
        ));
        let self_client =
            interactive_client_config_with_resolver(d_signer.fingerprint(), self_resolver).unwrap();
        let connector = tokio_rustls::TlsConnector::from(self_client.config);
        let server_name =
            rustls::pki_types::ServerName::try_from(crate::SERVING_IDENTITY_NAME).unwrap();
        let _ = connector.connect(server_name, c_io).await;
        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::RejectedWithoutSpending(
                DesktopRejectReason::SelfPairingNotAllowed
            )
        );
        assert!(matches!(
            d_handle.state(),
            DesktopUiState::AwaitingPeer { .. }
        ));
    }

    // 5. Once claimed on relay_a, a second arrival via accept_tls_stream returns
    //    AlreadyClaimed with ZERO additional server signing calls!
    let (s_live, mut c_live) = tokio::io::duplex(64 * 1024);
    let live_d_chan = InteractiveServerChannel::for_test(
        d_signer.fingerprint(),
        l_signer.identity().clone(),
        ChannelBinding::from_bytes([0x5a; 32]),
    )
    .unwrap();
    let live_task = tokio::spawn({
        let coord = coord.clone();
        let relay_a = relay_a.clone();
        async move {
            coord
                .handle_verified_channel(relay_a, live_d_chan, s_live)
                .await
        }
    });
    let mut f1 = [0_u8; FRAME_COMMITMENT_LEN];
    c_live.read_exact(&mut f1).await.unwrap();

    let signs_before_second = server_signs.load(Ordering::Acquire);
    {
        let (s_io, _c_io) = tokio::io::duplex(4096);
        assert_eq!(
            coord
                .accept_tls_stream(&d_signer, relay_a.clone(), s_io)
                .await,
            DesktopConnectionOutcome::RejectedWithoutSpending(DesktopRejectReason::AlreadyClaimed)
        );
        assert_eq!(
            server_signs.load(Ordering::Acquire),
            signs_before_second,
            "already-claimed arrival must be rejected before server PQ signing"
        );
    }

    assert_eq!(
        d_handle.cancel().await,
        CancelOutcome::CancelledBeforeRelease
    );
    assert_eq!(
        live_task.await.unwrap(),
        DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::Cancelled)
    );
}
