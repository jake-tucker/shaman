//! Manual timings on one loopback leg. All events share one monotonic clock.
use super::*;
use std::time::Instant;

pub(super) const CHECK: Duration = Duration::from_millis(500);
const FULL_CHECK: Duration = Duration::from_millis(2_000);

#[derive(Default)]
pub(super) struct Checks {
    pub(super) sent: usize,
    pub(super) sent_bytes: usize,
    pub(super) received_bytes: usize,
    pub(super) echoes: usize,
    pub(super) full: usize,
    cut: Option<Instant>,
    first_loss: Option<Duration>,
    detected: Option<Duration>,
    requested: Option<Duration>,
    confirmed: Option<Duration>,
}

impl Checks {
    pub(super) fn lost(&mut self) {
        if let Some(cut) = self.cut {
            self.first_loss.get_or_insert_with(|| cut.elapsed());
        }
    }

    pub(super) fn detected(&mut self) {
        self.detected = self.cut.map(|at| at.elapsed());
    }

    pub(super) fn requested(&mut self) {
        self.requested = self.cut.map(|at| at.elapsed());
    }

    pub(super) fn confirmed(&mut self) {
        self.confirmed = self.cut.map(|at| at.elapsed());
    }

    pub(super) fn report(&self, case: &str, offset_ms: u64) {
        let lost = self.first_loss.unwrap();
        let detected = self.detected.unwrap();
        let requested = self.requested.unwrap();
        let confirmed = self.confirmed.unwrap();
        assert!(lost <= detected && detected <= requested && requested <= confirmed);
        eprintln!(
            "loss-{case} offset_ms={offset_ms} first_loss_us={} detected_us={} local_us={} confirmed_us={}",
            lost.as_micros(),
            detected.as_micros(),
            requested.as_micros(),
            confirmed.as_micros()
        );
    }
}

impl Traffic {
    pub(super) async fn wait_echoes(&self, n: usize) {
        let target = self.checks.lock().unwrap().echoes + n;
        while self.checks.lock().unwrap().echoes < target {
            self.reflected.notified().await;
        }
    }

    pub(super) async fn cut_after_echo(&self, offset_ms: u64, flag: &AtomicBool) -> Instant {
        if offset_ms > 0 {
            sleep(Duration::from_millis(offset_ms)).await;
        }
        let mut checks = self.checks.lock().unwrap();
        let cut = Instant::now();
        checks.cut = Some(cut);
        flag.store(true, Ordering::Relaxed);
        cut
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual 500 ms UDP check and return-path timing profile"]
async fn measure_silent_udp_loss_at_four_check_phases() {
    verified_leg_with_size_check(false, 500, FULL_CHECK, async |_, _, counts| {
        *counts.checks.lock().unwrap() = Checks::default();
        let start = Instant::now();
        counts.wait_echoes(8).await;
        let checks = counts.checks.lock().unwrap();
        assert_eq!(checks.echoes, 8);
        // A check sends a request, then proves receipt of the challenge.
        assert_eq!(checks.sent, checks.echoes * 2);
        assert_eq!(counts.sent.load(Ordering::Relaxed), 0);
        eprintln!(
            "idle elapsed_us={} exchanges={} sent_packets={} full_packets={} sent_bytes={} received_bytes={}",
            start.elapsed().as_micros(),
            checks.echoes,
            checks.sent,
            checks.full,
            checks.sent_bytes,
            checks.received_bytes
        );
    })
    .await;

    for offset_ms in [0, 125, 250, 375] {
        timeout(
            super::TEST_TIMEOUT,
            exercise_with_phase(false, Some(offset_ms)),
        )
        .await
        .unwrap();
        // As in the quiet-receiver regression, only full-size replies
        // disappear. Short checks still arrive until the size recheck.
        verified_leg_with_size_check(false, 500, FULL_CHECK, async |left, right, counts| {
            let cut = counts.cut_after_echo(offset_ms, &counts.short_return).await;
            counts.framed.notified().await;
            let send = Instant::now();
            assert!(right.try_send(b"quiet"));
            assert_eq!(left.recv().await.unwrap().as_ref(), b"quiet");
            let delivered = Instant::now();
            assert_eq!(counts.received.load(Ordering::Relaxed), 0);
            counts.checks.lock().unwrap().report("quiet", offset_ms);
            eprintln!(
                "quiet-delivery offset_ms={offset_ms} packet_us={} output_us={}",
                delivered.duration_since(send).as_micros(),
                delivered.duration_since(cut).as_micros()
            );
        })
        .await;
    }
}
