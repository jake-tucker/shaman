//! Relay recovery on a live subscription. All events share a monotonic clock.
use super::*;
use std::time::Instant;

pub(super) const CHECK: Duration = Duration::from_millis(500);
pub(super) const FULL_CHECK: Duration = Duration::from_millis(2_000);

#[derive(Default)]
pub(super) struct Checks {
    pub(super) sent: usize,
    pub(super) sent_bytes: usize,
    pub(super) received_bytes: usize,
    pub(super) echoes: usize,
    pub(super) full_echoes: usize,
    pub(super) full: usize,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Timeline {
    cut: Option<Instant>,
    first_loss: Option<Duration>,
    first_data_loss: Option<Duration>,
    detected: Option<Duration>,
    local: Option<Duration>,
    requested: Option<Duration>,
    confirmed: Option<Duration>,
}

impl Timeline {
    fn stamp(start: Option<Instant>, slot: &mut Option<Duration>) {
        if let Some(start) = start {
            slot.get_or_insert_with(|| start.elapsed());
        }
    }

    pub(super) fn lost(&mut self) {
        Self::stamp(self.cut, &mut self.first_loss);
    }

    pub(super) fn lost_data(&mut self) {
        Self::stamp(self.cut, &mut self.first_data_loss);
    }

    pub(super) fn detected(&mut self) {
        Self::stamp(self.cut, &mut self.detected);
    }

    pub(super) fn switched(&mut self) {
        Self::stamp(self.cut, &mut self.local);
    }

    pub(super) fn requested(&mut self) {
        Self::stamp(self.cut, &mut self.requested);
    }

    pub(super) fn confirmed(&mut self) {
        if self.requested.is_some() {
            Self::stamp(self.cut, &mut self.confirmed);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Loss {
    CallerOutbound,
    ServerOutbound,
    QuietReceiver,
}

impl Loss {
    fn quiet(self) -> bool {
        matches!(self, Self::QuietReceiver)
    }

    fn quarter_step(self) -> Duration {
        // Cover the full size-check cycle while sampling the same four
        // phases of the short check as the active cases.
        if self.quiet() {
            (FULL_CHECK + CHECK) / 4
        } else {
            CHECK / 4
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Cut {
    loss: Loss,
    offset: Duration,
}

impl Traffic {
    async fn wait_echoes(&self, n: usize, counter: fn(&Checks) -> usize) {
        let count = || counter(&self.checks.lock().unwrap());
        let target = count() + n;
        while count() < target {
            self.reflected.notified().await;
        }
    }
}

impl Cut {
    async fn run(self, mut sub: Subscription<'_>) {
        let caller = sub.caller.traffic.clone();
        let server = sub.server.traffic.clone();
        if self.loss.quiet() {
            self.measure_session(&caller, &server, sub.harness, sub.conn)
                .await;
        } else {
            let conn = sub.conn;
            self.measure(
                &caller,
                &server,
                async || sub.usage_update().await,
                Some(conn),
            )
            .await;
        }
    }

    /// Queue an update on the serving machine. Nothing on the receiving
    /// side asks for it, and a small packet cannot carry the whole event.
    async fn measure_session(
        self,
        caller: &Traffic,
        server: &Traffic,
        harness: &RealPairingHarness,
        conn: &H3PairingConnection,
    ) {
        let api = harness.server.descriptor();
        let session: SessionSnapshot = harness
            .http
            .post(format!("{}/v1/sessions", api.base_url))
            .bearer_auth(&api.token)
            .json(&harness.create_session_body(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Default,
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = session.session.id;
        let mut events = conn
            .send_pairing_request(
                Request::get(format!("/v1/pairing/proxy/v1/sessions/{id}/events"))
                    .header(header::ACCEPT_ENCODING, "identity")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap()
            .into_body();
        let stream = events.stream_id();
        wait_for_sse_substring(&mut events, &id.to_string()).await;
        let marker = "end-of-quiet-receiver-update";
        let payload = serde_json::json!({
            "prompt": {
                "id": PromptId::new(),
                "text": format!("{}{marker}", "x".repeat(8192)),
                "skill_invocations": [],
                "attachments": [],
            },
            "delivery": "queue",
        });
        self.measure(
            caller,
            server,
            async || {
                harness
                    .http
                    .post(format!("{}/v1/sessions/{id}/prompts", api.base_url))
                    .bearer_auth(&api.token)
                    .json(&payload)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                wait_for_sse_substring(&mut events, marker).await;
                assert_eq!(events.stream_id(), stream);
            },
            None,
        )
        .await;
    }

    async fn measure(
        self,
        caller: &Traffic,
        server: &Traffic,
        update: impl AsyncFnOnce(),
        control_conn: Option<&H3PairingConnection>,
    ) {
        let (leg, flag) = match self.loss {
            Loss::CallerOutbound => (caller, &caller.blackhole),
            Loss::ServerOutbound => (server, &server.blackhole),
            Loss::QuietReceiver => (caller, &caller.short_return),
        };
        let quiet = self.loss.quiet();
        // A quiet receiver continues to answer short exchanges. Anchor
        // that cut at a full reply instead of an arbitrary short check.
        if quiet {
            leg.wait_echoes(1, |c| c.full_echoes).await;
        } else {
            leg.wait_echoes(1, |c| c.echoes).await;
        }
        if !self.offset.is_zero() {
            sleep(self.offset).await;
        }
        let cut = {
            let mut time = leg.timeline.lock().unwrap();
            let cut = Instant::now();
            time.cut = Some(cut);
            flag.store(true, Ordering::Release);
            cut
        };
        // Leave the receiver quiet until a full-size check actually fails.
        if quiet {
            while leg.timeline.lock().unwrap().first_loss.is_none() {
                leg.blocked.notified().await;
            }
        }
        let issued = cut.elapsed();
        let output = async {
            update().await;
            cut.elapsed()
        };
        let control = async {
            health(control_conn?).await;
            Some(cut.elapsed())
        };
        let (output, control) = tokio::join!(output, control);
        while leg.timeline.lock().unwrap().confirmed.is_none() {
            leg.framed.notified().await;
        }
        let time = *leg.timeline.lock().unwrap();
        let lost = time.first_loss.unwrap();
        let detected = time.detected.unwrap();
        let local = time.local.unwrap();
        let queued = time.requested.unwrap();
        let confirmed = time.confirmed.unwrap();
        assert!(lost <= detected && detected <= local && local <= queued && queued <= confirmed);
        if quiet {
            let data = time
                .first_data_loss
                .expect("the full-size cut must hit the application update");
            assert!(lost <= issued && issued <= data && data < output);
        }
        let control = control.map_or_else(|| "idle".to_owned(), |t| t.as_micros().to_string());
        eprintln!(
            "loss case={:?} offset_ms={} first_loss_us={} detected_us={} local_us={} queued_us={} confirmed_us={} output_us={} control_us={control} issued_us={} data_loss_us={} output_wait_us={}",
            self.loss,
            self.offset.as_millis(),
            lost.as_micros(),
            detected.as_micros(),
            local.as_micros(),
            queued.as_micros(),
            confirmed.as_micros(),
            output.as_micros(),
            issued.as_micros(),
            time.first_data_loss
                .map_or_else(|| "none".to_owned(), |t| t.as_micros().to_string()),
            (output - issued).as_micros()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn framed_fallback_probes_the_stalled_update_sender() {
    let interval = Duration::from_millis(150);
    timeout(
        TEST_TIMEOUT,
        with_subscription(interval, FULL_CHECK, async |mut sub| {
            let leg = sub.server.traffic.clone();
            leg.wait_echoes(1, |c| c.echoes).await;
            let quic = sub.conn.quic_connection();
            let received = || quic.path_stats(noq::PathId::ZERO).unwrap().frame_rx.ping;
            let before = received();
            leg.blackhole.store(true, Ordering::Release);
            sub.usage_update().await;
            assert_eq!(received(), before + 1);
        }),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn framed_fallback_probes_the_stalled_request_sender() {
    let interval = Duration::from_millis(150);
    timeout(
        TEST_TIMEOUT,
        with_subscription(interval, FULL_CHECK, async |sub| {
            let leg = &sub.caller.traffic;
            leg.wait_echoes(1, |c| c.echoes).await;
            let quic = sub.conn.quic_connection();
            let sent = || quic.path_stats(noq::PathId::ZERO).unwrap().frame_tx.ping;
            let before = sent();
            leg.blackhole.store(true, Ordering::Release);
            health(sub.conn).await;
            assert_eq!(sent(), before + 1);
        }),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn framed_fallback_leaves_a_backgrounded_caller_to_normal_recovery() {
    let interval = Duration::from_millis(100);
    timeout(
        TEST_TIMEOUT,
        with_subscription(interval, Duration::ZERO, async |mut sub| {
            let leg = &sub.caller.traffic;
            leg.wait_echoes(1, |c| c.echoes).await;
            let quic = sub.conn.quic_connection();
            let sent = || quic.path_stats(noq::PathId::ZERO).unwrap().frame_tx.ping;
            let before = sent();
            leg.blackhole.store(true, Ordering::Release);
            let pause = async {
                // Leave the fixture's explicit port in place so the relay
                // still replies after the client stops foreground work.
                leg.wait_for_losses(1).await;
                sub.demand.foreground = false;
                sub.viewer.set_packet_demand(sub.demand);
                leg.framed.notified().await;
            };
            tokio::join!(health(sub.conn), pause);
            assert_eq!(sent(), before);
        }),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual 500 ms UDP check and return-path timing profile"]
async fn measure_silent_udp_loss_at_four_check_phases() {
    verified_leg_with_size_check(false, CHECK, FULL_CHECK, async |_, _, counts| {
        *counts.checks.lock().unwrap() = Checks::default();
        let start = Instant::now();
        counts.wait_echoes(8, |c| c.echoes).await;
        let checks = counts.checks.lock().unwrap();
        assert_eq!(checks.echoes, 8);
        // A check sends a request, then proves receipt of the challenge.
        assert_eq!(checks.sent, checks.echoes * 2);
        assert_eq!(counts.sent.load(Ordering::Relaxed), 0);
        eprintln!(
            "idle elapsed_us={} exchanges={} sent_packets={} full_packets={} sent_bytes={} received_bytes={}",
            start.elapsed().as_micros(), checks.echoes, checks.sent, checks.full,
            checks.sent_bytes, checks.received_bytes
        );
    })
    .await;

    sweep(&[Loss::CallerOutbound, Loss::ServerOutbound]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual full-cycle quiet receiver timing profile"]
async fn measure_quiet_udp_loss_at_four_size_check_phases() {
    sweep(&[Loss::QuietReceiver]).await;
}

async fn sweep(cases: &[Loss]) {
    for quarter in 0..4 {
        for &loss in cases {
            let cut = Cut {
                loss,
                offset: loss.quarter_step() * quarter,
            };
            timeout(
                super::TEST_TIMEOUT,
                with_subscription(CHECK, FULL_CHECK, async |sub| cut.run(sub).await),
            )
            .await
            .unwrap_or_else(|_| panic!("{loss:?} at {:?} timed out", cut.offset));
        }
    }
}
