//! This Mac's Secure Enclave, as a Server keeps its identity key in it (ADR-0097): P-256 keys made in the chip, which
//! never leaves it, each named by an opaque blob only this chip can use, and signing on request.
//!
//! Nothing here touches a keychain, or anything else on the disk: the caller keeps a key's blob where it likes, and
//! opens the key from it again. A key made and never kept is gone once dropped.
//!
//! The crate is empty off macOS.
#![cfg(target_os = "macos")]

use std::{ffi::c_void, fmt, ptr::NonNull, slice};

// The Swift library's codes, as `swift/Enclave.swift` names them.
const OK: i32 = 0;
const UNAVAILABLE: i32 = 1;
const PERMANENT_CHIP_REFUSAL: i32 = 2;
const AUTH_OR_LOCK: i32 = 3;

unsafe extern "C" {
    fn shaman_se_is_available() -> bool;
    fn shaman_se_create(
        out_blob: *mut *mut u8,
        out_blob_len: *mut usize,
        out_spki: *mut *mut u8,
        out_spki_len: *mut usize,
        out_os_status: *mut i64,
        out_message: *mut *mut u8,
        out_message_len: *mut usize,
    ) -> i32;
    fn shaman_se_open(
        blob: *const u8,
        blob_len: usize,
        out_handle: *mut *mut c_void,
        out_spki: *mut *mut u8,
        out_spki_len: *mut usize,
        out_os_status: *mut i64,
        out_message: *mut *mut u8,
        out_message_len: *mut usize,
    ) -> i32;
    fn shaman_se_sign(
        handle: *mut c_void,
        message: *const u8,
        message_len: usize,
        out_der: *mut *mut u8,
        out_der_len: *mut usize,
        out_os_status: *mut i64,
        out_message: *mut *mut u8,
        out_message_len: *mut usize,
    ) -> i32;
    fn shaman_se_free_handle(handle: *mut c_void);
    fn shaman_se_free_bytes(bytes: *mut u8, len: usize);
}

/// Whether this Mac has a Secure Enclave to keep keys in: asks nothing of it, and shows its user nothing.
pub fn is_available() -> bool {
    // SAFETY: takes nothing, and only reads `SecureEnclave.isAvailable`.
    unsafe { shaman_se_is_available() }
}

/// A key just made in the Secure Enclave: its blob, which [`Key::open`] opens it from, and its DER
/// SubjectPublicKeyInfo.
pub struct Created {
    pub blob: Vec<u8>,
    pub public_key: Vec<u8>,
}

/// Makes a new P-256 key in the Secure Enclave, which may sign at any time after this Mac's first unlock since it
/// started, on this Mac alone, without asking its user anything.
pub fn create() -> Result<Created, Error> {
    let mut blob = Bytes::default();
    let mut public_key = Bytes::default();
    let mut failure = Failure::default();
    // SAFETY: every pointer is to writable storage live for the call; what the call answers is owned by the `Bytes`
    // it is written to, which give it back.
    let code = unsafe {
        shaman_se_create(
            &mut blob.ptr,
            &mut blob.len,
            &mut public_key.ptr,
            &mut public_key.len,
            &mut failure.os_status,
            &mut failure.message.ptr,
            &mut failure.message.len,
        )
    };
    failure.into_result(code)?;
    Ok(Created {
        blob: blob.to_vec(),
        public_key: public_key.to_vec(),
    })
}

/// A key in the Secure Enclave, opened from its blob, which signs.
pub struct Key {
    handle: NonNull<c_void>,
    public_key: Vec<u8>,
}

// SAFETY: the handle holds an immutable CryptoKit key, which may be used, and let go of, from any thread.
unsafe impl Send for Key {}

impl Key {
    /// Opens the key `blob` names. A blob another Mac's chip made may open, and be refused only as it first signs.
    pub fn open(blob: &[u8]) -> Result<Self, Error> {
        let mut handle = std::ptr::null_mut();
        let mut public_key = Bytes::default();
        let mut failure = Failure::default();
        // SAFETY: `blob` is readable for its length; every other pointer is to writable storage live for the call,
        // and what the call answers is owned by what it is written to.
        let code = unsafe {
            shaman_se_open(
                blob.as_ptr(),
                blob.len(),
                &mut handle,
                &mut public_key.ptr,
                &mut public_key.len,
                &mut failure.os_status,
                &mut failure.message.ptr,
                &mut failure.message.len,
            )
        };
        failure.into_result(code)?;
        let handle = NonNull::new(handle).expect("an opened key has a handle");
        Ok(Self {
            handle,
            public_key: public_key.to_vec(),
        })
    }

    /// The key, as a DER SubjectPublicKeyInfo.
    pub fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    /// The key's ECDSA signature over the SHA-256 digest of `message`, as ASN.1 DER.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let mut signature = Bytes::default();
        let mut failure = Failure::default();
        // SAFETY: the handle is live until `self` is dropped; `message` is readable for its length; every other
        // pointer is to writable storage live for the call, and what the call answers is owned by what it is
        // written to.
        let code = unsafe {
            shaman_se_sign(
                self.handle.as_ptr(),
                message.as_ptr(),
                message.len(),
                &mut signature.ptr,
                &mut signature.len,
                &mut failure.os_status,
                &mut failure.message.ptr,
                &mut failure.message.len,
            )
        };
        failure.into_result(code)?;
        Ok(signature.to_vec())
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle was answered by `shaman_se_open`, and is let go of once.
        unsafe { shaman_se_free_handle(self.handle.as_ptr()) }
    }
}

/// Why the Secure Enclave did not do as asked, by kind, and as it said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    code: i64,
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
    /// The Secure Enclave asks for this Mac to be unlocked first (`CryptoTokenKit` `-9`).
    AuthOrLock,
    /// It failed otherwise, as its code and message say.
    Other,
}

impl Error {
    /// What kind of failure it is.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The code of the error the Secure Enclave answered, `NSError.code`: none where it answered no error.
    pub fn code(&self) -> i64 {
        self.code
    }

    /// The error of kind `kind` with `code` and `message`.
    fn new(code: i32, os_status: i64, message: String) -> Self {
        let kind = match code {
            UNAVAILABLE => ErrorKind::Unavailable,
            PERMANENT_CHIP_REFUSAL => ErrorKind::PermanentChipRefusal,
            AUTH_OR_LOCK => ErrorKind::AuthOrLock,
            _ => ErrorKind::Other,
        };
        Self {
            kind,
            code: os_status,
            message,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.kind, self.message.is_empty()) {
            (ErrorKind::Unavailable, true) => formatter.write_str("this Mac has no Secure Enclave"),
            (_, true) => write!(formatter, "the Secure Enclave failed ({})", self.code),
            (_, false) => formatter.write_str(&self.message),
        }
    }
}

impl std::error::Error for Error {}

/// Bytes the Swift library answered, given back to it once dropped.
struct Bytes {
    ptr: *mut u8,
    len: usize,
}

impl Default for Bytes {
    fn default() -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            len: 0,
        }
    }
}

impl Bytes {
    fn to_vec(&self) -> Vec<u8> {
        if self.ptr.is_null() {
            return Vec::new();
        }
        // SAFETY: the library answered `len` readable bytes at `ptr`, which live until `self` is dropped.
        unsafe { slice::from_raw_parts(self.ptr, self.len) }.to_vec()
    }
}

impl Drop for Bytes {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: the library allocated the bytes, and they are given back once.
            unsafe { shaman_se_free_bytes(self.ptr, self.len) }
        }
    }
}

/// What a failing call answers beside its code.
#[derive(Default)]
struct Failure {
    os_status: i64,
    message: Bytes,
}

impl Failure {
    /// What a call answering `code` came to.
    fn into_result(self, code: i32) -> Result<(), Error> {
        if code == OK {
            return Ok(());
        }
        let message = String::from_utf8_lossy(&self.message.to_vec()).into_owned();
        Err(Error::new(code, self.os_status, message))
    }
}

#[cfg(test)]
mod tests {
    use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};

    use super::*;

    /// The P-256 SubjectPublicKeyInfo's fixed header, which a key's 65-byte uncompressed point follows (RFC 5480).
    const P256_SPKI_HEADER: [u8; 26] = [
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];

    /// Whether `signature` is `public_key`'s over `message`, as `ring` judges.
    fn verifies(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
        let point = public_key
            .strip_prefix(&P256_SPKI_HEADER)
            .expect("a P-256 SubjectPublicKeyInfo");
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point)
            .verify(message, signature)
            .is_ok()
    }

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
            assert_eq!(Error::new(code, -3, String::new()).kind(), kind);
        }
        assert_eq!(
            Error::new(UNAVAILABLE, 0, String::new()).to_string(),
            "this Mac has no Secure Enclave"
        );
        assert_eq!(
            Error::new(4, -7, String::new()).to_string(),
            "the Secure Enclave failed (-7)"
        );
        let error = Error::new(
            PERMANENT_CHIP_REFUSAL,
            -3,
            "CryptoTokenKit -3: corrupted".to_owned(),
        );
        assert_eq!(error.to_string(), "CryptoTokenKit -3: corrupted");
        assert_eq!(error.code(), -3);
    }

    /// Asking whether this Mac has a Secure Enclave answers, on any Mac, a virtual one or one without the chip
    /// included.
    #[test]
    fn whether_a_secure_enclave_is_there_answers_on_any_mac() {
        let _ = is_available();
    }

    /// This Mac has a Secure Enclave: CI's Apple silicon runners must, or every test below it proves nothing.
    #[test]
    #[ignore = "uses this Mac's Secure Enclave"]
    fn secure_enclave_is_available() {
        assert!(
            is_available(),
            "SecureEnclave.isAvailable is false on this Mac, so no test of the Secure Enclave can run"
        );
    }

    /// A key made in the Secure Enclave opens from its blob as the same key, and signs as ASN.1 DER that verifies
    /// under it, however long the message; the blob is opaque and of whatever length the chip makes it.
    #[test]
    #[ignore = "uses this Mac's Secure Enclave"]
    fn secure_enclave_makes_a_key_that_opens_from_its_blob_and_signs() {
        let created = create().unwrap();
        assert_eq!(created.public_key.len(), 91);
        assert!(created.public_key.starts_with(&P256_SPKI_HEADER));
        assert!(!created.blob.is_empty());

        let key = Key::open(&created.blob).unwrap();
        assert_eq!(key.public_key(), created.public_key);
        for message in [&b""[..], b"message", &[7; 10_000]] {
            let signature = key.sign(message).unwrap();
            assert!((8..=72).contains(&signature.len()), "{}", signature.len());
            assert_eq!(signature[0], 0x30, "an ASN.1 SEQUENCE");
            assert!(verifies(key.public_key(), message, &signature));
            assert!(!verifies(key.public_key(), b"another message", &signature));
        }

        let other = create().unwrap();
        assert_ne!(other.public_key, created.public_key, "each key is new");
    }

    /// A key opened on one thread signs on another, and two handles to one key sign alike.
    #[test]
    #[ignore = "uses this Mac's Secure Enclave"]
    fn secure_enclave_keys_sign_from_any_thread() {
        let created = create().unwrap();
        let key = Key::open(&created.blob).unwrap();
        let again = Key::open(&created.blob).unwrap();
        let signature = std::thread::spawn(move || key.sign(b"message").unwrap())
            .join()
            .unwrap();
        assert!(verifies(&created.public_key, b"message", &signature));
        assert!(verifies(
            &created.public_key,
            b"message",
            &again.sign(b"message").unwrap()
        ));
    }

    /// A blob the chip did not make is refused for good, as it opens or as it first signs, and never signs: as
    /// `CryptoTokenKit` `-3`, the code a blob another Mac's chip made is refused with.
    #[test]
    #[ignore = "uses this Mac's Secure Enclave"]
    fn secure_enclave_refuses_a_blob_it_did_not_make_for_good() {
        let mut blob = create().unwrap().blob;
        let middle = blob.len() / 2;
        blob[middle] ^= 0xff;
        let refused = match Key::open(&blob) {
            Err(refused) => refused,
            Ok(key) => key
                .sign(b"message")
                .expect_err("a mangled blob never signs"),
        };
        assert_eq!(refused.kind(), ErrorKind::PermanentChipRefusal, "{refused}");
        assert_eq!(refused.code(), -3, "{refused}");

        let refused = Key::open(b"not a blob")
            .err()
            .expect("anything else never opens");
        assert_eq!(refused.kind(), ErrorKind::PermanentChipRefusal, "{refused}");
    }
}
