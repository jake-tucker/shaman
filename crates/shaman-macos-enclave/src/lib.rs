//! This Mac's Secure Enclave, as a Server keeps its identity key in it (ADR-0097): P-256 keys made in the chip, which
//! never leaves it, each named by an opaque blob only this chip can use, and signing on request.
//!
//! Nothing here touches a keychain, or anything else on the disk: the caller keeps a key's blob where it likes, and
//! opens the key from it again. A key made and never kept is gone once dropped.
//!
//! The chip is reached on macOS alone. Elsewhere only what it answers is here — [`Created`], [`Error`] and
//! [`ErrorKind`] — so a stand-in for it can answer alike in tests on every platform.

use std::fmt;

#[cfg(target_os = "macos")]
mod enclave;

#[cfg(target_os = "macos")]
pub use enclave::{Key, create, is_available};

// The Swift library's answers for a call that failed, as `swift/Enclave.swift` names them.
#[cfg(any(target_os = "macos", test))]
const UNAVAILABLE: i32 = 1;
#[cfg(any(target_os = "macos", test))]
const PERMANENT_CHIP_REFUSAL: i32 = 2;
#[cfg(any(target_os = "macos", test))]
const AUTH_OR_LOCK: i32 = 3;

/// A key just made in the Secure Enclave: its blob, which `Key::open` opens it from, and its DER
/// SubjectPublicKeyInfo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    pub blob: Vec<u8>,
    pub public_key: Vec<u8>,
}

/// Why the Secure Enclave did not do as asked, by kind, and as it said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    error_code: i64,
    message: String,
}

/// What kind of failure an [`Error`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// This Mac has no Secure Enclave.
    Unavailable,
    /// The Secure Enclave refuses the key for good: one another Mac's chip made, or one invalidated
    /// (`CryptoTokenKit` `-3` or `-10`, or the Apple Keystore's refusal).
    PermanentChipRefusal,
    /// The Secure Enclave asks for this Mac to be unlocked first (`CryptoTokenKit` `-9`, Security's
    /// `errSecInteractionNotAllowed`, or LocalAuthentication's `notInteractive`).
    AuthOrLock,
    /// It failed otherwise, as its code and message say.
    Other,
}

impl Error {
    /// The error of kind `kind`, decided by an `NSError` whose code is `error_code`, as `message` says: as the chip
    /// answers, or a stand-in for it in a test.
    pub fn new(kind: ErrorKind, error_code: i64, message: impl Into<String>) -> Self {
        Self {
            kind,
            error_code,
            message: message.into(),
        }
    }

    /// The error a call the Swift library answered with `answer` failed with.
    #[cfg(any(target_os = "macos", test))]
    fn answered(answer: i32, error_code: i64, message: String) -> Self {
        let kind = match answer {
            UNAVAILABLE => ErrorKind::Unavailable,
            PERMANENT_CHIP_REFUSAL => ErrorKind::PermanentChipRefusal,
            AUTH_OR_LOCK => ErrorKind::AuthOrLock,
            _ => ErrorKind::Other,
        };
        Self::new(kind, error_code, message)
    }

    /// What kind of failure it is.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The `NSError.code` of the error that decided its kind, or of the outermost error where none did: `0` where
    /// the chip answered with no error at all, as a Mac without one does.
    pub fn error_code(&self) -> i64 {
        self.error_code
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.kind, self.message.is_empty()) {
            (ErrorKind::Unavailable, true) => formatter.write_str("this Mac has no Secure Enclave"),
            (_, true) => write!(formatter, "the Secure Enclave failed ({})", self.error_code),
            (_, false) => formatter.write_str(&self.message),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each code the Swift library answers is told apart by kind, and an error with no words of its own says what
    /// failed.
    #[test]
    fn each_code_is_told_apart_by_kind() {
        for (code, kind) in [
            (UNAVAILABLE, ErrorKind::Unavailable),
            (PERMANENT_CHIP_REFUSAL, ErrorKind::PermanentChipRefusal),
            (AUTH_OR_LOCK, ErrorKind::AuthOrLock),
            (4, ErrorKind::Other),
            (99, ErrorKind::Other),
        ] {
            assert_eq!(Error::answered(code, -3, String::new()).kind(), kind);
        }
        assert_eq!(
            Error::answered(UNAVAILABLE, 0, String::new()).to_string(),
            "this Mac has no Secure Enclave"
        );
        assert_eq!(
            Error::answered(4, -7, String::new()).to_string(),
            "the Secure Enclave failed (-7)"
        );
        let error = Error::answered(
            PERMANENT_CHIP_REFUSAL,
            -3,
            "CryptoTokenKit -3: corrupted".to_owned(),
        );
        assert_eq!(error.to_string(), "CryptoTokenKit -3: corrupted");
        assert_eq!(error.error_code(), -3);
    }
}
