//! This Mac's Secure Enclave, as a Server keeps its identity key in it (ADR-0097, ADR-0116):
//! ML-DSA-87, ML-DSA-65, and P-256 keys made in the chip, which never leaves it, each named by
//! an opaque blob only this chip can use, and signing on request.
//!
//! Nothing here touches a keychain, or anything else on the disk: the caller wraps a key's blob
//! in an `AppleKeyEnvelope`, keeps it where it likes, validates the envelope BEFORE choosing an
//! algorithm initializer, and opens the key from the raw blob again. A key made and never kept
//! is gone once dropped.
//!
//! The chip is reached on macOS alone. Elsewhere only what it answers is here — [`KeyAlgorithm`],
//! [`Created`], [`Error`], and [`ErrorKind`] — so a stand-in for it can answer alike in tests on
//! every platform.

use std::fmt;

#[cfg(target_os = "macos")]
mod enclave;

#[cfg(target_os = "macos")]
pub use enclave::{Key, algorithm_support, create, create_for, is_available, supports_algorithm};

// The Swift library's answers for `shaman_se_algorithm_support`, as `swift/Enclave.swift` names them.
#[cfg(any(target_os = "macos", test))]
const SUPPORT_AVAILABLE: i32 = 0;
#[cfg(any(target_os = "macos", test))]
const SUPPORT_NO_SECURE_ENCLAVE: i32 = 1;
#[cfg(any(target_os = "macos", test))]
const SUPPORT_UNSUPPORTED_OS_VERSION: i32 = 2;
#[cfg(any(target_os = "macos", test))]
const SUPPORT_MISSING_SDK_SUPPORT: i32 = 3;

// The Swift library's answers for a call that failed, as `swift/Enclave.swift` names them.
#[cfg(any(target_os = "macos", test))]
const UNAVAILABLE: i32 = 1;
#[cfg(any(target_os = "macos", test))]
const PERMANENT_CHIP_REFUSAL: i32 = 2;
#[cfg(any(target_os = "macos", test))]
const AUTH_OR_LOCK: i32 = 3;
#[cfg(any(target_os = "macos", test))]
const ALGORITHM_UNSUPPORTED: i32 = 5;

/// Algorithm for a Secure Enclave key (ADR-0116, Spec #1130).
///
/// Tag values match `AppleEnvelopeAlgorithm` and `swift/Enclave.swift`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum KeyAlgorithm {
    /// Hardware ML-DSA-87 (macOS 26+; 2592-byte raw public key, 4627-byte pure signature).
    MlDsa87 = 1,
    /// Hardware ML-DSA-65 (macOS 26+; 1952-byte raw public key, 3309-byte pure signature).
    MlDsa65 = 2,
    /// Hardware P-256 ECDSA (macOS 11+; 91-byte DER SPKI, ASN.1 DER signature over SHA-256).
    P256 = 3,
}

impl KeyAlgorithm {
    /// Human-readable algorithm name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::MlDsa87 => "ML-DSA-87",
            Self::MlDsa65 => "ML-DSA-65",
            Self::P256 => "P-256",
        }
    }
}

impl fmt::Display for KeyAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Whether this Mac, running macOS version, and build SDK offer the Secure Enclave API for a
/// [`KeyAlgorithm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlgorithmSupport {
    /// This build and this Mac's Secure Enclave / macOS version offer the algorithm API.
    Supported,
    /// This Mac has no Secure Enclave.
    NoSecureEnclave,
    /// This binary was built with the macOS 26+ SDK, but the running macOS version is older than 26.
    UnsupportedOsVersion,
    /// This binary was built against a macOS SDK older than 26, so ML-DSA Secure Enclave APIs were
    /// not compiled in (even if the running macOS version is 26 or later).
    MissingSdkSupport,
}

impl AlgorithmSupport {
    /// Whether the Secure Enclave API for this algorithm is usable.
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Supported)
    }

    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn from_code(code: i32) -> Self {
        match code {
            SUPPORT_AVAILABLE => Self::Supported,
            SUPPORT_NO_SECURE_ENCLAVE => Self::NoSecureEnclave,
            SUPPORT_MISSING_SDK_SUPPORT => Self::MissingSdkSupport,
            SUPPORT_UNSUPPORTED_OS_VERSION => Self::UnsupportedOsVersion,
            _ => Self::UnsupportedOsVersion,
        }
    }
}

/// A key just made in the Secure Enclave: its opaque blob, which `Key::open_for` opens it from,
/// and its public key bytes (raw FIPS 204 bytes for ML-DSA-87/65, DER SubjectPublicKeyInfo for P-256).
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
    /// Confirmed lack of macOS or chip support for the requested algorithm (e.g., ML-DSA on macOS < 26).
    AlgorithmUnsupported,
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
            ALGORITHM_UNSUPPORTED => ErrorKind::AlgorithmUnsupported,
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
            (ErrorKind::AlgorithmUnsupported, true) => {
                formatter.write_str("this Mac's Secure Enclave does not support this algorithm")
            }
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
            (ALGORITHM_UNSUPPORTED, ErrorKind::AlgorithmUnsupported),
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
            Error::answered(ALGORITHM_UNSUPPORTED, 0, String::new()).to_string(),
            "this Mac's Secure Enclave does not support this algorithm"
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

    #[test]
    fn algorithm_support_codes_distinguish_missing_sdk_from_old_os() {
        assert_eq!(
            AlgorithmSupport::from_code(SUPPORT_AVAILABLE),
            AlgorithmSupport::Supported
        );
        assert!(AlgorithmSupport::Supported.is_supported());
        assert_eq!(
            AlgorithmSupport::from_code(SUPPORT_NO_SECURE_ENCLAVE),
            AlgorithmSupport::NoSecureEnclave
        );
        assert!(!AlgorithmSupport::NoSecureEnclave.is_supported());
        assert_eq!(
            AlgorithmSupport::from_code(SUPPORT_UNSUPPORTED_OS_VERSION),
            AlgorithmSupport::UnsupportedOsVersion
        );
        assert!(!AlgorithmSupport::UnsupportedOsVersion.is_supported());
        assert_eq!(
            AlgorithmSupport::from_code(SUPPORT_MISSING_SDK_SUPPORT),
            AlgorithmSupport::MissingSdkSupport
        );
        assert!(!AlgorithmSupport::MissingSdkSupport.is_supported());
        assert_eq!(
            AlgorithmSupport::from_code(99),
            AlgorithmSupport::UnsupportedOsVersion
        );
    }
}
