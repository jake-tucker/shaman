//! The Swift library's C ABI, and the safe face on it: macOS alone.

use std::{ffi::c_void, ptr::NonNull, slice};

use crate::{AlgorithmSupport, Created, Error, KeyAlgorithm};

/// The Swift library's answer for a call that did as asked, as `swift/Enclave.swift` names it.
const OK: i32 = 0;

unsafe extern "C" {
    fn shaman_se_is_available() -> bool;
    fn shaman_se_algorithm_support(algorithm: i32) -> i32;
    fn shaman_se_create_for(
        algorithm: i32,
        out_blob: *mut *mut u8,
        out_blob_len: *mut usize,
        out_public_key: *mut *mut u8,
        out_public_key_len: *mut usize,
        out_error_code: *mut i64,
        out_message: *mut *mut u8,
        out_message_len: *mut usize,
    ) -> i32;
    fn shaman_se_open_for(
        algorithm: i32,
        blob: *const u8,
        blob_len: usize,
        out_handle: *mut *mut c_void,
        out_public_key: *mut *mut u8,
        out_public_key_len: *mut usize,
        out_error_code: *mut i64,
        out_message: *mut *mut u8,
        out_message_len: *mut usize,
    ) -> i32;
    fn shaman_se_sign(
        handle: *mut c_void,
        message: *const u8,
        message_len: usize,
        out_signature: *mut *mut u8,
        out_signature_len: *mut usize,
        out_error_code: *mut i64,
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

/// Whether this Mac, running macOS version, and build SDK offer the Secure Enclave API for
/// `algorithm`.
pub fn algorithm_support(algorithm: KeyAlgorithm) -> AlgorithmSupport {
    // SAFETY: only reads `SecureEnclave.isAvailable` and `#available(macOS 26.0, *)`.
    AlgorithmSupport::from_code(unsafe { shaman_se_algorithm_support(algorithm as i32) })
}

/// Whether this Mac and running macOS version offer the Secure Enclave API for `algorithm`.
pub fn supports_algorithm(algorithm: KeyAlgorithm) -> bool {
    algorithm_support(algorithm).is_supported()
}

/// Makes a new P-256 key in the Secure Enclave (pre-cutover convenience wrapper over [`create_for`]).
pub fn create() -> Result<Created, Error> {
    create_for(KeyAlgorithm::P256)
}

/// Makes a new key for `algorithm` in the Secure Enclave, usable at any time after this Mac's first unlock since it
/// started, on this Mac alone, without asking its user anything.
pub fn create_for(algorithm: KeyAlgorithm) -> Result<Created, Error> {
    let mut blob = Bytes::default();
    let mut public_key = Bytes::default();
    let mut failure = Failure::default();
    // SAFETY: every pointer is to writable storage live for the call; what the call answers is owned by the `Bytes`
    // it is written to, which give it back.
    let code = unsafe {
        shaman_se_create_for(
            algorithm as i32,
            &mut blob.ptr,
            &mut blob.len,
            &mut public_key.ptr,
            &mut public_key.len,
            &mut failure.error_code,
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
    algorithm: KeyAlgorithm,
    handle: NonNull<c_void>,
    public_key: Vec<u8>,
}

// SAFETY: the handle holds an immutable Sendable CryptoKit key closure, which may be used, and let go of, from any thread.
unsafe impl Send for Key {}

impl Key {
    /// Opens a P-256 key `blob` names (pre-cutover convenience wrapper over [`Self::open_for`]).
    pub fn open(blob: &[u8]) -> Result<Self, Error> {
        Self::open_for(KeyAlgorithm::P256, blob)
    }

    /// Opens the key `blob` names using the exact CryptoKit initializer for `algorithm`.
    ///
    /// Callers MUST validate the Shaman `AppleKeyEnvelope` header, checksum, and algorithm tag
    /// BEFORE calling this function; passing a blob to the wrong CryptoKit initializer can abort
    /// the process.
    pub fn open_for(algorithm: KeyAlgorithm, blob: &[u8]) -> Result<Self, Error> {
        let mut handle = std::ptr::null_mut();
        let mut public_key = Bytes::default();
        let mut failure = Failure::default();
        // SAFETY: `blob` is readable for its length; every other pointer is to writable storage live for the call,
        // and what the call answers is owned by what it is written to.
        let code = unsafe {
            shaman_se_open_for(
                algorithm as i32,
                blob.as_ptr(),
                blob.len(),
                &mut handle,
                &mut public_key.ptr,
                &mut public_key.len,
                &mut failure.error_code,
                &mut failure.message.ptr,
                &mut failure.message.len,
            )
        };
        failure.into_result(code)?;
        let handle = NonNull::new(handle).expect("an opened key has a handle");
        Ok(Self {
            algorithm,
            handle,
            public_key: public_key.to_vec(),
        })
    }

    /// Which algorithm this opened key signs with.
    pub fn algorithm(&self) -> KeyAlgorithm {
        self.algorithm
    }

    /// The key's public bytes: raw FIPS 204 bytes for ML-DSA-87 (2592B) / ML-DSA-65 (1952B),
    /// or DER SubjectPublicKeyInfo for P-256 (91B).
    pub fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    /// Signs `message`: pure ML-DSA signature (4627B / 3309B) or ASN.1 DER ECDSA over SHA-256 for P-256.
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
                &mut failure.error_code,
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
        // SAFETY: the handle was answered by `shaman_se_open_for`, and is let go of once.
        unsafe { shaman_se_free_handle(self.handle.as_ptr()) }
    }
}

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
    error_code: i64,
    message: Bytes,
}

impl Failure {
    /// What a call answering `code` came to.
    fn into_result(self, code: i32) -> Result<(), Error> {
        if code == OK {
            return Ok(());
        }
        let message = String::from_utf8_lossy(&self.message.to_vec()).into_owned();
        Err(Error::answered(code, self.error_code, message))
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};

    use super::*;
    use crate::ErrorKind;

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

    /// Asking whether this Mac has a Secure Enclave answers, on any Mac, a virtual one or one without the chip
    /// included.
    #[test]
    fn whether_a_secure_enclave_is_there_answers_on_any_mac() {
        let _ = is_available();
        let _ = algorithm_support(KeyAlgorithm::P256);
        let _ = algorithm_support(KeyAlgorithm::MlDsa87);
        let _ = algorithm_support(KeyAlgorithm::MlDsa65);
        let _ = supports_algorithm(KeyAlgorithm::P256);
        let _ = supports_algorithm(KeyAlgorithm::MlDsa87);
        let _ = supports_algorithm(KeyAlgorithm::MlDsa65);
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
        assert_eq!(key.algorithm(), KeyAlgorithm::P256);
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

    /// Both ML-DSA-87 and ML-DSA-65 Secure Enclave keys create, reopen from their blob, and sign on
    /// macOS 26+ hardware. On pre-26 macOS runners, confirmed lack of support skips cleanly; any
    /// unexpected error fails.
    #[test]
    #[ignore = "uses this Mac's Secure Enclave"]
    fn secure_enclave_supports_ml_dsa_87_and_65_create_open_and_sign() {
        for (alg, expected_pub_len, expected_sig_len) in [
            (KeyAlgorithm::MlDsa87, 2592, 4627),
            (KeyAlgorithm::MlDsa65, 1952, 3309),
        ] {
            if !supports_algorithm(alg) {
                eprintln!("skipping {alg}: confirmed unsupported on this macOS version");
                continue;
            }
            let created = match create_for(alg) {
                Ok(created) => created,
                Err(err) if err.kind() == ErrorKind::AlgorithmUnsupported => {
                    eprintln!("skipping {alg}: confirmed unsupported by Secure Enclave ({err})");
                    continue;
                }
                Err(err) => panic!("unexpected {alg} create failure: {err} ({:?})", err.kind()),
            };
            assert_eq!(created.public_key.len(), expected_pub_len);
            assert!(!created.blob.is_empty());

            let key = Key::open_for(alg, &created.blob).unwrap();
            assert_eq!(key.algorithm(), alg);
            assert_eq!(key.public_key(), created.public_key);
            let identity = match alg {
                KeyAlgorithm::MlDsa87 => {
                    let pk: [u8; shaman_identity::ML_DSA_87_PUBLIC_KEY_LEN] =
                        created.public_key.as_slice().try_into().unwrap();
                    shaman_identity::CanonicalIdentity::hardware_ml_dsa_87(&pk)
                }
                KeyAlgorithm::MlDsa65 => {
                    let pk: [u8; shaman_identity::ML_DSA_65_PUBLIC_KEY_LEN] =
                        created.public_key.as_slice().try_into().unwrap();
                    shaman_identity::CanonicalIdentity::hardware_ml_dsa_65(&pk)
                }
                KeyAlgorithm::P256 => unreachable!(),
            };
            for message in [&b""[..], b"message", &[7; 10_000]] {
                let signature = key.sign(message).unwrap();
                assert_eq!(signature.len(), expected_sig_len);
                identity
                    .verify(message, &signature)
                    .expect("Secure Enclave ML-DSA signature must verify independently");
                assert!(
                    identity.verify(b"different-message", &signature).is_err(),
                    "Secure Enclave ML-DSA signature must reject altered message"
                );
            }

            let again = Key::open_for(alg, &created.blob).unwrap();
            let sig = std::thread::spawn(move || again.sign(b"cross-thread").unwrap())
                .join()
                .unwrap();
            assert_eq!(sig.len(), expected_sig_len);
            identity
                .verify(b"cross-thread", &sig)
                .expect("reopened cross-thread Secure Enclave signature must verify");
        }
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

    /// What `malloc_zone_statistics` answers, as `<malloc/malloc.h>` lays it out.
    #[repr(C)]
    #[derive(Default)]
    struct MallocStatistics {
        blocks_in_use: u32,
        size_in_use: usize,
        max_size_in_use: usize,
        size_allocated: usize,
    }

    unsafe extern "C" {
        fn malloc_zone_statistics(zone: *mut c_void, stats: *mut MallocStatistics);
    }

    /// The heap bytes this process has in use, across every malloc zone.
    fn heap_in_use() -> usize {
        let mut stats = MallocStatistics::default();
        // SAFETY: a null zone asks for all of them together, and `stats` is writable for the call.
        unsafe { malloc_zone_statistics(std::ptr::null_mut(), &mut stats) };
        stats.size_in_use
    }

    /// Opening keys and signing on one thread that never ends, as a Server's do, leaves nothing on the heap: a Rust
    /// thread has no autorelease pool of its own, so whatever CryptoKit autoreleases outside the bridge's pools stays
    /// until the thread exits.
    #[test]
    #[ignore = "uses this Mac's Secure Enclave"]
    fn secure_enclave_calls_leave_nothing_on_a_long_lived_thread() {
        const CALLS: usize = 200;
        // Under a quarter of what one unpooled ML-DSA signature left, and over what the frameworks' own caches wander by.
        const ALLOWED_PER_CALL: usize = 512;
        let left_per_call = |call: &dyn Fn()| {
            for _ in 0..CALLS {
                call();
            }
            let before = heap_in_use();
            for _ in 0..CALLS {
                call();
            }
            heap_in_use().saturating_sub(before) / CALLS
        };
        for algorithm in [
            KeyAlgorithm::P256,
            KeyAlgorithm::MlDsa87,
            KeyAlgorithm::MlDsa65,
        ] {
            let created = match create_for(algorithm) {
                Ok(created) => created,
                Err(err) if err.kind() == ErrorKind::AlgorithmUnsupported => {
                    eprintln!("skipping {algorithm}: {err}");
                    continue;
                }
                Err(err) => panic!("unexpected {algorithm} create failure: {err}"),
            };
            let key = Key::open_for(algorithm, &created.blob).unwrap();
            let signing = left_per_call(&|| drop(key.sign(&[7; 2000]).unwrap()));
            let opening = left_per_call(&|| drop(Key::open_for(algorithm, &created.blob).unwrap()));
            eprintln!("{algorithm}: {signing} bytes left per signature, {opening} per open");
            assert!(signing < ALLOWED_PER_CALL, "{algorithm}: {signing} bytes");
            assert!(opening < ALLOWED_PER_CALL, "{algorithm}: {opening} bytes");
        }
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
        assert_eq!(refused.error_code(), -3, "{refused}");

        let refused = Key::open(b"not a blob")
            .err()
            .expect("anything else never opens");
        assert_eq!(refused.kind(), ErrorKind::PermanentChipRefusal, "{refused}");
    }

    /// Trap-prone native negative test isolated in a child subprocess with disposable in-memory
    /// keys (#1134, #1129): passing a raw Secure Enclave blob directly to the wrong CryptoKit
    /// initializer MUST NOT succeed — CryptoKit either returns an error or aborts the child
    /// process, which is why callers MUST validate `AppleKeyEnvelope` first.
    #[test]
    #[ignore = "uses this Mac's Secure Enclave"]
    fn secure_enclave_wrong_initializer_is_isolated_in_subprocess() {
        const ENV_CASE: &str = "SHAMAN_SE_SUBPROCESS_WRONG_INIT";
        if let Ok(case) = std::env::var(ENV_CASE) {
            let (source_alg, wrong_alg) = match case.as_str() {
                "p256_as_87" => (KeyAlgorithm::P256, KeyAlgorithm::MlDsa87),
                "87_as_65" => (KeyAlgorithm::MlDsa87, KeyAlgorithm::MlDsa65),
                "87_as_p256" => (KeyAlgorithm::MlDsa87, KeyAlgorithm::P256),
                other => panic!("unknown subprocess case: {other}"),
            };
            let created = create_for(source_alg).expect("create disposable key");
            match Key::open_for(wrong_alg, &created.blob) {
                Err(_) => {
                    // Clean refusal without trap: exit with distinct non-zero code 42.
                    std::process::exit(42);
                }
                Ok(key) => {
                    // Even if open succeeded, signing must fail.
                    assert!(
                        key.sign(b"challenge").is_err(),
                        "wrong initializer must never produce a signature"
                    );
                    std::process::exit(42);
                }
            }
        }

        if !supports_algorithm(KeyAlgorithm::MlDsa87) || !supports_algorithm(KeyAlgorithm::MlDsa65)
        {
            eprintln!(
                "skipping ML-DSA wrong-initializer subprocess test: unsupported on this macOS"
            );
            return;
        }
        // Probe that disposable ML-DSA-87 creation works on this runner before running negative cases.
        if let Err(err) = create_for(KeyAlgorithm::MlDsa87)
            && err.kind() == ErrorKind::AlgorithmUnsupported
        {
            eprintln!("skipping ML-DSA wrong-initializer subprocess test: {err}");
            return;
        }

        let exe = std::env::current_exe().expect("current test executable");
        for case in ["p256_as_87", "87_as_65", "87_as_p256"] {
            let output = Command::new(&exe)
                .env(ENV_CASE, case)
                .args([
                    "--exact",
                    "enclave::tests::secure_enclave_wrong_initializer_is_isolated_in_subprocess",
                    "--ignored",
                    "--nocapture",
                ])
                .output()
                .expect("spawn isolated subprocess");
            // Subprocess must NEVER succeed with exit code 0: either CryptoKit trapped (terminated
            // by signal, status.code() == None) or it returned an error and exited with 42.
            assert!(
                !output.status.success(),
                "wrong initializer case {case} unexpectedly succeeded: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                output.status.code().is_none() || output.status.code() == Some(42),
                "unexpected exit status for {case}: {:?} (stderr={})",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
