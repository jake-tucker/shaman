//! Binary compatibility fixtures for the non-JSON parts of the post-quantum
//! Pairing wire introduced at `PROTOCOL_FLOOR = 147` (ADR-0117, Spec #1130):
//!
//! 1. Canonical post-quantum identities (ML-DSA-87, ML-DSA-65, and RFC 10073
//!    composite ML-DSA-65 + ECDSA-P256-SHA256) and BLAKE3-256 fingerprints.
//! 2. RFC 9925 unsigned X.509 leaves, including the `0x0906`, `0x0905`, and
//!    `0xFE45` TLS 1.3 signature schemes and enrolment token CN encoding.
//! 3. Binary `shaman-v2-` Invites (Base32 text and raw binary framing).
//! 4. Experimental `shaman-interactive/1` binary wire frames and ALPN suite.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use shaman_identity::{
    CanonicalIdentity, ML_DSA_65_PUBLIC_KEY_LEN, ML_DSA_87_PUBLIC_KEY_LEN, P256PublicKey,
    TlsSignatureScheme,
};
use shaman_pairing::{
    invite_v2::{
        IdentityPin, InviteToken, InviteV2, decode_invite_v2_binary, encode_invite_v2,
        encode_invite_v2_binary, parse_invite_v2,
    },
    pq::{
        interactive::{
            COMMITMENT_LEN, FRAME_COMMITMENT, FRAME_COMMITMENT_LEN, FRAME_INVITE, FRAME_OPENING,
            FRAME_OPENING_LEN, FRAME_RESPONSE, FRAME_RESPONSE_LEN, INTERACTIVE_ALPN, SALT_LEN,
            SHARE_LEN, SUITE_ID, decode_commitment_frame, decode_invite_frame,
            decode_opening_frame, decode_response_frame, encode_commitment_frame,
            encode_invite_frame, encode_opening_frame, encode_response_frame,
        },
        leaf::{LeafRole, build_client_leaf, build_server_leaf, parse_unsigned_leaf},
    },
};
use shaman_protocol::Way;
use shaman_tls::{PQ_SIGNATURE_SCHEMES, SHAMAN_COMPOSITE_TLS_SCHEME, rustls_signature_scheme};

#[test]
fn canonical_pq_identities_and_unsigned_leaves_keep_frozen_wire_layout() {
    assert_eq!(u16::from(SHAMAN_COMPOSITE_TLS_SCHEME), 0xFE45);
    assert_eq!(
        PQ_SIGNATURE_SCHEMES.map(u16::from),
        [0x0906, 0x0905, 0xFE45]
    );
    assert_eq!(
        u16::from(rustls_signature_scheme(TlsSignatureScheme::MlDsa87)),
        0x0906
    );
    assert_eq!(
        u16::from(rustls_signature_scheme(TlsSignatureScheme::MlDsa65)),
        0x0905
    );
    assert_eq!(
        u16::from(rustls_signature_scheme(
            TlsSignatureScheme::ShamanCompositeMlDsa65EcdsaP256Sha512
        )),
        0xFE45
    );

    let software_87 = CanonicalIdentity::software_ml_dsa_87(&[0x87_u8; ML_DSA_87_PUBLIC_KEY_LEN]);
    let hardware_87 = CanonicalIdentity::hardware_ml_dsa_87(&[0x88_u8; ML_DSA_87_PUBLIC_KEY_LEN]);
    let hardware_65 = CanonicalIdentity::hardware_ml_dsa_65(&[0x65_u8; ML_DSA_65_PUBLIC_KEY_LEN]);
    // Standard NIST P-256 generator point G (SEC 1 uncompressed: 0x04 || x || y).
    let p256_uncompressed: [u8; 65] = [
        0x04, // uncompressed prefix
        0x6B, 0x17, 0xD1, 0xF2, 0xE1, 0x2C, 0x42, 0x47, 0xF8, 0xBC, 0xE6, 0xE5, 0x63, 0xA4, 0x40,
        0xF2, 0x77, 0x03, 0x7D, 0x81, 0x2D, 0xEB, 0x33, 0xA0, 0xF4, 0xA1, 0x39, 0x45, 0xD8, 0x98,
        0xC2, 0x96, // x
        0x4F, 0xE3, 0x42, 0xE2, 0xFE, 0x1A, 0x7F, 0x9B, 0x8E, 0xE7, 0xEB, 0x4A, 0x7C, 0x0F, 0x9E,
        0x16, 0x2B, 0xCE, 0x33, 0x57, 0x6B, 0x31, 0x5E, 0xCE, 0xCB, 0xB6, 0x40, 0x68, 0x37, 0xBF,
        0x51, 0xF5, // y
    ];
    let hybrid = CanonicalIdentity::hybrid(
        &[0x65_u8; ML_DSA_65_PUBLIC_KEY_LEN],
        P256PublicKey::from_uncompressed(&p256_uncompressed).expect("valid uncompressed P-256"),
    );

    // Every canonical identity round-trips through an RFC 9925 unsigned leaf
    // (server leaf, ordinary client leaf, and enrolment client leaf carrying
    // the Invite token in its CN), preserving its exact 32-byte BLAKE3-256
    // fingerprint.
    let token = InviteToken::from_bytes([0x42_u8; 32]);
    for identity in [&software_87, &hardware_87, &hardware_65, &hybrid] {
        let server_leaf = build_server_leaf(identity);
        let parsed_server =
            parse_unsigned_leaf(&server_leaf, &[], LeafRole::Server).expect("parse");
        assert_eq!(parsed_server.identity, *identity);
        assert_eq!(parsed_server.identity.fingerprint(), identity.fingerprint());
        assert_eq!(parsed_server.enrollment_token, None);

        let client_leaf = build_client_leaf(identity, None);
        let parsed_client =
            parse_unsigned_leaf(&client_leaf, &[], LeafRole::Client).expect("parse");
        assert_eq!(parsed_client.identity, *identity);
        assert_eq!(parsed_client.enrollment_token, None);

        let enroll_leaf = build_client_leaf(identity, Some(&token));
        let parsed_enroll =
            parse_unsigned_leaf(&enroll_leaf, &[], LeafRole::Client).expect("parse");
        assert_eq!(parsed_enroll.identity, *identity);
        assert_eq!(parsed_enroll.enrollment_token.as_ref(), Some(&token));
    }
}

#[test]
fn invite_v2_binary_and_text_wire_fixture_is_stable() {
    let invite = InviteV2 {
        serving_pin: IdentityPin::from_bytes([0x11_u8; 32]),
        token: InviteToken::from_bytes([0x22_u8; 32]),
        hostname: "fixture-host".to_owned(),
        ways: vec![
            Way::Direct(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
                8443,
            )),
            Way::Relay("https://relay.example.com".to_owned()),
        ],
    };

    let binary = encode_invite_v2_binary(&invite).expect("encode binary invite");
    assert_eq!(
        decode_invite_v2_binary(&binary).expect("decode binary invite"),
        invite
    );

    let text = encode_invite_v2(&invite).expect("encode text invite");
    assert!(text.0.starts_with("shaman-v2-"));
    assert_eq!(
        parse_invite_v2(&text.0).expect("decode text invite"),
        invite
    );
}

#[test]
fn interactive_pairing_v1_binary_frames_and_suite_are_stable() {
    assert_eq!(INTERACTIVE_ALPN, b"shaman-interactive/1");
    assert_eq!(SUITE_ID, "shaman-interactive/1");

    let commitment = encode_commitment_frame(&[0xBB_u8; COMMITMENT_LEN]);
    assert_eq!(commitment.len(), FRAME_COMMITMENT_LEN);
    assert_eq!(commitment[0], FRAME_COMMITMENT);
    assert_eq!(
        decode_commitment_frame(&commitment).expect("decode commitment"),
        [0xBB_u8; COMMITMENT_LEN]
    );

    let response = encode_response_frame(&[0xCC_u8; SHARE_LEN]);
    assert_eq!(response.as_bytes().len(), FRAME_RESPONSE_LEN);
    assert_eq!(response.as_bytes()[0], FRAME_RESPONSE);
    assert_eq!(
        decode_response_frame(response.as_bytes())
            .expect("decode response")
            .as_bytes(),
        &[0xCC_u8; SHARE_LEN]
    );

    let opening = encode_opening_frame(&[0xAA_u8; SHARE_LEN], &[0xDD_u8; SALT_LEN]);
    assert_eq!(opening.as_bytes().len(), FRAME_OPENING_LEN);
    assert_eq!(opening.as_bytes()[0], FRAME_OPENING);
    let (share, salt) = decode_opening_frame(opening.as_bytes()).expect("decode opening");
    assert_eq!(share.as_bytes(), &[0xAA_u8; SHARE_LEN]);
    assert_eq!(salt.as_bytes(), &[0xDD_u8; SALT_LEN]);

    let invite = InviteV2 {
        serving_pin: IdentityPin::from_bytes([0x33_u8; 32]),
        token: InviteToken::from_bytes([0x44_u8; 32]),
        hostname: "desktop".to_owned(),
        ways: vec![Way::Relay("https://relay.example.com".to_owned())],
    };
    let invite_text = encode_invite_v2(&invite).expect("encode invite");
    let invite_frame = encode_invite_frame(&invite_text.0).expect("encode invite frame");
    assert_eq!(invite_frame.as_slice()[0], FRAME_INVITE);
    let decoded_invite = decode_invite_frame(invite_frame.as_slice()).expect("decode invite frame");
    assert_eq!(decoded_invite.as_str(), invite_text.0.as_str());
}
