//! Shared hardware signing configuration and handle traits used by the
//! post-quantum hardware and hybrid identity backends (ADR-0097, ADR-0115).

use std::{thread, time::Duration};

use super::HardwareError;

/// How long a signature by a hardware-backed key may take, waiting its
/// turn included, before it is given up on, where nothing says otherwise:
/// far longer than any TPM takes, and well inside the 10 s a TLS handshake
/// has.
pub(crate) const IDENTITY_SIGN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the signing thread waits before asking a busy chip again,
/// where nothing says otherwise.
pub(crate) const BUSY_RETRY_BACKOFF: Duration = Duration::from_millis(20);
/// How many times a signature is asked of a chip answering that it is busy
/// before the signature fails.
#[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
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

/// A platform's handle to one hardware-backed key component, held on its
/// dedicated signing thread.
#[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
pub(crate) trait SigningHandle: Send + 'static {
    /// The ASN.1 DER ECDSA signature by the key of the SHA-256 digest of
    /// `message`.
    fn sign(&mut self, message: &[u8]) -> Result<Vec<u8>, HandleFailure>;

    /// Opens the key again, as the handle no longer reaches it: after the
    /// machine slept or the TPM was reset.
    fn reopen(&mut self) -> Result<(), HardwareError>;
}

/// Why a [`SigningHandle`] did not sign, as its signing thread acts on it.
#[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
#[derive(Debug)]
pub(crate) enum HandleFailure {
    /// The chip is busy, and may sign when asked again shortly.
    Busy(anyhow::Error),
    /// The handle no longer reaches the key, and may once the key is opened
    /// again.
    HandleLost(anyhow::Error),
    /// The signature failed as said, and asking again would not help.
    Failed(HardwareError),
}

/// Waits for a chip that answered busy `attempts` times so far before it is
/// asked again: `backoff` for each time, so a chip busy for longer is left
/// longer.
#[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
pub(super) fn wait_out_busy(backoff: Duration, attempts: usize) {
    thread::sleep(backoff * u32::try_from(attempts).unwrap_or(u32::MAX));
}
