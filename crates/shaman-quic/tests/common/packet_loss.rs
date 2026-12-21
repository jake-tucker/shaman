//! Manual timings on a live subscription. All events share a monotonic clock.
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

#[derive(Default)]
pub(super) struct Timeline {
    cut: Option<Instant>,
    first_loss: Option<Duration>,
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

#[derive(Clone, Copy)]
pub(super) struct Cut {
    loss: Loss,
    offset: Duration,
}

impl Traffic {
    async fn wait_echoes(&self, n: usize, full_only: bool) {
        let count = || {
            let checks = self.checks.lock().unwrap();
            if full_only {
                checks.full_echoes
            } else {
                checks.echoes
            }
        };
        let target = count() + n;
        while count() < target {
            self.reflected.notified().await;
        }
    }
}

impl Cut {
    pub(super) async fn measure(
        self,
        caller: &Traffic,
        server: &Traffic,
        update: impl AsyncFnOnce(),
        health: impl AsyncFnOnce(),
    ) {
        let (leg, flag) = match self.loss {
            Loss::CallerOutbound => (caller, &caller.blackhole),
            Loss::ServerOutbound => (server, &server.blackhole),
            Loss::QuietReceiver => (caller, &caller.short_return),
        };
        let quiet = matches!(self.loss, Loss::QuietReceiver);
        // A quiet receiver continues to answer short exchanges. Anchor
        // that cut at a full reply instead of an arbitrary short check.
        leg.wait_echoes(1, quiet).await;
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
        let output = async {
            update().await;
            cut.elapsed()
        };
        let control = async {
            if quiet {
                // Keep the receiver idle until the next application update.
                return None;
            }
            health().await;
            Some(cut.elapsed())
        };
        let (output, control) = tokio::join!(output, control);
        while leg.timeline.lock().unwrap().confirmed.is_none() {
            leg.framed.notified().await;
        }
        let time = leg.timeline.lock().unwrap();
        let lost = time.first_loss.unwrap();
        let detected = time.detected.unwrap();
        let local = time.local.unwrap();
        let queued = time.requested.unwrap();
        let confirmed = time.confirmed.unwrap();
        assert!(lost <= detected && detected <= local && local <= queued && queued <= confirmed);
        let control = control.map_or_else(|| "idle".to_owned(), |t| t.as_micros().to_string());
        eprintln!(
            "loss case={:?} offset_ms={} first_loss_us={} detected_us={} local_us={} queued_us={} confirmed_us={} output_us={} control_us={control}",
            self.loss,
            self.offset.as_millis(),
            lost.as_micros(),
            detected.as_micros(),
            local.as_micros(),
            queued.as_micros(),
            confirmed.as_micros(),
            output.as_micros()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual 500 ms UDP check and return-path timing profile"]
async fn measure_silent_udp_loss_at_four_check_phases() {
    verified_leg_with_size_check(false, CHECK, FULL_CHECK, async |_, _, counts| {
        *counts.checks.lock().unwrap() = Checks::default();
        let start = Instant::now();
        counts.wait_echoes(8, false).await;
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

    for quarter in 0..4 {
        for loss in [
            Loss::CallerOutbound,
            Loss::ServerOutbound,
            Loss::QuietReceiver,
        ] {
            // The additional half-second per quarter covers the entire
            // size check cycle while sampling the same four short phases.
            let step = if matches!(loss, Loss::QuietReceiver) {
                (FULL_CHECK + CHECK) / 4
            } else {
                CHECK / 4
            };
            let cut = Cut {
                loss,
                offset: step * quarter,
            };
            timeout(super::TEST_TIMEOUT, exercise_with_phase(false, Some(cut)))
                .await
                .unwrap_or_else(|_| panic!("{loss:?} at {:?} timed out", cut.offset));
        }
    }
}
