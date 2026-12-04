//! What signs with a hardware-backed identity key (ADR-0097): one
//! dedicated thread per loaded key, which alone holds the platform's
//! handle to it, so a Windows CNG handle is never used from two threads at
//! once and the frames of `/dev/tpmrm0` never interleave, with no lock
//! around either; and which closes that handle once nothing signs with the
//! key any more.
//!
//! A signature is asked for in the middle of a TLS handshake, on an async
//! worker, and a discrete TPM takes 70–120 ms to answer. So each request
//! waits in a short queue, fails at once where that queue is full rather
//! than parking a thread for each of a burst of handshakes, is given up on
//! after a timeout well inside the handshake's own, and, on a runtime with
//! workers to spare, hands its worker's other tasks to another while it
//! waits.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::anyhow;
use tokio::runtime::RuntimeFlavor;

use super::HardwareError;
use crate::signer::Signer;

/// How long a signature by a hardware-backed key may take, waiting its
/// turn included, before it is given up on, where nothing says otherwise:
/// far longer than any TPM takes, and well inside the 10 s a TLS handshake
/// has.
pub(crate) const IDENTITY_SIGN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the signing thread waits before asking a busy chip again,
/// where nothing says otherwise.
pub(crate) const BUSY_RETRY_BACKOFF: Duration = Duration::from_millis(20);
/// How many signatures may wait their turn at once: past it, the next fails
/// at once.
const QUEUED_SIGNATURES: usize = 16;
/// How many times a signature is asked of a chip answering that it is busy
/// before the signature fails.
pub(super) const BUSY_ATTEMPTS: usize = 3;

/// How a hardware-backed key signs: how long a signature may take, and how
/// long a busy chip is left before it is asked again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HardwareSigning {
    pub(crate) sign_timeout: Duration,
    pub(crate) busy_backoff: Duration,
}

impl Default for HardwareSigning {
    fn default() -> Self {
        Self {
            sign_timeout: IDENTITY_SIGN_TIMEOUT,
            busy_backoff: BUSY_RETRY_BACKOFF,
        }
    }
}

/// A platform's handle to one hardware-backed key, as its signing thread
/// holds it: dropped on that thread once nothing signs with the key, which
/// is how its handle is closed.
pub(crate) trait SigningHandle: Send + 'static {
    /// The ASN.1 DER ECDSA signature by the key of the SHA-256 digest of
    /// `message`.
    fn sign(&mut self, message: &[u8]) -> Result<Vec<u8>, HandleFailure>;

    /// Opens the key again, as the handle no longer reaches it: after the
    /// machine slept or the TPM was reset.
    fn reopen(&mut self) -> Result<(), HardwareError>;
}

/// Why a [`SigningHandle`] did not sign, as its signing thread acts on it.
#[derive(Debug)]
pub(crate) enum HandleFailure {
    /// The chip is busy, and may sign when asked again shortly.
    #[cfg_attr(
        all(target_os = "macos", not(test)),
        expect(dead_code, reason = "only a TPM is busy, and macOS has none")
    )]
    Busy(anyhow::Error),
    /// The handle no longer reaches the key, and may once the key is opened
    /// again.
    #[cfg_attr(
        all(target_os = "macos", not(test)),
        expect(
            dead_code,
            reason = "only a TPM loses a key's handle, and macOS has none"
        )
    )]
    HandleLost(anyhow::Error),
    /// The signature failed as said, and asking again would not help.
    Failed(HardwareError),
}

/// A request for a signature, as the signing thread takes it: the message,
/// where to answer, and when its asker gives up on it.
struct Request {
    message: Vec<u8>,
    answer: SyncSender<Result<Vec<u8>, HardwareError>>,
    given_up_at: Instant,
}

/// Signs with one hardware-backed key, on a thread of the key's own.
///
/// Dropping it closes the key's handle before the drop returns, so the key
/// can be deleted then: a platform may refuse to delete a key a handle is
/// still open on, or leave it half deleted. It waits for that no longer
/// than a signature may take, in case the hardware has wedged mid-signature.
pub(crate) struct HardwareSigner {
    public_key: Vec<u8>,
    /// Where requests are sent, until the signer is dropped.
    requests: Option<SyncSender<Request>>,
    /// Whether the signer is being dropped, so nobody waits for any
    /// signature still queued.
    closing: Arc<AtomicBool>,
    /// Told, by being dropped, once the signing thread has closed the key's
    /// handle and ended.
    ended: std::sync::Mutex<mpsc::Receiver<()>>,
    sign_timeout: Duration,
}

impl HardwareSigner {
    /// The signer of the key `open` opens, on a thread of its own, which
    /// `open` runs on first: the key's DER SubjectPublicKeyInfo and its
    /// handle, or why it could not be opened.
    pub(crate) fn spawn<H: SigningHandle>(
        open: impl FnOnce() -> Result<(Vec<u8>, H), HardwareError> + Send + 'static,
        signing: HardwareSigning,
    ) -> Result<Self, HardwareError> {
        let (requests, waiting) = mpsc::sync_channel::<Request>(QUEUED_SIGNATURES);
        let (opened, opening) = mpsc::sync_channel(1);
        let (end, ended) = mpsc::sync_channel::<()>(0);
        let closing = Arc::new(AtomicBool::new(false));
        let closed = Arc::clone(&closing);
        thread::Builder::new()
            .name("shaman-hw-signer".to_owned())
            .spawn(move || {
                // Dropped last, once the handle is closed.
                let _end = end;
                let mut handle = match open() {
                    Ok((public_key, handle)) => {
                        let _ = opened.send(Ok(public_key));
                        handle
                    }
                    Err(refused) => {
                        let _ = opened.send(Err(refused));
                        return;
                    }
                };
                while let Ok(request) = waiting.recv() {
                    // Nobody waits for a signature given up on, nor for any
                    // still queued once the signer is dropped.
                    if closed.load(Ordering::Acquire) || Instant::now() >= request.given_up_at {
                        continue;
                    }
                    let signed = sign_healing(&mut handle, &request.message, signing.busy_backoff);
                    let _ = request.answer.send(signed);
                }
            })
            .map_err(|error| {
                HardwareError::Transient(anyhow!(error).context("start the key's signing thread"))
            })?;
        let public_key = opening.recv().unwrap_or_else(|_| {
            Err(HardwareError::Transient(anyhow!(
                "the key's signing thread ended before it opened the key"
            )))
        })?;
        Ok(Self {
            public_key,
            requests: Some(requests),
            closing,
            ended: std::sync::Mutex::new(ended),
            sign_timeout: signing.sign_timeout,
        })
    }

    /// Asks the signing thread for the signature of `message`, failing at
    /// once where too many wait their turn already: where to wait for it.
    fn submit(
        &self,
        message: &[u8],
    ) -> Result<mpsc::Receiver<Result<Vec<u8>, HardwareError>>, HardwareError> {
        let (answer, answered) = mpsc::sync_channel(1);
        let request = Request {
            message: message.to_vec(),
            answer,
            given_up_at: Instant::now() + self.sign_timeout,
        };
        let requests = self
            .requests
            .as_ref()
            .expect("requests are sent until the drop");
        match requests.try_send(request) {
            Ok(()) => Ok(answered),
            Err(TrySendError::Full(_)) => Err(HardwareError::Transient(anyhow!(
                "{QUEUED_SIGNATURES} signatures are waiting on the key already"
            ))),
            Err(TrySendError::Disconnected(_)) => Err(HardwareError::Transient(anyhow!(
                "the key's signing thread has ended"
            ))),
        }
    }

    /// The signature of `message`, waiting on the signing thread for it no
    /// longer than the timeout.
    fn sign_waiting(&self, message: &[u8]) -> Result<Vec<u8>, HardwareError> {
        match self.submit(message)?.recv_timeout(self.sign_timeout) {
            Ok(signed) => signed,
            Err(RecvTimeoutError::Timeout) => Err(HardwareError::Transient(anyhow!(
                "the key did not sign within {:?}",
                self.sign_timeout
            ))),
            Err(RecvTimeoutError::Disconnected) => Err(HardwareError::Transient(anyhow!(
                "the key's signing thread ended without answering"
            ))),
        }
    }
}

impl Drop for HardwareSigner {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        drop(self.requests.take());
        let timeout = self.sign_timeout;
        let ended = self
            .ended
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ended = blocking(|| ended.recv_timeout(timeout));
        if let Err(RecvTimeoutError::Timeout) = ended {
            tracing::warn!(
                "a hardware-backed key's signing thread did not close its handle within {:?}, and \
                 is left to close it once the hardware answers",
                self.sign_timeout
            );
        }
    }
}

impl Signer for HardwareSigner {
    fn public_key(&self) -> Vec<u8> {
        self.public_key.clone()
    }

    fn sign(&self, message: &[u8]) -> anyhow::Result<Vec<u8>> {
        blocking(|| self.sign_waiting(message)).map_err(anyhow::Error::new)
    }
}

/// Runs `wait`, which blocks: on a worker of a multi-threaded Tokio runtime,
/// handing that worker's other tasks to another while it does, and
/// otherwise inline — on a current-thread runtime, which has no other
/// worker, and off any runtime's workers, as a blocking task is.
fn blocking<T>(wait: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) if runtime.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(wait)
        }
        _ => wait(),
    }
}

/// Waits for a chip that answered busy `attempts` times so far before it is
/// asked again: `backoff` for each time, so a chip busy for longer is left
/// longer.
pub(super) fn wait_out_busy(backoff: Duration, attempts: usize) {
    thread::sleep(backoff * u32::try_from(attempts).unwrap_or(u32::MAX));
}

/// The signature of `message` by `handle`, asking a busy chip again a few
/// times, `backoff` apart, and opening a key whose handle was lost once
/// more; a failure that asking again would not help is answered at once.
fn sign_healing(
    handle: &mut impl SigningHandle,
    message: &[u8],
    backoff: Duration,
) -> Result<Vec<u8>, HardwareError> {
    let mut busy = 0;
    let mut reopened = false;
    loop {
        match handle.sign(message) {
            Ok(signature) => return Ok(signature),
            Err(HandleFailure::Busy(why)) => {
                busy += 1;
                if busy >= BUSY_ATTEMPTS {
                    tracing::warn!(
                        "a hardware-backed key stayed busy over {BUSY_ATTEMPTS} attempts to sign: \
                         {why:#}"
                    );
                    return Err(HardwareError::FixableBlock(super::HardwareCause::TpmBusy));
                }
                wait_out_busy(backoff, busy);
            }
            Err(HandleFailure::HandleLost(why)) => {
                if reopened {
                    return Err(HardwareError::Transient(
                        why.context("the key was lost again once opened again"),
                    ));
                }
                reopened = true;
                tracing::info!("opening a hardware-backed key again, its handle lost: {why:#}");
                handle.reopen()?;
            }
            Err(HandleFailure::Failed(failed)) => return Err(failed),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    };

    use rcgen::{KeyPair, PublicKeyData};

    use super::*;
    use crate::{
        serving::hardware::{HardwareCause, PermanentLossReason},
        signer::{IdentitySigner, SoftwareSigner},
    };

    /// What a [`ScriptedHandle`] answers next.
    enum Step {
        Sign,
        Busy,
        Lost,
        Refuse,
        /// Waits for a word on the channel, then signs.
        Wait(mpsc::Receiver<()>),
    }

    /// What a test sees of a [`ScriptedHandle`] from outside its thread.
    #[derive(Default)]
    struct Seen {
        signs: AtomicUsize,
        reopens: AtomicUsize,
        /// Which thread each signature was made on.
        threads: Mutex<Vec<thread::ThreadId>>,
        /// Told once the handle is dropped.
        dropped: Mutex<Option<mpsc::Sender<()>>>,
        /// Told as a signature begins.
        began: Mutex<Option<mpsc::Sender<()>>>,
    }

    /// A handle over a software key, which answers as its script says,
    /// and signs once the script runs out.
    struct ScriptedHandle {
        key: SoftwareSigner,
        script: Arc<Mutex<Vec<Step>>>,
        seen: Arc<Seen>,
    }

    impl SigningHandle for ScriptedHandle {
        fn sign(&mut self, message: &[u8]) -> Result<Vec<u8>, HandleFailure> {
            self.seen.signs.fetch_add(1, AtomicOrdering::SeqCst);
            self.seen
                .threads
                .lock()
                .unwrap()
                .push(thread::current().id());
            if let Some(began) = self.seen.began.lock().unwrap().as_ref() {
                let _ = began.send(());
            }
            let step = {
                let mut script = self.script.lock().unwrap();
                if script.is_empty() {
                    Step::Sign
                } else {
                    script.remove(0)
                }
            };
            match step {
                Step::Sign => Ok(self.key.sign(message).unwrap()),
                Step::Busy => Err(HandleFailure::Busy(anyhow!("TPM_RC_RETRY"))),
                Step::Lost => Err(HandleFailure::HandleLost(anyhow!("TPM_RC_HANDLE"))),
                Step::Refuse => Err(HandleFailure::Failed(HardwareError::PermanentRefusal(
                    PermanentLossReason::LinuxTpmIntegrity,
                ))),
                Step::Wait(word) => {
                    let _ = word.recv();
                    Ok(self.key.sign(message).unwrap())
                }
            }
        }

        fn reopen(&mut self) -> Result<(), HardwareError> {
            self.seen.reopens.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(())
        }
    }

    impl Drop for ScriptedHandle {
        fn drop(&mut self) {
            if let Some(dropped) = self.seen.dropped.lock().unwrap().take() {
                let _ = dropped.send(());
            }
        }
    }

    /// A signer of a fresh key whose handle follows `script`, signing as
    /// `signing` says, and what a test sees of its handle.
    fn scripted(
        script: Vec<Step>,
        signing: HardwareSigning,
    ) -> (HardwareSigner, Arc<Seen>, Arc<Mutex<Vec<Step>>>) {
        let key = KeyPair::generate().unwrap();
        let public_key = key.subject_public_key_info();
        let seen = Arc::new(Seen::default());
        let script = Arc::new(Mutex::new(script));
        let handle = ScriptedHandle {
            key: SoftwareSigner::from_pkcs8(&key.serialize_der()).unwrap(),
            script: script.clone(),
            seen: seen.clone(),
        };
        let signer = HardwareSigner::spawn(move || Ok((public_key, handle)), signing).unwrap();
        (signer, seen, script)
    }

    fn quick() -> HardwareSigning {
        HardwareSigning {
            sign_timeout: Duration::from_secs(10),
            busy_backoff: Duration::from_millis(1),
        }
    }

    /// The hardware error a signature failed with.
    fn refused(error: &anyhow::Error) -> &HardwareError {
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<HardwareError>())
            .unwrap_or_else(|| panic!("a hardware error: {error:#}"))
    }

    /// A hardware signer signs as its key does, on one thread of its own
    /// whoever asks, and its signatures verify under the key it gives;
    /// it takes up as an identity signer, which mints a certificate with
    /// it.
    #[test]
    fn a_hardware_signer_signs_on_a_thread_of_its_own() {
        let (signer, seen, _) = scripted(vec![], quick());
        let signer = IdentitySigner::new(signer).unwrap();
        let public_key = signer.public_key().to_vec();
        let nonce = [9; shaman_relay_protocol::NONCE_LEN];
        let message =
            shaman_relay_protocol::proof_message("wss://relay.example", &nonce, &public_key);
        let signatures = thread::scope(|scope| {
            (0..4)
                .map(|_| scope.spawn(|| signer.sign(&message).unwrap()))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|signing| signing.join().unwrap())
                .collect::<Vec<_>>()
        });
        for proof in signatures {
            assert_eq!(
                shaman_relay_protocol::verify_proof(
                    "wss://relay.example",
                    &public_key,
                    &nonce,
                    &proof
                ),
                Ok(())
            );
        }
        crate::pairing::IdentityMaterial::minted(signer).unwrap();
        let threads = seen.threads.lock().unwrap().clone();
        assert!(threads.len() >= 5);
        assert!(threads.iter().all(|thread| *thread == threads[0]));
        assert_ne!(threads[0], thread::current().id());
    }

    /// A key that cannot be opened has no signer, and says why.
    #[test]
    fn a_key_that_cannot_be_opened_has_no_signer() {
        let refused = HardwareSigner::spawn::<ScriptedHandle>(
            || {
                Err(HardwareError::FixableBlock(
                    HardwareCause::LinuxTpmPermissionDenied,
                ))
            },
            quick(),
        )
        .err()
        .unwrap();
        assert!(matches!(
            refused,
            HardwareError::FixableBlock(HardwareCause::LinuxTpmPermissionDenied)
        ));
    }

    /// A busy chip is asked again a few times before the signature fails,
    /// and a signature it makes within them is answered.
    #[test]
    fn a_busy_chip_is_asked_again_a_few_times() {
        let (signer, seen, script) = scripted(vec![Step::Busy, Step::Busy], quick());
        signer.sign(b"message").unwrap();
        assert_eq!(seen.signs.load(AtomicOrdering::SeqCst), 3);

        script
            .lock()
            .unwrap()
            .extend([Step::Busy, Step::Busy, Step::Busy, Step::Busy]);
        let error = signer.sign(b"message").unwrap_err();
        assert!(matches!(
            refused(&error),
            HardwareError::FixableBlock(HardwareCause::TpmBusy)
        ));
        assert_eq!(
            seen.signs.load(AtomicOrdering::SeqCst),
            6,
            "three more attempts"
        );
    }

    /// A lost handle is opened again once, and the signature asked again;
    /// lost again at once, the signature fails, and the next is asked
    /// afresh.
    #[test]
    fn a_lost_handle_is_opened_again_once() {
        let (signer, seen, script) = scripted(vec![Step::Lost], quick());
        signer.sign(b"message").unwrap();
        assert_eq!(seen.reopens.load(AtomicOrdering::SeqCst), 1);

        script.lock().unwrap().extend([Step::Lost, Step::Lost]);
        let error = signer.sign(b"message").unwrap_err();
        assert!(matches!(refused(&error), HardwareError::Transient(_)));
        assert_eq!(seen.reopens.load(AtomicOrdering::SeqCst), 2);
        signer.sign(b"message").unwrap();
    }

    /// A permanent refusal is never asked again: the signature fails with
    /// it at once.
    #[test]
    fn a_permanent_refusal_is_never_asked_again() {
        let (signer, seen, _) = scripted(vec![Step::Refuse], quick());
        let error = signer.sign(b"message").unwrap_err();
        assert!(matches!(
            refused(&error),
            HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
        ));
        assert_eq!(seen.signs.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(seen.reopens.load(AtomicOrdering::SeqCst), 0);
    }

    /// A signature the key does not make within the timeout is given up
    /// on, and the next is made all the same once the key answers.
    #[test]
    fn a_signature_not_made_in_time_is_given_up_on() {
        let (word, wait) = mpsc::channel();
        let (signer, _, _) = scripted(
            vec![Step::Wait(wait)],
            HardwareSigning {
                sign_timeout: Duration::from_millis(50),
                ..quick()
            },
        );
        let error = signer.sign(b"message").unwrap_err();
        assert!(
            format!("{error:#}").contains("did not sign within 50ms"),
            "{error:#}"
        );
        word.send(()).unwrap();
        signer.sign(b"message").unwrap();
    }

    /// While the key signs one message, as many as the queue holds wait
    /// their turn, and the next fails at once rather than waiting; each
    /// waiting is signed once the key answers.
    #[test]
    fn a_full_queue_fails_the_next_signature_at_once() {
        let (word, wait) = mpsc::channel();
        let (began, beginning) = mpsc::channel();
        let (signer, seen, _) = scripted(vec![Step::Wait(wait)], quick());
        *seen.began.lock().unwrap() = Some(began);

        let first = signer.submit(b"first").unwrap();
        beginning.recv().unwrap();
        let waiting = (0..QUEUED_SIGNATURES)
            .map(|_| signer.submit(b"waiting").unwrap())
            .collect::<Vec<_>>();
        let error = signer.submit(b"one too many").err().unwrap();
        assert!(
            error.to_string().contains("are waiting on the key already"),
            "{error}"
        );

        word.send(()).unwrap();
        first.recv().unwrap().unwrap();
        for answered in waiting {
            answered.recv().unwrap().unwrap();
        }
    }

    /// Once nothing signs with the key any more, its handle is dropped on
    /// its thread, which ends.
    #[test]
    fn a_dropped_signer_drops_its_handle() {
        let (dropped, dropping) = mpsc::channel();
        let (signer, seen, _) = scripted(vec![], quick());
        *seen.dropped.lock().unwrap() = Some(dropped);
        let signer = IdentitySigner::new(signer).unwrap();
        let cloned = signer.clone();
        signer.sign(b"message").unwrap();
        drop(signer);
        assert!(
            dropping.recv_timeout(Duration::from_millis(50)).is_err(),
            "a clone signs with it still"
        );
        cloned.sign(b"message").unwrap();
        drop(cloned);
        dropping
            .try_recv()
            .expect("the handle is dropped before the signer's drop returns");
    }

    /// A signer dropped while its key is still busy with a signature nobody
    /// waits for any more waits no longer than a signature may take, and
    /// signs nothing still queued.
    #[test]
    fn a_signer_dropped_mid_signature_waits_no_longer_than_a_signature_may_take() {
        let (word, wait) = mpsc::channel();
        let (began, beginning) = mpsc::channel();
        let (signer, seen, _) = scripted(
            vec![Step::Wait(wait)],
            HardwareSigning {
                sign_timeout: Duration::from_millis(50),
                ..quick()
            },
        );
        *seen.began.lock().unwrap() = Some(began);
        let (dropped, dropping) = mpsc::channel();
        *seen.dropped.lock().unwrap() = Some(dropped);
        let _first = signer.submit(b"first").unwrap();
        beginning.recv().unwrap();
        let _queued = signer.submit(b"queued").unwrap();

        let dropped_at = Instant::now();
        drop(signer);
        assert!(dropped_at.elapsed() < Duration::from_secs(5));
        assert!(dropping.try_recv().is_err(), "the key is busy still");
        word.send(()).unwrap();
        dropping.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(
            seen.signs.load(AtomicOrdering::SeqCst),
            1,
            "nothing queued is signed"
        );
    }

    /// A signature waits for the key in place on a current-thread runtime
    /// and off any runtime's workers, and hands a multi-threaded runtime's
    /// worker over while it waits there, so another task on it goes on.
    #[test]
    fn a_signature_waits_however_it_is_asked_for() {
        let signer = Arc::new(scripted(vec![], quick()).0);

        signer.sign(b"outside any runtime").unwrap();

        let current = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        current.block_on(async { signer.sign(b"current thread").unwrap() });

        let multi = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .unwrap();
        multi.block_on(async {
            let blocking = Arc::clone(&signer);
            tokio::task::spawn_blocking(move || blocking.sign(b"blocking task").unwrap())
                .await
                .unwrap();

            let (word, wait) = mpsc::channel();
            let (signer, _, _) = scripted(vec![Step::Wait(wait)], quick());
            let signing = tokio::spawn(async move { signer.sign(b"worker").unwrap() });
            // The one worker signs; another task still runs, and tells
            // the key to answer.
            let other = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                word.send(()).unwrap();
            });
            tokio::time::timeout(Duration::from_secs(10), other)
                .await
                .expect("the other task runs while the key signs")
                .unwrap();
            signing.await.unwrap();
        });
    }
}
