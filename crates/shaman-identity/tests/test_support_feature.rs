//! Smoke test exercising the public `test-support` feature surface from an external crate boundary.
#![cfg(feature = "test-support")]

use shaman_identity::{IdentityKind, testing, verify_canonical_identity};

#[test]
fn external_consumer_can_sign_and_verify_all_four_rows_via_test_support() {
    for kind in IdentityKind::ALL {
        let signer = testing::deterministic_signer(kind, [0xab; 32]);
        let msg = b"external test-support consumer check";
        let sig = signer.sign(msg).expect("sign");
        let verified = verify_canonical_identity(
            signer.identity().as_bytes(),
            Some(&signer.fingerprint()),
            Some(signer.tls_scheme().to_u16()),
            msg,
            &sig,
        )
        .expect("verify");
        assert_eq!(verified.kind(), kind);
    }
}
