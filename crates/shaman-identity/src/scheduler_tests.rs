use std::{
    collections::VecDeque,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll, Wake, Waker},
    thread,
    time::Duration,
};

use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

use crate::{
    AttemptGuard, CanonicalIdentity, CompositeSigner, FakeSigningClock, HardwareSigningJob,
    IdentitySigner, JobFailure, LOCAL_RESERVED_SLOTS, MAX_WAITING_SIGNATURES, P256PublicKey,
    ScheduledSigner, SignCancelToken, SignContext, SignMeasurement, SignOrigin, SignOutcome,
    Signer, SigningClock, SigningSchedulerConfig, SoftwareMlDsa65Signer, SoftwareMlDsa87Signer,
    SoftwareSigningJob, current_sign_context, with_sign_context,
};

enum Step {
    Sign,
    Busy,
    HandleLost,
    Permanent(&'static str),
    /// Signals `entered`, then blocks until `release` receives a message, then runs `after`.
    Gate {
        entered: mpsc::Sender<Vec<u8>>,
        release: mpsc::Receiver<()>,
        after: Box<Step>,
    },
}

#[derive(Default)]
struct SpyState {
    executed_messages: Mutex<Vec<Vec<u8>>>,
    threads: Mutex<Vec<thread::ThreadId>>,
    attempts: AtomicUsize,
    reopens: AtomicUsize,
    dropped: AtomicBool,
    dropped_tx: Mutex<Option<mpsc::Sender<()>>>,
    reopen_result: Mutex<VecDeque<Result<(), JobFailure>>>,
}

struct ScriptedHardwareJob {
    signer: SoftwareMlDsa87Signer,
    steps: Arc<Mutex<VecDeque<Step>>>,
    spy: Arc<SpyState>,
}

impl ScriptedHardwareJob {
    fn new(
        steps: Vec<Step>,
    ) -> (
        CanonicalIdentity,
        Self,
        Arc<SpyState>,
        Arc<Mutex<VecDeque<Step>>>,
    ) {
        let signer = SoftwareMlDsa87Signer::from_seed(&[0x42; 32]);
        let identity = CanonicalIdentity::hardware_ml_dsa_87(signer.public_key_bytes());
        let spy = Arc::new(SpyState::default());
        let steps = Arc::new(Mutex::new(VecDeque::from(steps)));
        let job = Self {
            signer,
            steps: Arc::clone(&steps),
            spy: Arc::clone(&spy),
        };
        (identity, job, spy, steps)
    }

    fn run_step(&mut self, step: Step, message: &[u8]) -> Result<Vec<u8>, JobFailure> {
        match step {
            Step::Sign => self.signer.sign(message).map_err(JobFailure::from),
            Step::Busy => Err(JobFailure::Busy("TPM_RC_RETRY".to_owned())),
            Step::HandleLost => Err(JobFailure::HandleLost("TPM_RC_HANDLE".to_owned())),
            Step::Permanent(msg) => Err(JobFailure::Permanent(msg.to_owned())),
            Step::Gate {
                entered,
                release,
                after,
            } => {
                let _ = entered.send(message.to_vec());
                let _ = release.recv();
                self.run_step(*after, message)
            }
        }
    }
}

impl HardwareSigningJob for ScriptedHardwareJob {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        _guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        self.spy.attempts.fetch_add(1, Ordering::SeqCst);
        self.spy
            .threads
            .lock()
            .unwrap()
            .push(thread::current().id());
        self.spy
            .executed_messages
            .lock()
            .unwrap()
            .push(message.to_vec());
        let step = self.steps.lock().unwrap().pop_front().unwrap_or(Step::Sign);
        self.run_step(step, message)
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        self.spy.reopens.fetch_add(1, Ordering::SeqCst);
        self.spy
            .reopen_result
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(()))
    }
}

impl Drop for ScriptedHardwareJob {
    fn drop(&mut self) {
        self.spy.dropped.store(true, Ordering::SeqCst);
        if let Some(tx) = self.spy.dropped_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
    }
}

fn spawn_scripted(
    steps: Vec<Step>,
    config: SigningSchedulerConfig,
) -> (IdentitySigner, Arc<SpyState>, Arc<Mutex<VecDeque<Step>>>) {
    let (identity, job, spy, step_queue) = ScriptedHardwareJob::new(steps);
    let scheduled =
        ScheduledSigner::spawn_hardware(move || Ok((identity, job)), config).expect("spawn");
    (IdentitySigner::new(scheduled), spy, step_queue)
}

fn test_config(clock: Arc<FakeSigningClock>) -> SigningSchedulerConfig {
    SigningSchedulerConfig::default()
        .with_clock(clock)
        .with_shutdown_timeout(Duration::from_millis(200))
}

#[test]
fn sixteen_waiting_four_borrowable_local_reservations_newest_inbound_eviction_and_excess_refusal() {
    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let (signer, _spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        test_config(Arc::clone(&clock)),
    );

    // 1 active job occupies the single dedicated hardware thread.
    let active = signer
        .submit_with_context(b"active".to_vec(), &SignContext::inbound())
        .expect("active admitted");
    assert_eq!(entered_rx.recv().unwrap(), b"active");

    // Inbound borrows all 16 waiting slots (12 unreserved + 4 borrowable local slots).
    let mut inbound_handles = Vec::new();
    for i in 0..MAX_WAITING_SIGNATURES {
        let msg = format!("inbound-{i}").into_bytes();
        let pending = signer
            .submit_with_context(msg, &SignContext::inbound())
            .expect("inbound fits in 16 waiting slots");
        inbound_handles.push((i, pending));
    }

    let snap = signer.signing_metrics().unwrap();
    assert_eq!(snap.active_jobs, 1);
    assert_eq!(snap.waiting_inbound, 16);
    assert_eq!(snap.waiting_local, 0);
    assert_eq!(snap.peak_waiting, 16);

    // 17th inbound is refused immediately.
    let err = signer
        .submit_with_context(b"inbound-overflow".to_vec(), &SignContext::inbound())
        .err()
        .expect("17th inbound must fail fast");
    assert!(err.is_transient());

    // 4 local arrivals reclaim the 4 newest waiting inbound borrowers (15, 14, 13, 12).
    let mut local_handles = Vec::new();
    for i in 0..LOCAL_RESERVED_SLOTS {
        let msg = format!("local-{i}").into_bytes();
        let pending = signer
            .submit_with_context(msg, &SignContext::local())
            .expect("local reclaims borrowed reservation");
        local_handles.push(pending);
    }

    let snap = signer.signing_metrics().unwrap();
    assert_eq!(snap.waiting_local, 4);
    assert_eq!(snap.waiting_inbound, 12);
    assert_eq!(snap.inbound.evicted_for_local, 4);

    // Confirm the 4 newest inbound jobs (12..16) were evicted immediately, while
    // the 12 oldest inbound jobs (0..12) remain queued.
    let evicted = inbound_handles.split_off(12);
    for (idx, handle) in evicted {
        let err = handle.wait().expect_err("newest inbound must be evicted");
        assert!(
            err.is_transient(),
            "evicted inbound {idx} must be transient"
        );
    }

    // A 5th local job while 4 local + 12 inbound wait must fail fast (no non-borrowed
    // inbound slot may be evicted once local already holds all 4 reserved slots).
    let err = signer
        .submit_with_context(b"local-overflow".to_vec(), &SignContext::local())
        .err()
        .expect("5th local must fail fast when all 4 reservations are already local");
    assert!(err.is_transient());

    let snap = signer.signing_metrics().unwrap();
    assert_eq!(snap.local.queue_full, 1);
    assert_eq!(snap.inbound.queue_full, 1);
    assert_eq!(snap.inbound.evicted_for_local, 4);

    // Release active job: all 4 local + 12 surviving inbound jobs complete and verify.
    release_tx.send(()).unwrap();
    let active_sig = active.wait().unwrap();
    signer.identity().verify(b"active", &active_sig).unwrap();

    for (i, handle) in local_handles.into_iter().enumerate() {
        let msg = format!("local-{i}").into_bytes();
        let sig = handle.wait().unwrap();
        signer.identity().verify(&msg, &sig).unwrap();
    }
    for (i, handle) in inbound_handles {
        let msg = format!("inbound-{i}").into_bytes();
        let sig = handle.wait().unwrap();
        signer.identity().verify(&msg, &sig).unwrap();
    }

    let final_snap = signer.signing_metrics().unwrap();
    assert_eq!(final_snap.local.succeeded, 4);
    assert_eq!(final_snap.inbound.succeeded, 13);
    assert_eq!(final_snap.waiting_total(), 0);
    assert_eq!(final_snap.spawned_workers, 1);
}

#[test]
fn fifo_per_class_and_two_local_per_one_inbound_fairness() {
    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let (signer, spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        test_config(Arc::clone(&clock)),
    );

    let blocker = signer
        .submit_with_context(b"blocker".to_vec(), &SignContext::local())
        .unwrap();
    assert_eq!(entered_rx.recv().unwrap(), b"blocker");

    // Enqueue 6 local and 4 inbound in interleaved arrival order while worker is busy.
    let mut handles = Vec::new();
    for (origin, label) in [
        (SignOrigin::Inbound, "I1"),
        (SignOrigin::Local, "L1"),
        (SignOrigin::Inbound, "I2"),
        (SignOrigin::Local, "L2"),
        (SignOrigin::Local, "L3"),
        (SignOrigin::Inbound, "I3"),
        (SignOrigin::Local, "L4"),
        (SignOrigin::Local, "L5"),
        (SignOrigin::Inbound, "I4"),
        (SignOrigin::Local, "L6"),
    ] {
        handles.push(
            signer
                .submit_with_context(label.as_bytes().to_vec(), &SignContext::new(origin))
                .unwrap(),
        );
    }

    release_tx.send(()).unwrap();
    blocker.wait().unwrap();
    for h in handles {
        h.wait().unwrap();
    }

    let executed: Vec<String> = spy
        .executed_messages
        .lock()
        .unwrap()
        .iter()
        .map(|b| String::from_utf8(b.clone()).unwrap())
        .collect();
    assert_eq!(
        executed,
        vec![
            "blocker", "L1", "L2", "I1", "L3", "L4", "I2", "L5", "L6", "I3", "I4"
        ]
    );
}

#[test]
fn local_can_use_all_sixteen_waiting_slots_when_no_inbound_waits() {
    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (signer, _spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        test_config(Arc::clone(&clock)),
    );

    let active = signer
        .submit_with_context(b"active".to_vec(), &SignContext::local())
        .unwrap();
    entered_rx.recv().unwrap();

    let queued: Vec<_> = (0..MAX_WAITING_SIGNATURES)
        .map(|i| {
            signer
                .submit_with_context(format!("L{i}").into_bytes(), &SignContext::local())
                .unwrap()
        })
        .collect();
    assert!(
        signer
            .submit_with_context(b"L-overflow".to_vec(), &SignContext::local())
            .is_err()
    );

    release_tx.send(()).unwrap();
    active.wait().unwrap();
    for h in queued {
        h.wait().unwrap();
    }
}

#[test]
fn hybrid_composite_runs_as_one_job_on_dedicated_thread_and_checks_cancel_between_halves() {
    let clock = FakeSigningClock::new();
    let ml_dsa_65 = SoftwareMlDsa65Signer::from_seed(&[0x77; 32]);
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let ecdsa = Arc::new(
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap(),
    );
    let p256_pub = P256PublicKey::from_uncompressed(ecdsa.public_key().as_ref()).unwrap();

    let (hw_entered_tx, hw_entered_rx) = mpsc::channel();
    let (hw_release_tx, hw_release_rx) = mpsc::channel();
    let gate_second = Arc::new(AtomicBool::new(false));
    let gate_second_clone = Arc::clone(&gate_second);
    let hw_threads = Arc::new(Mutex::new(Vec::new()));
    let hw_threads_clone = Arc::clone(&hw_threads);
    let hw_release_rx = Arc::new(Mutex::new(hw_release_rx));
    let hw_entered_tx = Arc::new(Mutex::new(hw_entered_tx));

    let composite = CompositeSigner::new(ml_dsa_65, p256_pub, move |m_prime| {
        hw_threads_clone
            .lock()
            .unwrap()
            .push(thread::current().id());
        if gate_second_clone.load(Ordering::SeqCst) {
            let _ = hw_entered_tx.lock().unwrap().send(());
            let _ = hw_release_rx.lock().unwrap().recv();
        }
        let sig = ecdsa.sign(&rng, m_prime).unwrap();
        Ok(sig.as_ref().to_vec())
    });

    struct HybridJob {
        composite: CompositeSigner,
        ml_dsa_calls_skipped_check: Arc<AtomicUsize>,
    }
    impl HardwareSigningJob for HybridJob {
        fn sign_attempt(
            &mut self,
            message: &[u8],
            guard: &AttemptGuard,
        ) -> Result<Vec<u8>, JobFailure> {
            let res = self.composite.sign_with_guard(message, guard);
            if res.is_ok() {
                self.ml_dsa_calls_skipped_check
                    .fetch_add(1, Ordering::SeqCst);
            }
            res.map_err(JobFailure::from)
        }
        fn reopen(&mut self) -> Result<(), JobFailure> {
            Ok(())
        }
    }

    let completed_composites = Arc::new(AtomicUsize::new(0));
    let completed_clone = Arc::clone(&completed_composites);
    let identity = composite.identity().clone();
    let signer = IdentitySigner::new(
        ScheduledSigner::spawn_hardware(
            move || {
                Ok((
                    identity,
                    HybridJob {
                        composite,
                        ml_dsa_calls_skipped_check: completed_clone,
                    },
                ))
            },
            test_config(Arc::clone(&clock)),
        )
        .unwrap(),
    );

    // Normal hybrid signature executes on dedicated thread and verifies as RFC 10073 composite.
    let sig = signer
        .sign_with_context(b"hybrid-msg", &SignContext::local())
        .unwrap();
    signer.identity().verify(b"hybrid-msg", &sig).unwrap();
    assert_eq!(completed_composites.load(Ordering::SeqCst), 1);
    let worker_tid = hw_threads.lock().unwrap()[0];
    assert_ne!(worker_tid, thread::current().id());

    // Cancel while P-256 hardware half is running -> CompositeSigner::sign_with_guard aborts
    // BEFORE running software ML-DSA-65!
    gate_second.store(true, Ordering::SeqCst);
    let cancel = SignCancelToken::new();
    let ctx = SignContext::local().with_cancel(cancel.clone());
    let pending = signer
        .submit_with_context(b"cancel-mid-hybrid".to_vec(), &ctx)
        .unwrap();
    hw_entered_rx.recv().unwrap();
    cancel.cancel();
    assert!(pending.wait().is_err());
    hw_release_tx.send(()).unwrap();

    // Next signature runs on the exact same dedicated thread and proves ML-DSA-65 was skipped
    // on the cancelled job.
    gate_second.store(false, Ordering::SeqCst);
    let sig2 = signer
        .sign_with_context(b"after-cancel", &SignContext::local())
        .unwrap();
    signer.identity().verify(b"after-cancel", &sig2).unwrap();
    assert_eq!(completed_composites.load(Ordering::SeqCst), 2);
    let tids = hw_threads.lock().unwrap().clone();
    assert!(tids.iter().all(|&t| t == worker_tid));
}

#[test]
fn cancellation_frees_waiting_capacity_immediately_and_skips_retry_and_reopen() {
    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let (signer, spy, steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        test_config(Arc::clone(&clock)).with_busy_backoff(Duration::from_millis(50)),
    );

    let active = signer
        .submit_with_context(b"active".to_vec(), &SignContext::inbound())
        .unwrap();
    entered_rx.recv().unwrap();

    // Fill all 16 waiting slots with inbound jobs, keeping a cancel token on slot #0.
    let cancel_first = SignCancelToken::new();
    let first_queued = signer
        .submit_with_context(
            b"cancel-me".to_vec(),
            &SignContext::inbound().with_cancel(cancel_first.clone()),
        )
        .unwrap();
    let mut others = Vec::new();
    for i in 1..MAX_WAITING_SIGNATURES {
        others.push(
            signer
                .submit_with_context(format!("q-{i}").into_bytes(), &SignContext::inbound())
                .unwrap(),
        );
    }
    assert!(
        signer
            .submit_with_context(b"full".to_vec(), &SignContext::inbound())
            .is_err()
    );

    // Cancelling one waiting job frees its slot immediately before active finishes!
    cancel_first.cancel();
    assert!(first_queued.wait().is_err());
    assert_eq!(signer.signing_metrics().unwrap().waiting_total(), 15);
    let replacement = signer
        .submit_with_context(b"replacement".to_vec(), &SignContext::inbound())
        .expect("freed slot immediately accepts new arrival");
    assert_eq!(signer.signing_metrics().unwrap().waiting_total(), 16);

    // Dropping a PendingSignature also frees its waiting slot immediately.
    drop(replacement);
    assert_eq!(signer.signing_metrics().unwrap().waiting_total(), 15);

    release_tx.send(()).unwrap();
    active.wait().unwrap();
    for o in others {
        o.wait().unwrap();
    }

    // Cancellation during busy-retry backoff aborts BEFORE second attempt!
    let (busy_entered_tx, busy_entered_rx) = mpsc::channel();
    let (busy_release_tx, busy_release_rx) = mpsc::channel();
    let attempts_before = spy.attempts.load(Ordering::SeqCst);
    steps.lock().unwrap().push_back(Step::Gate {
        entered: busy_entered_tx,
        release: busy_release_rx,
        after: Box::new(Step::Busy),
    });
    let cancel_retry = SignCancelToken::new();
    let retry_job = signer
        .submit_with_context(
            b"cancel-retry".to_vec(),
            &SignContext::local().with_cancel(cancel_retry.clone()),
        )
        .unwrap();
    busy_entered_rx.recv().unwrap();
    busy_release_tx.send(()).unwrap();
    // Wait until the worker actually enters busy backoff sleep before cancelling.
    while clock.last_wait_deadline().is_none()
        || spy.attempts.load(Ordering::SeqCst) == attempts_before
    {
        thread::yield_now();
    }
    cancel_retry.cancel();
    assert!(retry_job.wait().is_err());
    // Follow up with a real job to synchronize with worker loop completion.
    signer
        .sign_with_context(b"sync-after-retry-cancel", &SignContext::local())
        .unwrap();
    assert_eq!(
        spy.attempts.load(Ordering::SeqCst),
        attempts_before + 2,
        "cancelled busy job must not retry after backoff"
    );

    // Cancellation before reopen skips reopen() completely!
    let (lost_entered_tx, lost_entered_rx) = mpsc::channel();
    let (lost_release_tx, lost_release_rx) = mpsc::channel();
    let reopens_before = spy.reopens.load(Ordering::SeqCst);
    steps.lock().unwrap().push_back(Step::Gate {
        entered: lost_entered_tx,
        release: lost_release_rx,
        after: Box::new(Step::HandleLost),
    });
    let cancel_reopen = SignCancelToken::new();
    let reopen_job = signer
        .submit_with_context(
            b"cancel-reopen".to_vec(),
            &SignContext::local().with_cancel(cancel_reopen.clone()),
        )
        .unwrap();
    lost_entered_rx.recv().unwrap();
    cancel_reopen.cancel();
    assert!(reopen_job.wait().is_err());
    lost_release_tx.send(()).unwrap();
    signer
        .sign_with_context(b"sync-after-reopen-cancel", &SignContext::local())
        .unwrap();
    assert_eq!(
        spy.reopens.load(Ordering::SeqCst),
        reopens_before,
        "cancelled handle-lost job must not call reopen()"
    );
}

#[test]
fn busy_retries_and_single_reopen_respect_bounds() {
    let clock = FakeSigningClock::new();
    let (signer, spy, steps) = spawn_scripted(
        vec![Step::Busy, Step::Busy, Step::Sign],
        test_config(Arc::clone(&clock)).with_busy_backoff(Duration::from_millis(20)),
    );

    // Submit asynchronously so ONLY the worker's retry backoff calls
    // `FakeSigningClock::condvar_wait_step`, letting us synchronize deterministically
    // with each backoff deadline before advancing the fake clock.
    let t0 = clock.now();
    let pending = signer
        .submit_with_context(b"busy-recovers".to_vec(), &SignContext::local())
        .unwrap();

    let first_wake = t0 + Duration::from_millis(20);
    while spy.attempts.load(Ordering::SeqCst) < 1 || clock.last_wait_deadline() != Some(first_wake)
    {
        thread::yield_now();
    }
    clock.advance(Duration::from_millis(20));

    let second_wake = first_wake + Duration::from_millis(40);
    while spy.attempts.load(Ordering::SeqCst) < 2 || clock.last_wait_deadline() != Some(second_wake)
    {
        thread::yield_now();
    }
    clock.advance(Duration::from_millis(40));

    let sig = pending.wait().unwrap();
    signer.identity().verify(b"busy-recovers", &sig).unwrap();
    assert_eq!(spy.attempts.load(Ordering::SeqCst), 3);

    // Handle lost once -> single reopen -> succeeds.
    steps.lock().unwrap().extend([Step::HandleLost, Step::Sign]);
    let sig = signer
        .sign_with_context(b"reopen-once", &SignContext::local())
        .unwrap();
    signer.identity().verify(b"reopen-once", &sig).unwrap();
    assert_eq!(spy.reopens.load(Ordering::SeqCst), 1);

    // Handle lost twice in one job -> only ONE reopen, then transient failure; next job recovers.
    steps
        .lock()
        .unwrap()
        .extend([Step::HandleLost, Step::HandleLost, Step::Sign]);
    let err = signer
        .sign_with_context(b"reopen-twice-fails", &SignContext::local())
        .unwrap_err();
    assert!(err.is_transient());
    assert_eq!(spy.reopens.load(Ordering::SeqCst), 2);
    signer
        .sign_with_context(b"fresh-after-double-loss", &SignContext::local())
        .unwrap();
}

#[test]
fn enclosing_deadline_earlier_than_five_seconds_wins_and_later_is_capped_at_five_seconds() {
    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let (signer, _spy, steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        test_config(Arc::clone(&clock)),
    );

    // 1. Enclosing deadline of 2s (< 5s cap) times out at 2s.
    let deadline_2s = clock.now() + Duration::from_secs(2);
    let pending_short = signer
        .submit_with_context(
            b"short-enclosing".to_vec(),
            &SignContext::local().with_enclosing_deadline(deadline_2s),
        )
        .unwrap();
    assert_eq!(pending_short.effective_deadline(), deadline_2s);
    entered_rx.recv().unwrap();

    let clock_for_wait = Arc::clone(&clock);
    let advancer = thread::spawn(move || {
        clock_for_wait.advance(Duration::from_secs(2));
    });
    let err = pending_short.wait().unwrap_err();
    advancer.join().unwrap();
    assert!(err.is_transient());

    // Unblock first gate; late result must be discarded!
    release_tx.send(()).unwrap();
    // Synchronize by running a quick job.
    signer
        .sign_with_context(b"sync", &SignContext::local())
        .unwrap();
    assert_eq!(signer.signing_metrics().unwrap().late_results_discarded, 1);

    // 2. Enclosing deadline of 10s (> 5s cap) is capped at 5s from submission!
    let (entered2_tx, entered2_rx) = mpsc::channel();
    let (release2_tx, release2_rx) = mpsc::channel();
    steps.lock().unwrap().push_back(Step::Gate {
        entered: entered2_tx,
        release: release2_rx,
        after: Box::new(Step::Sign),
    });

    let expected_cap = clock.now() + Duration::from_secs(5);
    let pending_capped = signer
        .submit_with_context(
            b"capped-5s".to_vec(),
            &SignContext::inbound().with_enclosing_deadline(clock.now() + Duration::from_secs(10)),
        )
        .unwrap();
    assert_eq!(pending_capped.effective_deadline(), expected_cap);
    entered2_rx.recv().unwrap();

    let clock_for_cap = Arc::clone(&clock);
    let advancer = thread::spawn(move || {
        clock_for_cap.advance(Duration::from_secs(5));
    });
    let err = pending_capped.wait().unwrap_err();
    advancer.join().unwrap();
    assert!(err.is_transient());

    release2_tx.send(()).unwrap();
    signer
        .sign_with_context(b"sync2", &SignContext::local())
        .unwrap();
    assert_eq!(signer.signing_metrics().unwrap().late_results_discarded, 2);
}

#[test]
fn stuck_native_call_never_spawns_replacement_discards_late_result_and_recovers() {
    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let (signer, spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        test_config(Arc::clone(&clock)),
    );

    // Submit stuck call synchronously from another thread via `with_sign_context` (simulating rustls).
    let signer_stuck = signer.clone();
    let stuck_thread = thread::spawn(move || {
        with_sign_context(&SignContext::inbound(), || signer_stuck.sign(b"stuck-call"))
    });
    assert_eq!(entered_rx.recv().unwrap(), b"stuck-call");

    // Queue a second request while the first is stuck.
    let queued_after_stuck = signer
        .submit_with_context(b"after-stuck".to_vec(), &SignContext::local())
        .unwrap();
    // Advance 5s so ONLY the stuck call expires (queued_after_stuck was submitted at the same
    // fake timestamp? Wait — advance 4s first so queued_after_stuck gets a later deadline!).
    drop(queued_after_stuck);

    clock.advance(Duration::from_secs(3));
    let queued_later = signer
        .submit_with_context(b"recover-after-stuck".to_vec(), &SignContext::local())
        .unwrap();

    // Advance 2 more seconds (t = 5s): stuck call times out independently of blocked native call,
    // while `queued_later` still has 3 seconds of budget left!
    clock.advance(Duration::from_secs(2));
    let stuck_err = stuck_thread.join().unwrap().unwrap_err();
    assert!(stuck_err.is_transient());

    // Confirm NO replacement worker was spawned!
    let snap = signer.signing_metrics().unwrap();
    assert_eq!(snap.spawned_workers, 1);
    assert_eq!(snap.max_workers, 1);
    assert_eq!(snap.active_jobs, 1);

    // Unblock stuck native call -> late result is discarded -> queued_later runs on SAME thread!
    release_tx.send(()).unwrap();
    let recovered_sig = queued_later.wait().unwrap();
    signer
        .identity()
        .verify(b"recover-after-stuck", &recovered_sig)
        .unwrap();

    let snap = signer.signing_metrics().unwrap();
    assert_eq!(snap.spawned_workers, 1);
    assert_eq!(snap.late_results_discarded, 1);
    assert_eq!(snap.local.succeeded, 1);
    // Verify queue delay measurement recorded the 2s wait for `queued_later`.
    assert!(snap.local.queue_delay_max >= Duration::from_secs(2));

    let tids = spy.threads.lock().unwrap().clone();
    assert_eq!(tids.len(), 2);
    assert_eq!(
        tids[0], tids[1],
        "recovery reused the single dedicated thread"
    );
}

#[test]
fn permanent_failure_invalidates_entire_identity_drops_handle_fails_queue_and_notifies_listeners() {
    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (dropped_tx, dropped_rx) = mpsc::channel();

    let listener_reasons = Arc::new(Mutex::new(Vec::new()));
    let listener_clone = Arc::clone(&listener_reasons);

    let (signer, spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Permanent("TPM_RC_INTEGRITY: key erased")),
        }],
        test_config(Arc::clone(&clock)),
    );
    *spy.dropped_tx.lock().unwrap() = Some(dropped_tx);
    signer.register_invalidation_listener(Arc::new(move |reason| {
        listener_clone.lock().unwrap().push(reason.to_owned());
    }));

    let failing = signer
        .submit_with_context(b"triggers-perm".to_vec(), &SignContext::inbound())
        .unwrap();
    entered_rx.recv().unwrap();

    let queued_local = signer
        .submit_with_context(b"queued-local".to_vec(), &SignContext::local())
        .unwrap();
    let queued_inbound = signer
        .submit_with_context(b"queued-inbound".to_vec(), &SignContext::inbound())
        .unwrap();

    release_tx.send(()).unwrap();

    // Failing job and all queued jobs fail immediately with Permanent.
    let err = failing.wait().unwrap_err();
    assert!(err.is_permanent());
    assert!(queued_local.wait().unwrap_err().is_permanent());
    assert!(queued_inbound.wait().unwrap_err().is_permanent());

    // Hardware handle was dropped on its dedicated thread immediately.
    dropped_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("handle dropped immediately on permanent invalidation");
    assert!(spy.dropped.load(Ordering::SeqCst));

    // Invalidation listener fired with the reason.
    let reasons = listener_reasons.lock().unwrap().clone();
    assert_eq!(reasons, vec!["TPM_RC_INTEGRITY: key erased"]);

    // Subsequent calls fail immediately without touching hardware again.
    let attempts_at_invalidation = spy.attempts.load(Ordering::SeqCst);
    let err_after = signer
        .sign_with_context(b"after-invalidation", &SignContext::local())
        .unwrap_err();
    assert!(err_after.is_permanent());
    assert_eq!(
        spy.attempts.load(Ordering::SeqCst),
        attempts_at_invalidation
    );

    let snap = signer.signing_metrics().unwrap();
    assert_eq!(snap.inbound.permanent_failures, 1);
    assert_eq!(snap.local.invalidated, 2);
    assert_eq!(snap.inbound.invalidated, 1);
}

#[test]
fn bounded_software_pool_enforces_parallelism_limit_fairness_eviction_and_invalidation() {
    let clock = FakeSigningClock::new();
    let signer_inner = SoftwareMlDsa87Signer::from_seed(&[0x99; 32]);
    let identity = signer_inner.identity().clone();

    struct GatedSoftwareJob {
        inner: SoftwareMlDsa87Signer,
        barrier: Arc<Barrier>,
        gated: AtomicBool,
        fail_permanent: AtomicBool,
        active_now: AtomicUsize,
        peak_active: AtomicUsize,
        entered_tx: Mutex<mpsc::Sender<Vec<u8>>>,
        release_rx: Mutex<mpsc::Receiver<()>>,
    }

    impl SoftwareSigningJob for GatedSoftwareJob {
        fn sign_attempt(
            &self,
            message: &[u8],
            guard: &AttemptGuard,
        ) -> Result<Vec<u8>, JobFailure> {
            let cur = self.active_now.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak_active.fetch_max(cur, Ordering::SeqCst);
            if self.gated.load(Ordering::SeqCst) {
                let _ = self.entered_tx.lock().unwrap().send(message.to_vec());
                self.barrier.wait();
                let _ = self.release_rx.lock().unwrap().recv();
            }
            let result = if self.fail_permanent.load(Ordering::SeqCst) {
                Err(JobFailure::Permanent("corrupt software key".to_owned()))
            } else {
                guard.check()?;
                self.inner.sign(message).map_err(JobFailure::from)
            };
            self.active_now.fetch_sub(1, Ordering::SeqCst);
            result
        }
    }

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let job = Arc::new(GatedSoftwareJob {
        inner: signer_inner,
        barrier: Arc::new(Barrier::new(2)),
        gated: AtomicBool::new(true),
        fail_permanent: AtomicBool::new(false),
        active_now: AtomicUsize::new(0),
        peak_active: AtomicUsize::new(0),
        entered_tx: Mutex::new(entered_tx),
        release_rx: Mutex::new(release_rx),
    });

    let scheduled = ScheduledSigner::new_software_job(
        identity,
        Arc::clone(&job) as Arc<dyn SoftwareSigningJob>,
        test_config(Arc::clone(&clock)).with_software_workers(2),
    );
    let signer = IdentitySigner::new(scheduled);

    // 2 active jobs run in parallel across the 2 bounded software workers.
    let active1 = signer
        .submit_with_context(b"sw-active-1".to_vec(), &SignContext::inbound())
        .unwrap();
    let active2 = signer
        .submit_with_context(b"sw-active-2".to_vec(), &SignContext::inbound())
        .unwrap();
    entered_rx.recv().unwrap();
    entered_rx.recv().unwrap();
    assert_eq!(job.peak_active.load(Ordering::SeqCst), 2);

    // 16 inbound jobs fill the waiting queue; 17th fails fast.
    let mut queued: Vec<_> = (0..MAX_WAITING_SIGNATURES)
        .map(|i| {
            signer
                .submit_with_context(format!("sw-in-{i}").into_bytes(), &SignContext::inbound())
                .unwrap()
        })
        .collect();
    assert!(
        signer
            .submit_with_context(b"sw-overflow".to_vec(), &SignContext::inbound())
            .is_err()
    );

    // Local arrival evicts newest inbound borrower.
    let local_job = signer
        .submit_with_context(b"sw-local".to_vec(), &SignContext::local())
        .unwrap();
    let evicted = queued.pop().unwrap();
    assert!(evicted.wait().is_err());

    // Release both active software jobs; all remaining complete cleanly.
    job.gated.store(false, Ordering::SeqCst);
    release_tx.send(()).unwrap();
    release_tx.send(()).unwrap();

    for (msg, h) in [
        (b"sw-active-1".as_slice(), active1),
        (b"sw-active-2".as_slice(), active2),
        (b"sw-local".as_slice(), local_job),
    ] {
        let sig = h.wait().unwrap();
        signer.identity().verify(msg, &sig).unwrap();
    }
    for (i, h) in queued.into_iter().enumerate() {
        let msg = format!("sw-in-{i}").into_bytes();
        let sig = h.wait().unwrap();
        signer.identity().verify(&msg, &sig).unwrap();
    }

    let snap = signer.signing_metrics().unwrap();
    assert_eq!(snap.max_workers, 2);
    assert_eq!(snap.spawned_workers, 2);
    assert_eq!(snap.peak_active_jobs, 2);
    assert_eq!(snap.peak_waiting, 16);
    assert_eq!(snap.inbound.evicted_for_local, 1);

    // Permanent failure invalidates software pool immediately too.
    job.fail_permanent.store(true, Ordering::SeqCst);
    assert!(
        signer
            .sign_with_context(b"sw-perm", &SignContext::local())
            .unwrap_err()
            .is_permanent()
    );
    assert!(
        signer
            .sign_with_context(b"sw-after-perm", &SignContext::local())
            .unwrap_err()
            .is_permanent()
    );
}

#[test]
fn observer_and_metrics_record_queue_delay_and_outcomes_without_secrets() {
    let clock = FakeSigningClock::new();
    let (obs_tx, obs_rx) = mpsc::channel::<SignMeasurement>();

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (signer, _spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        test_config(Arc::clone(&clock)).with_observer(Arc::new(move |m| {
            let _ = obs_tx.send(m);
        })),
    );

    let secret_payload = b"TOP_SECRET_ENROLLMENT_TOKEN_DO_NOT_LEAK";
    let active = signer
        .submit_with_context(secret_payload.to_vec(), &SignContext::inbound())
        .unwrap();
    entered_rx.recv().unwrap();

    let queued = signer
        .submit_with_context(b"SECRET_PAYLOAD_2".to_vec(), &SignContext::local())
        .unwrap();

    clock.advance(Duration::from_millis(125));
    release_tx.send(()).unwrap();
    active.wait().unwrap();
    queued.wait().unwrap();

    let measurements = vec![
        obs_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        obs_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    ];
    let local_m = measurements
        .iter()
        .find(|m| m.origin == SignOrigin::Local)
        .unwrap();
    assert_eq!(local_m.outcome, SignOutcome::Succeeded);
    assert_eq!(local_m.queue_delay, Duration::from_millis(125));

    let snap = signer.signing_metrics().unwrap();
    assert_eq!(snap.local.queue_delay_max, Duration::from_millis(125));
    assert_eq!(snap.local.succeeded, 1);
    assert_eq!(snap.inbound.succeeded, 1);

    let debug_dump = format!("{measurements:?} {snap:?} {signer:?}");
    assert!(!debug_dump.contains("TOP_SECRET_ENROLLMENT_TOKEN"));
    assert!(!debug_dump.contains("SECRET_PAYLOAD_2"));
}

#[test]
fn pending_signature_future_wakes_without_tokio_runtime() {
    struct CountingWake(AtomicUsize);
    impl Wake for CountingWake {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (signer, _spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        test_config(Arc::clone(&clock)),
    );

    let mut pending = signer
        .submit_with_context(b"async-no-tokio".to_vec(), &SignContext::local())
        .unwrap();
    entered_rx.recv().unwrap();

    let wake = Arc::new(CountingWake(AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&wake));
    let mut cx = Context::from_waker(&waker);

    assert!(matches!(
        std::pin::Pin::new(&mut pending).poll(&mut cx),
        Poll::Pending
    ));
    release_tx.send(()).unwrap();

    while wake.0.load(Ordering::SeqCst) == 0 {
        thread::yield_now();
    }
    let sig = match std::pin::Pin::new(&mut pending).poll(&mut cx) {
        Poll::Ready(res) => res.unwrap(),
        Poll::Pending => panic!("future must be ready after waker fired"),
    };
    signer.identity().verify(b"async-no-tokio", &sig).unwrap();
}

#[test]
fn thread_local_sign_context_scopes_and_restores_across_nesting() {
    assert!(current_sign_context().is_none());
    let outer = SignContext::inbound();
    let inner = SignContext::local();
    with_sign_context(&outer, || {
        assert_eq!(current_sign_context().unwrap().origin, SignOrigin::Inbound);
        with_sign_context(&inner, || {
            assert_eq!(current_sign_context().unwrap().origin, SignOrigin::Local);
        });
        assert_eq!(current_sign_context().unwrap().origin, SignOrigin::Inbound);
    });
    assert!(current_sign_context().is_none());
}

#[test]
fn queued_expiry_and_shutdown_free_waiting_capacity_immediately() {
    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let (signer, _spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        test_config(Arc::clone(&clock)),
    );

    let active = signer
        .submit_with_context(b"active".to_vec(), &SignContext::inbound())
        .unwrap();
    entered_rx.recv().unwrap();

    // Fill all 16 waiting slots with 1s enclosing deadline.
    let deadline_1s = clock.now() + Duration::from_secs(1);
    let mut expiring = Vec::new();
    for i in 0..MAX_WAITING_SIGNATURES {
        expiring.push(
            signer
                .submit_with_context(
                    format!("exp-{i}").into_bytes(),
                    &SignContext::inbound().with_enclosing_deadline(deadline_1s),
                )
                .unwrap(),
        );
    }
    assert!(
        signer
            .submit_with_context(b"overflow".to_vec(), &SignContext::inbound())
            .is_err()
    );

    // Advance 1s: all 16 queued jobs expire; a new arrival immediately purges them
    // and claims waiting capacity.
    clock.advance(Duration::from_secs(1));
    let fresh = signer
        .submit_with_context(b"fresh-after-expiry".to_vec(), &SignContext::inbound())
        .expect("expired waiting slots must be freed immediately");
    assert_eq!(signer.signing_metrics().unwrap().waiting_total(), 1);
    for h in expiring {
        assert!(h.wait().unwrap_err().is_transient());
    }

    release_tx.send(()).unwrap();
    active.wait().unwrap();
    let sig = fresh.wait().unwrap();
    signer
        .identity()
        .verify(b"fresh-after-expiry", &sig)
        .unwrap();
}

#[test]
fn async_pending_signature_wakes_on_system_clock_deadline_without_tokio() {
    struct SignalWake(mpsc::SyncSender<()>);
    impl Wake for SignalWake {
        fn wake(self: Arc<Self>) {
            let _ = self.0.try_send(());
        }
        fn wake_by_ref(self: &Arc<Self>) {
            let _ = self.0.try_send(());
        }
    }

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (signer, _spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        SigningSchedulerConfig::default()
            .with_sign_timeout(Duration::from_millis(60))
            .with_shutdown_timeout(Duration::from_millis(200)),
    );

    let mut pending = signer
        .submit_with_context(b"stuck-async-system-clock".to_vec(), &SignContext::local())
        .unwrap();
    entered_rx.recv().unwrap();

    let (wake_tx, wake_rx) = mpsc::sync_channel(4);
    let waker = Waker::from(Arc::new(SignalWake(wake_tx)));
    let mut cx = Context::from_waker(&waker);

    assert!(matches!(
        std::pin::Pin::new(&mut pending).poll(&mut cx),
        Poll::Pending
    ));
    wake_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("SystemSigningClock deadline timer must wake PendingSignature without Tokio");

    let err = match std::pin::Pin::new(&mut pending).poll(&mut cx) {
        Poll::Ready(Err(err)) => err,
        other => panic!("expected Ready(Err(TimedOut)), got {other:?}"),
    };
    assert!(err.is_transient());

    release_tx.send(()).unwrap();
    signer
        .sign_with_context(b"recover-after-async-timeout", &SignContext::local())
        .unwrap();
    assert_eq!(signer.signing_metrics().unwrap().late_results_discarded, 1);
}

#[test]
fn invalidation_listener_dropping_last_signer_does_not_deadlock_or_corrupt_queued_outcomes() {
    let clock = FakeSigningClock::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (obs_tx, obs_rx) = mpsc::channel::<SignMeasurement>();

    // Use a real 5s shutdown_timeout so any self-deadlock on the worker thread
    // would visibly stall for 5s.
    let config = SigningSchedulerConfig::default()
        .with_clock(clock)
        .with_shutdown_timeout(Duration::from_secs(5))
        .with_observer(Arc::new(move |m| {
            let _ = obs_tx.send(m);
        }));
    let (signer, _spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Permanent("TPM_RC_INTEGRITY: key wiped")),
        }],
        config,
    );

    // Move the ONLY `IdentitySigner` into a slot that the InvalidationListener
    // drops synchronously on the hardware worker thread!
    let held_signer: Arc<Mutex<Option<IdentitySigner>>> = Arc::new(Mutex::new(Some(signer)));
    let held_for_listener = Arc::clone(&held_signer);
    held_signer
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .register_invalidation_listener(Arc::new(move |_reason| {
            // Drops the last Arc<ScheduledSigner> ON the signing worker thread.
            let dropped = held_for_listener.lock().unwrap().take();
            drop(dropped);
        }));

    let active = held_signer
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .submit_with_context(b"perm-active".to_vec(), &SignContext::inbound())
        .unwrap();
    entered_rx.recv().unwrap();

    let queued_local = held_signer
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .submit_with_context(b"perm-queued-local".to_vec(), &SignContext::local())
        .unwrap();
    let queued_inbound = held_signer
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .submit_with_context(b"perm-queued-inbound".to_vec(), &SignContext::inbound())
        .unwrap();

    let started = std::time::Instant::now();
    release_tx.send(()).unwrap();

    // Active AND both queued jobs MUST fail immediately with Permanent (not Shutdown/Transient)
    // and MUST NOT stall for the 5s shutdown_timeout.
    let active_err = active.wait().unwrap_err();
    let local_err = queued_local.wait().unwrap_err();
    let inbound_err = queued_inbound.wait().unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "dropping last ScheduledSigner from InvalidationListener must not self-deadlock (took {:?})",
        started.elapsed()
    );
    assert!(active_err.is_permanent(), "{active_err:?}");
    assert!(local_err.is_permanent(), "{local_err:?}");
    assert!(inbound_err.is_permanent(), "{inbound_err:?}");
    assert!(held_signer.lock().unwrap().is_none());

    let measurements: Vec<SignMeasurement> = (0..3)
        .map(|_| obs_rx.recv_timeout(Duration::from_secs(1)).unwrap())
        .collect();
    assert_eq!(
        measurements
            .iter()
            .filter(|m| m.outcome == SignOutcome::PermanentFailure)
            .count(),
        1
    );
    assert_eq!(
        measurements
            .iter()
            .filter(|m| m.outcome == SignOutcome::Invalidated)
            .count(),
        2
    );
    assert_eq!(
        measurements
            .iter()
            .filter(|m| m.outcome == SignOutcome::Shutdown)
            .count(),
        0,
        "queued jobs must be Invalidated, never Shutdown: {measurements:?}"
    );
}

#[test]
fn pending_signature_deduplicates_system_timer_and_releases_waker_on_complete_or_drop() {
    struct CountingWake(AtomicUsize);
    impl Wake for CountingWake {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (signer, _spy, _steps) = spawn_scripted(
        vec![Step::Gate {
            entered: entered_tx,
            release: release_rx,
            after: Box::new(Step::Sign),
        }],
        SigningSchedulerConfig::default()
            .with_sign_timeout(Duration::from_secs(5))
            .with_shutdown_timeout(Duration::from_millis(200)),
    );

    let active = signer
        .submit_with_context(b"gate".to_vec(), &SignContext::inbound())
        .unwrap();
    entered_rx.recv().unwrap();

    let baseline = crate::scheduler::system_timer_active_count();
    let mut queued = signer
        .submit_with_context(b"repeated-polls".to_vec(), &SignContext::local())
        .unwrap();

    // Poll 50 times with distinct Waker instances: timer must deduplicate in place
    // rather than retaining 50 separate entries for 5 seconds.
    for _ in 0..50 {
        let waker = Waker::from(Arc::new(CountingWake(AtomicUsize::new(0))));
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(
            std::pin::Pin::new(&mut queued).poll(&mut cx),
            Poll::Pending
        ));
    }
    let after_polls = crate::scheduler::system_timer_active_count();
    assert!(
        after_polls <= baseline + 1,
        "repeated polls must deduplicate timer entry (baseline={baseline}, after_polls={after_polls})"
    );

    // Dropping the pending future immediately removes its timer entry and waker.
    drop(queued);
    assert!(
        crate::scheduler::system_timer_active_count() <= baseline,
        "dropping PendingSignature must remove its timer entry immediately"
    );

    // Poll a second pending future, then complete it -> Poll::Ready removes timer entry too.
    let mut completing = signer
        .submit_with_context(b"complete-cleans-timer".to_vec(), &SignContext::local())
        .unwrap();
    let waker = Waker::from(Arc::new(CountingWake(AtomicUsize::new(0))));
    let mut cx = Context::from_waker(&waker);
    assert!(matches!(
        std::pin::Pin::new(&mut completing).poll(&mut cx),
        Poll::Pending
    ));
    release_tx.send(()).unwrap();
    active.wait().unwrap();
    loop {
        if let Poll::Ready(res) = std::pin::Pin::new(&mut completing).poll(&mut cx) {
            res.unwrap();
            break;
        }
        thread::yield_now();
    }
    assert!(
        crate::scheduler::system_timer_active_count() <= baseline,
        "Poll::Ready must remove its timer entry immediately"
    );
}

/// Whoever lets go of a key is to find it closed, as another may need its room
/// in the hardware, even where its worker was already closing it.
#[test]
fn dropping_the_signer_waits_for_its_worker_to_have_closed_the_handle() {
    struct SlowToClose {
        closing: mpsc::Sender<()>,
        closed: Arc<AtomicBool>,
    }
    impl HardwareSigningJob for SlowToClose {
        fn sign_attempt(
            &mut self,
            _message: &[u8],
            _guard: &AttemptGuard,
        ) -> Result<Vec<u8>, JobFailure> {
            unreachable!("nothing is signed")
        }
        fn reopen(&mut self) -> Result<(), JobFailure> {
            unreachable!("nothing is signed")
        }
    }
    impl Drop for SlowToClose {
        fn drop(&mut self) {
            self.closing.send(()).unwrap();
            thread::sleep(Duration::from_millis(50));
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    let (closing, closing_rx) = mpsc::channel();
    let closed = Arc::new(AtomicBool::new(false));
    let job = SlowToClose {
        closing,
        closed: Arc::clone(&closed),
    };
    let key = SoftwareMlDsa87Signer::from_seed(&[0x42; 32]);
    let identity = CanonicalIdentity::hardware_ml_dsa_87(key.public_key_bytes());
    let signer = ScheduledSigner::spawn_hardware(
        move || Ok((identity, job)),
        SigningSchedulerConfig::default().with_shutdown_timeout(Duration::from_secs(5)),
    )
    .expect("spawn");

    signer.shutdown();
    closing_rx.recv().unwrap();
    drop(signer);
    assert!(closed.load(Ordering::SeqCst));
}
