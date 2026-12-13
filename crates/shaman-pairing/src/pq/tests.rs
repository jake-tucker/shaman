use std::{
    io::{Cursor, Read, Write},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use rcgen::PublicKeyData;
use ring::{aead, hkdf};
use rustls::{
    ClientConfig, ClientConnection, Error as TlsError, HandshakeKind, KeyLog, NamedGroup,
    ProtocolVersion, ServerConfig, ServerConnection, SignatureAlgorithm, SignatureScheme,
    client::{
        ClientSessionMemoryCache, ClientSessionStore, Resumption, Tls12ClientSessionValue,
        Tls13ClientSessionValue,
    },
    pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer},
    server::{ClientHello, ResolvesServerCert},
    sign::{CertifiedKey, SingleCertAndKey},
};
use shaman_identity::{
    CallbackSigner, CanonicalIdentity, DecodeError, Fingerprint, IdentityAlgorithm, IdentityKind,
    IdentitySigner, IdentityStrategy, VerifyError,
    testing::{deterministic_signer, reused_ml_dsa_87_pair},
};
use shaman_protocol::{PeerGrantPreset, Way};
use shaman_tls::pq_pairing_provider;
use x509_parser::prelude::{FromDer, X509Certificate};

use super::{
    AuthenticatedPeerConnection, AuthenticatedServerConnection, ClientEligibility,
    ID_ALG_UNSIGNED_OID_STR, ID_RDNA_UNSIGNED_OID_STR, LeafError, LeafRole,
    MAX_UNSIGNED_LEAF_DER_LEN, PeerAuthFailure, PqClientVerifier, PqPinnedServerVerifier,
    PqRemoteStore, SHAMAN_IDENTITY_EXT_OID_BYTES, SHAMAN_IDENTITY_EXT_OID_STR, build_client_leaf,
    build_server_leaf, certified_client_leaf, certified_server_leaf, leaf::testing as leaf_testing,
    parse_unsigned_leaf, pq_client_config, pq_server_config, pq_server_config_with_resolver,
    tls::certified_custom_leaf,
};
use crate::{MULTIPLEXED, SERVING_IDENTITY_NAME, invite_v2::InviteToken};

#[derive(Debug)]
struct AllowAll;

impl ClientEligibility for AllowAll {
    fn is_eligible(
        &self,
        _identity: &CanonicalIdentity,
        _enrollment_token: Option<&InviteToken>,
    ) -> bool {
        true
    }
}

#[derive(Debug)]
struct DenyAll;

impl ClientEligibility for DenyAll {
    fn is_eligible(
        &self,
        _identity: &CanonicalIdentity,
        _enrollment_token: Option<&InviteToken>,
    ) -> bool {
        false
    }
}

fn counting_signer(inner: IdentitySigner) -> (IdentitySigner, Arc<AtomicU64>) {
    let calls = Arc::new(AtomicU64::new(0));
    let counter = calls.clone();
    let identity = inner.identity().clone();
    let wrapped = IdentitySigner::new(CallbackSigner::new(identity, move |msg| {
        counter.fetch_add(1, Ordering::AcqRel);
        inner.sign(msg)
    }));
    (wrapped, calls)
}

fn run_memory_handshake(
    client_cfg: Arc<ClientConfig>,
    server_cfg: Arc<ServerConfig>,
) -> Result<(ClientConnection, ServerConnection), TlsError> {
    let mut client = ClientConnection::new(
        client_cfg,
        ServerName::try_from(SERVING_IDENTITY_NAME).unwrap(),
    )?;
    let mut server = ServerConnection::new(server_cfg)?;

    let mut c2s = Vec::new();
    let mut s2c = Vec::new();
    for _ in 0..32 {
        if !client.is_handshaking() && !server.is_handshaking() {
            break;
        }
        client.write_tls(&mut c2s).unwrap();
        if !c2s.is_empty() {
            let mut cursor = Cursor::new(std::mem::take(&mut c2s));
            while cursor.position() < cursor.get_ref().len() as u64 {
                server.read_tls(&mut cursor).unwrap();
                server.process_new_packets()?;
            }
        }
        server.write_tls(&mut s2c).unwrap();
        if !s2c.is_empty() {
            let mut cursor = Cursor::new(std::mem::take(&mut s2c));
            while cursor.position() < cursor.get_ref().len() as u64 {
                client.read_tls(&mut cursor).unwrap();
                client.process_new_packets()?;
            }
        }
    }

    // Confirm bidirectional application data flows after handshake completion.
    client.writer().write_all(b"ping").unwrap();
    client.write_tls(&mut c2s).unwrap();
    server
        .read_tls(&mut Cursor::new(std::mem::take(&mut c2s)))
        .unwrap();
    server.process_new_packets()?;
    let mut ping = [0u8; 4];
    server.reader().read_exact(&mut ping).unwrap();
    assert_eq!(&ping, b"ping");

    server.writer().write_all(b"pong").unwrap();
    server.write_tls(&mut s2c).unwrap();
    client
        .read_tls(&mut Cursor::new(std::mem::take(&mut s2c)))
        .unwrap();
    client.process_new_packets()?;
    let mut pong = [0u8; 4];
    client.reader().read_exact(&mut pong).unwrap();
    assert_eq!(&pong, b"pong");

    Ok((client, server))
}

fn decode_uuid_oid_decimal(oid_bytes: &[u8]) -> String {
    let first = oid_bytes[0];
    assert!(first >= 80, "expected joint-iso-itu-t (2.x) arc");
    let arc2 = first - 80;
    let mut arc3: u128 = 0;
    for &b in &oid_bytes[1..] {
        arc3 = (arc3 << 7) | u128::from(b & 0x7f);
    }
    format!("2.{arc2}.{arc3}")
}

#[test]
fn unsigned_leaves_round_trip_and_parse_with_independent_x509_parser() {
    let token = InviteToken::from_bytes([0x42; InviteToken::LEN]);
    let expected_cn = token.enrollment_common_name();

    for (i, kind) in IdentityKind::ALL.into_iter().enumerate() {
        let signer = deterministic_signer(kind, [i as u8 + 10; 32]);
        let identity = signer.identity();

        // 1. Server leaf
        let server_leaf = build_server_leaf(identity);
        assert!(server_leaf.len() <= MAX_UNSIGNED_LEAF_DER_LEN);
        let parsed = parse_unsigned_leaf(&server_leaf, &[], LeafRole::Server).unwrap();
        assert_eq!(parsed.identity, *identity);
        assert!(parsed.enrollment_token.is_none());

        // Cross-check with x509-parser
        let (trailing, x509) = X509Certificate::from_der(server_leaf.as_ref()).unwrap();
        assert!(trailing.is_empty());
        assert_eq!(
            x509.signature_algorithm.algorithm.to_id_string(),
            ID_ALG_UNSIGNED_OID_STR
        );
        assert!(x509.signature_algorithm.parameters.is_none());
        assert_eq!(
            x509.tbs_certificate.signature.algorithm.to_id_string(),
            ID_ALG_UNSIGNED_OID_STR
        );
        assert!(x509.signature_value.data.is_empty());
        assert_eq!(x509.signature_value.unused_bits, 0);
        assert_eq!(x509.public_key().raw, identity.spki_der());
        let exts: Vec<_> = x509.extensions().iter().collect();
        assert_eq!(exts.len(), 1);
        // `x509-parser` formats >64-bit UUID OID arcs as hex without `bigint`,
        // so verify exact DER OID value octets and decode the 128-bit arc directly.
        assert_eq!(exts[0].oid.as_bytes(), &SHAMAN_IDENTITY_EXT_OID_BYTES);
        assert_eq!(
            decode_uuid_oid_decimal(exts[0].oid.as_bytes()),
            SHAMAN_IDENTITY_EXT_OID_STR
        );
        assert!(exts[0].critical);
        assert_eq!(
            exts[0].value,
            &[0x04, 0x02, identity.format(), identity.strategy().to_byte()]
        );

        // 2. Non-enrolment client leaf (RFC 9925 §3.2 id-rdna-unsigned issuer, empty subject)
        let client_leaf = build_client_leaf(identity, None);
        assert!(client_leaf.len() <= MAX_UNSIGNED_LEAF_DER_LEN);
        let parsed = parse_unsigned_leaf(&client_leaf, &[], LeafRole::Client).unwrap();
        assert_eq!(parsed.identity, *identity);
        assert!(parsed.enrollment_token.is_none());
        let (_, client_x509) = X509Certificate::from_der(client_leaf.as_ref()).unwrap();
        let issuer_attrs: Vec<_> = client_x509.issuer().iter_attributes().collect();
        assert_eq!(issuer_attrs.len(), 1);
        assert_eq!(
            issuer_attrs[0].attr_type().to_id_string(),
            ID_RDNA_UNSIGNED_OID_STR
        );
        assert_eq!(issuer_attrs[0].as_str().unwrap(), "");
        assert_eq!(client_x509.subject().iter().count(), 0);

        // 3. Enrolment client leaf (RFC 9925 §3.2 id-rdna-unsigned issuer, token CN subject)
        let enroll_leaf = build_client_leaf(identity, Some(&token));
        assert!(enroll_leaf.len() <= MAX_UNSIGNED_LEAF_DER_LEN);
        let parsed = parse_unsigned_leaf(&enroll_leaf, &[], LeafRole::Client).unwrap();
        assert_eq!(parsed.identity, *identity);
        assert_eq!(parsed.enrollment_token.as_ref(), Some(&token));

        let (_, enroll_x509) = X509Certificate::from_der(enroll_leaf.as_ref()).unwrap();
        let cns: Vec<_> = enroll_x509
            .subject()
            .iter_common_name()
            .map(|attr| attr.as_str().unwrap())
            .collect();
        assert_eq!(cns, vec![expected_cn.as_str()]);
        let enroll_issuer_attrs: Vec<_> = enroll_x509.issuer().iter_attributes().collect();
        assert_eq!(enroll_issuer_attrs.len(), 1);
        assert_eq!(
            enroll_issuer_attrs[0].attr_type().to_id_string(),
            ID_RDNA_UNSIGNED_OID_STR
        );
        assert_eq!(enroll_issuer_attrs[0].as_str().unwrap(), "");
    }
}

#[test]
fn unsigned_leaf_rejects_oversize_chains_self_signed_and_extension_violations() {
    let signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [1; 32]);
    let identity = signer.identity();
    let valid_server = build_server_leaf(identity);

    // Chain rejected
    assert_eq!(
        parse_unsigned_leaf(
            &valid_server,
            std::slice::from_ref(&valid_server),
            LeafRole::Server
        ),
        Err(LeafError::ChainNotAllowed { count: 2 })
    );

    // Oversize (> 4096 bytes) rejected before DER parsing
    let oversized = CertificateDer::from(vec![0x30; MAX_UNSIGNED_LEAF_DER_LEN + 1]);
    assert_eq!(
        parse_unsigned_leaf(&oversized, &[], LeafRole::Client),
        Err(LeafError::TooLarge {
            actual: MAX_UNSIGNED_LEAF_DER_LEN + 1,
            max: MAX_UNSIGNED_LEAF_DER_LEN,
        })
    );

    // Self-signed rcgen P-256 cert rejected as NotUnsigned
    let rcgen_cert = rcgen::generate_simple_self_signed(vec!["shaman-server".to_owned()]).unwrap();
    let self_signed_der = CertificateDer::from(rcgen_cert.cert.der().to_vec());
    assert!(matches!(
        parse_unsigned_leaf(&self_signed_der, &[], LeafRole::Server),
        Err(LeafError::NotUnsigned(_))
    ));

    // id-alg-unsigned with NULL parameters rejected as NotUnsigned
    let alg_with_null: Vec<u8> = vec![
        0x30, 0x0c, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x06, 0x24, 0x05, 0x00,
    ];
    let valid_ext = leaf_testing::raw_extension_tlv(
        &SHAMAN_IDENTITY_EXT_OID_BYTES,
        Some(&[0x01, 0x01, 0xff]),
        &[0x04, 0x02, 0x01, 0x03],
    );
    let valid_exts_field = leaf_testing::wrap_extensions_field(&[&valid_ext]);

    let with_null_params = leaf_testing::raw_leaf_with_parts(
        identity.spki_der(),
        &leaf_testing::UNSIGNED_ISSUER_NAME,
        &leaf_testing::EMPTY_NAME,
        &alg_with_null,
        &alg_with_null,
        &leaf_testing::EMPTY_SIG_BIT_STRING,
        Some(&valid_exts_field),
    );
    assert!(matches!(
        parse_unsigned_leaf(&with_null_params, &[], LeafRole::Client),
        Err(LeafError::NotUnsigned(_))
    ));

    // Non-empty signatureValue rejected as NotUnsigned
    let non_empty_sig = leaf_testing::raw_leaf_with_parts(
        identity.spki_der(),
        &leaf_testing::UNSIGNED_ISSUER_NAME,
        &leaf_testing::EMPTY_NAME,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::UNSIGNED_ALG_ID,
        &[0x03, 0x02, 0x00, 0xAA],
        Some(&valid_exts_field),
    );
    assert!(matches!(
        parse_unsigned_leaf(&non_empty_sig, &[], LeafRole::Client),
        Err(LeafError::NotUnsigned(_))
    ));

    // Missing extensions field rejected
    let no_exts = leaf_testing::raw_leaf_with_parts(
        identity.spki_der(),
        &leaf_testing::UNSIGNED_ISSUER_NAME,
        &leaf_testing::EMPTY_NAME,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::EMPTY_SIG_BIT_STRING,
        None,
    );
    assert!(matches!(
        parse_unsigned_leaf(&no_exts, &[], LeafRole::Client),
        Err(LeafError::MissingOrInvalidExtension(_))
    ));

    // Empty Extensions SEQUENCE rejected
    let empty_exts = leaf_testing::wrap_extensions_field(&[]);
    let leaf_empty_exts = leaf_testing::raw_leaf_with_parts(
        identity.spki_der(),
        &leaf_testing::UNSIGNED_ISSUER_NAME,
        &leaf_testing::EMPTY_NAME,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::EMPTY_SIG_BIT_STRING,
        Some(&empty_exts),
    );
    assert!(matches!(
        parse_unsigned_leaf(&leaf_empty_exts, &[], LeafRole::Client),
        Err(LeafError::MissingOrInvalidExtension(_))
    ));

    // Duplicate extensions rejected
    let dup_exts = leaf_testing::wrap_extensions_field(&[&valid_ext, &valid_ext]);
    let leaf_dup_exts = leaf_testing::raw_leaf_with_parts(
        identity.spki_der(),
        &leaf_testing::UNSIGNED_ISSUER_NAME,
        &leaf_testing::EMPTY_NAME,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::EMPTY_SIG_BIT_STRING,
        Some(&dup_exts),
    );
    assert!(matches!(
        parse_unsigned_leaf(&leaf_dup_exts, &[], LeafRole::Client),
        Err(LeafError::MissingOrInvalidExtension(_))
    ));

    // Non-critical extension (omitted critical, FALSE, or non-canonical 0x01) rejected
    for crit in [
        None,
        Some(&[0x01, 0x01, 0x00][..]),
        Some(&[0x01, 0x01, 0x01][..]),
    ] {
        let ext = leaf_testing::raw_extension_tlv(
            &SHAMAN_IDENTITY_EXT_OID_BYTES,
            crit,
            &[0x04, 0x02, 0x01, 0x03],
        );
        let field = leaf_testing::wrap_extensions_field(&[&ext]);
        let leaf = leaf_testing::raw_leaf_with_parts(
            identity.spki_der(),
            &leaf_testing::UNSIGNED_ISSUER_NAME,
            &leaf_testing::EMPTY_NAME,
            &leaf_testing::UNSIGNED_ALG_ID,
            &leaf_testing::UNSIGNED_ALG_ID,
            &leaf_testing::EMPTY_SIG_BIT_STRING,
            Some(&field),
        );
        assert!(matches!(
            parse_unsigned_leaf(&leaf, &[], LeafRole::Client),
            Err(LeafError::MissingOrInvalidExtension(_))
        ));
    }

    // Wrong OID rejected
    let wrong_oid_ext = leaf_testing::raw_extension_tlv(
        &[0x55, 0x1d, 0x13], // basicConstraints
        Some(&[0x01, 0x01, 0xff]),
        &[0x04, 0x02, 0x01, 0x03],
    );
    let field = leaf_testing::wrap_extensions_field(&[&wrong_oid_ext]);
    let leaf = leaf_testing::raw_leaf_with_parts(
        identity.spki_der(),
        &leaf_testing::UNSIGNED_ISSUER_NAME,
        &leaf_testing::EMPTY_NAME,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::EMPTY_SIG_BIT_STRING,
        Some(&field),
    );
    assert!(matches!(
        parse_unsigned_leaf(&leaf, &[], LeafRole::Client),
        Err(LeafError::MissingOrInvalidExtension(_))
    ));

    // Malformed extnValue (raw 2 bytes without inner 04 02 OCTET STRING, or wrong length)
    for bad_val in [
        &[0x01, 0x03][..],
        &[0x04, 0x01, 0x01][..],
        &[0x04, 0x03, 0x01, 0x03, 0x00][..],
    ] {
        let ext = leaf_testing::raw_extension_tlv(
            &SHAMAN_IDENTITY_EXT_OID_BYTES,
            Some(&[0x01, 0x01, 0xff]),
            bad_val,
        );
        let field = leaf_testing::wrap_extensions_field(&[&ext]);
        let leaf = leaf_testing::raw_leaf_with_parts(
            identity.spki_der(),
            &leaf_testing::UNSIGNED_ISSUER_NAME,
            &leaf_testing::EMPTY_NAME,
            &leaf_testing::UNSIGNED_ALG_ID,
            &leaf_testing::UNSIGNED_ALG_ID,
            &leaf_testing::EMPTY_SIG_BIT_STRING,
            Some(&field),
        );
        assert!(matches!(
            parse_unsigned_leaf(&leaf, &[], LeafRole::Client),
            Err(LeafError::MissingOrInvalidExtension(_))
        ));
    }
}

#[test]
fn unsigned_leaf_separates_unsupported_identities_from_damaged_and_bad_subjects() {
    let ml87 = deterministic_signer(IdentityKind::SoftwareMlDsa87, [2; 32]);
    let ml65 = deterministic_signer(IdentityKind::HardwareMlDsa65, [3; 32]);
    let token = InviteToken::from_bytes([0x99; InviteToken::LEN]);

    // Unknown format 0x02 -> UnsupportedIdentity(UnsupportedFormat(2))
    let future_format =
        leaf_testing::custom_unsigned_leaf(0x02, 0x01, ml87.identity().spki_der(), None);
    assert_eq!(
        parse_unsigned_leaf(&future_format, &[], LeafRole::Server),
        Err(LeafError::UnsupportedIdentity(
            DecodeError::UnsupportedFormat(0x02)
        ))
    );

    // Unknown strategy 0x04 -> UnsupportedIdentity(UnsupportedStrategy(4))
    let future_strategy =
        leaf_testing::custom_unsigned_leaf(0x01, 0x04, ml87.identity().spki_der(), None);
    assert_eq!(
        parse_unsigned_leaf(&future_strategy, &[], LeafRole::Server),
        Err(LeafError::UnsupportedIdentity(
            DecodeError::UnsupportedStrategy(0x04)
        ))
    );

    // Disallowed combination: software (0x03) + ML-DSA-65
    let bad_combo =
        leaf_testing::custom_unsigned_leaf(0x01, 0x03, ml65.identity().spki_der(), None);
    assert_eq!(
        parse_unsigned_leaf(&bad_combo, &[], LeafRole::Server),
        Err(LeafError::UnsupportedIdentity(
            DecodeError::UnsupportedCombination {
                strategy: IdentityStrategy::Software,
                algorithm: IdentityAlgorithm::MlDsa65,
            }
        ))
    );

    // Legacy P-256 SPKI -> UnsupportedIdentity(UnsupportedAlgorithm)
    let p256_spki = rcgen::KeyPair::generate()
        .unwrap()
        .subject_public_key_info();
    let legacy_leaf = leaf_testing::custom_unsigned_leaf(0x01, 0x03, &p256_spki, None);
    assert_eq!(
        parse_unsigned_leaf(&legacy_leaf, &[], LeafRole::Server),
        Err(LeafError::UnsupportedIdentity(
            DecodeError::UnsupportedAlgorithm
        ))
    );

    // Server leaf carrying shaman-invite- CN rejected as InvalidSubject
    let server_with_token = leaf_testing::custom_unsigned_leaf(
        0x01,
        0x03,
        ml87.identity().spki_der(),
        Some(token.enrollment_common_name().as_str()),
    );
    assert!(matches!(
        parse_unsigned_leaf(&server_with_token, &[], LeafRole::Server),
        Err(LeafError::InvalidSubject(_))
    ));

    // Client leaf carrying malformed shaman-invite- CN or non-invite CN rejected
    for bad_cn in ["shaman-invite-short", "shaman-server", " shaman-invite-abc"] {
        let leaf = leaf_testing::custom_unsigned_leaf(
            0x01,
            0x03,
            ml87.identity().spki_der(),
            Some(bad_cn),
        );
        assert!(
            matches!(
                parse_unsigned_leaf(&leaf, &[], LeafRole::Client),
                Err(LeafError::InvalidSubject(_))
            ),
            "bad client CN {bad_cn:?} must be rejected"
        );
    }
}

#[test]
fn unsigned_leaf_rejects_empty_issuer_token_smuggling_and_invalid_validity() {
    let signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [4; 32]);
    let identity = signer.identity();
    let token = InviteToken::from_bytes([0xAB; InviteToken::LEN]);
    let cn = token.enrollment_common_name();

    let valid_ext = leaf_testing::raw_extension_tlv(
        &SHAMAN_IDENTITY_EXT_OID_BYTES,
        Some(&[0x01, 0x01, 0xff]),
        &[0x04, 0x02, 0x01, 0x03],
    );
    let exts = leaf_testing::wrap_extensions_field(&[&valid_ext]);

    // 1. Empty issuer rejected (RFC 5280 §4.1.2.4 / RFC 9925 §3.2)
    let empty_issuer = leaf_testing::raw_leaf_with_parts(
        identity.spki_der(),
        &leaf_testing::EMPTY_NAME,
        &leaf_testing::EMPTY_NAME,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::UNSIGNED_ALG_ID,
        &leaf_testing::EMPTY_SIG_BIT_STRING,
        Some(&exts),
    );
    assert!(matches!(
        parse_unsigned_leaf(&empty_issuer, &[], LeafRole::Client),
        Err(LeafError::MalformedDer(_))
    ));

    // 2. Non-canonical or truncated OID in issuer rejected
    for bad_oid in [&[0x80, 0x01][..], &[0x81][..], &[][..]] {
        let bad_issuer = leaf_testing::single_attr_name(bad_oid, 0x0c, b"ok");
        let leaf = leaf_testing::raw_leaf_with_parts(
            identity.spki_der(),
            &bad_issuer,
            &leaf_testing::EMPTY_NAME,
            &leaf_testing::UNSIGNED_ALG_ID,
            &leaf_testing::UNSIGNED_ALG_ID,
            &leaf_testing::EMPTY_SIG_BIT_STRING,
            Some(&exts),
        );
        assert!(
            matches!(
                parse_unsigned_leaf(&leaf, &[], LeafRole::Client),
                Err(LeafError::MalformedDer(_))
            ),
            "bad issuer OID {bad_oid:?} must be rejected"
        );
    }

    // 3. Token smuggling in ANY ASN.1 string type or non-CN attribute rejected
    let utf16_be: Vec<u8> = cn
        .as_str()
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    let utf32_be: Vec<u8> = cn
        .as_str()
        .chars()
        .flat_map(|ch| (ch as u32).to_be_bytes())
        .collect();
    let smuggled_cases: &[(&str, &[u8], u8, &[u8])] = &[
        (
            "CN UTF8String",
            &[0x55, 0x04, 0x03],
            0x0c,
            cn.as_str().as_bytes(),
        ),
        (
            "CN IA5String",
            &[0x55, 0x04, 0x03],
            0x16,
            cn.as_str().as_bytes(),
        ),
        ("CN BMPString", &[0x55, 0x04, 0x03], 0x1e, &utf16_be),
        ("CN UniversalString", &[0x55, 0x04, 0x03], 0x1c, &utf32_be),
        (
            "OrgName UTF8String",
            &[0x55, 0x04, 0x0a],
            0x0c,
            cn.as_str().as_bytes(),
        ),
        ("OrgName BMPString", &[0x55, 0x04, 0x0a], 0x1e, &utf16_be),
    ];
    for &(label, oid, tag, bytes) in smuggled_cases {
        let issuer = leaf_testing::single_attr_name(oid, tag, bytes);
        let leaf = leaf_testing::raw_leaf_with_parts(
            identity.spki_der(),
            &issuer,
            &leaf_testing::EMPTY_NAME,
            &leaf_testing::UNSIGNED_ALG_ID,
            &leaf_testing::UNSIGNED_ALG_ID,
            &leaf_testing::EMPTY_SIG_BIT_STRING,
            Some(&exts),
        );
        assert!(
            matches!(
                parse_unsigned_leaf(&leaf, &[], LeafRole::Client),
                Err(LeafError::InvalidSubject(_))
            ),
            "issuer token smuggling via {label} must be rejected"
        );
    }

    // 4. Validity time checks: notBefore <= notAfter, valid calendar dates, RFC 5280 tag bounds
    type ValidityCase<'a> = (&'a str, u8, &'a [u8], u8, &'a [u8]);
    let invalid_validities: &[ValidityCase<'_>] = &[
        (
            "inverted range",
            0x17,
            b"260101000000Z",
            0x17,
            b"250101000000Z",
        ),
        ("month 13", 0x17, b"251301000000Z", 0x18, b"99991231235959Z"),
        ("day 00", 0x17, b"250100000000Z", 0x18, b"99991231235959Z"),
        (
            "non-leap Feb 29",
            0x17,
            b"250229000000Z",
            0x18,
            b"99991231235959Z",
        ),
        ("hour 24", 0x17, b"250101240000Z", 0x18, b"99991231235959Z"),
        (
            "minute 60",
            0x17,
            b"250101006000Z",
            0x18,
            b"99991231235959Z",
        ),
        (
            "second 60",
            0x17,
            b"250101000060Z",
            0x18,
            b"99991231235959Z",
        ),
        (
            "GeneralizedTime before 2050",
            0x18,
            b"20250101000000Z",
            0x18,
            b"99991231235959Z",
        ),
    ];
    for &(label, nb_tag, nb, na_tag, na) in invalid_validities {
        let validity = leaf_testing::validity_tlv(nb_tag, nb, na_tag, na);
        let leaf = leaf_testing::raw_leaf_with_validity(
            identity.format(),
            identity.strategy().to_byte(),
            identity.spki_der(),
            &validity,
        );
        assert!(
            matches!(
                parse_unsigned_leaf(&leaf, &[], LeafRole::Client),
                Err(LeafError::MalformedDer(_))
            ),
            "invalid validity ({label}) must be rejected"
        );
    }

    // Valid leap-year boundary accepted
    let leap_validity = leaf_testing::validity_tlv(0x17, b"240229000000Z", 0x17, b"280229235959Z");
    let leap_leaf = leaf_testing::raw_leaf_with_validity(
        identity.format(),
        identity.strategy().to_byte(),
        identity.spki_der(),
        &leap_validity,
    );
    assert_eq!(
        parse_unsigned_leaf(&leap_leaf, &[], LeafRole::Client)
            .unwrap()
            .identity,
        *identity
    );
}

#[test]
fn all_16_ordered_strategy_pairs_complete_fresh_mtls_over_x25519_mlkem768() {
    let token = InviteToken::from_bytes([0x55; InviteToken::LEN]);

    for (si, server_kind) in IdentityKind::ALL.into_iter().enumerate() {
        let server_signer = deterministic_signer(server_kind, [si as u8 + 1; 32]);
        let server_pin = server_signer.fingerprint();

        for (ci, client_kind) in IdentityKind::ALL.into_iter().enumerate() {
            let client_signer = deterministic_signer(client_kind, [ci as u8 + 50; 32]);
            let use_token = (si + ci) % 2 == 0;
            let expected_token = use_token.then_some(&token);

            let server_tls = pq_server_config(
                &server_signer,
                Arc::new(AllowAll),
                vec![MULTIPLEXED.to_vec()],
                false,
            )
            .unwrap();
            let client_tls = pq_client_config(
                server_pin,
                &client_signer,
                expected_token,
                vec![MULTIPLEXED.to_vec()],
            )
            .unwrap();

            let (client_conn, server_conn) =
                run_memory_handshake(client_tls.config, server_tls.config).unwrap_or_else(|err| {
                    panic!("({server_kind:?}, {client_kind:?}) failed: {err}")
                });

            assert_eq!(
                client_conn.protocol_version(),
                Some(ProtocolVersion::TLSv1_3)
            );
            assert_eq!(
                client_conn.negotiated_key_exchange_group().unwrap().name(),
                NamedGroup::X25519MLKEM768
            );
            assert_eq!(client_conn.handshake_kind(), Some(HandshakeKind::Full));
            assert_eq!(server_conn.handshake_kind(), Some(HandshakeKind::Full));

            let peer_conn =
                AuthenticatedPeerConnection::from_server_connection(&server_conn, false).unwrap();
            assert_eq!(peer_conn.identity(), client_signer.identity());
            assert_eq!(peer_conn.enrollment_token(), expected_token);

            let srv_conn =
                AuthenticatedServerConnection::from_client_connection(&client_conn, &server_pin)
                    .unwrap();
            assert_eq!(srv_conn.identity(), server_signer.identity());
        }
    }
}

#[test]
fn server_refuses_anonymous_client_and_ineligible_client_before_signature_verification() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [1; 32]);
    let client_signer = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [2; 32]);

    // 1. Anonymous client (no client cert) fails mandatory mTLS
    let server_tls = pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let anon_client = Arc::new(
        ClientConfig::builder_with_provider(pq_pairing_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
                server_signer.fingerprint(),
            )))
            .with_no_client_auth(),
    );
    assert!(
        run_memory_handshake(anon_client, server_tls.config).is_err(),
        "server must reject anonymous client"
    );

    // 2. Ineligible client is rejected in verify_client_cert BEFORE expensive signature verification
    let server_tls = pq_server_config(
        &server_signer,
        Arc::new(DenyAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let client_tls = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    assert!(run_memory_handshake(client_tls.config, server_tls.config.clone()).is_err());
    assert_eq!(server_tls.verifier.eligibility_checks(), 1);
    assert_eq!(
        server_tls.verifier.signature_verifications(),
        0,
        "ineligible client must fail before expensive client signature verification"
    );
    assert_eq!(
        server_tls.verifier.last_failure(),
        Some(PeerAuthFailure::NotEligible)
    );
}

#[test]
fn wrong_pin_and_corrupt_server_signature_abort_without_disclosing_client_leaf_or_token() {
    let honest_server = deterministic_signer(IdentityKind::HardwareMlDsa87, [10; 32]);
    let impostor_server = deterministic_signer(IdentityKind::SoftwareMlDsa87, [11; 32]);
    let raw_client = deterministic_signer(IdentityKind::HardwareMlDsa65, [12; 32]);
    let token = InviteToken::from_bytes([0xAB; InviteToken::LEN]);

    // Case 1: Wrong server pin
    let (client_signer, client_sign_calls) = counting_signer(raw_client.clone());
    let server_tls = pq_server_config(
        &impostor_server,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let client_tls = pq_client_config(
        honest_server.fingerprint(),
        &client_signer,
        Some(&token),
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();

    let (_err, client_reply, secrets) =
        run_until_client_rejects(client_tls.config, &server_tls.config);
    assert_eq!(
        client_tls.verifier.last_failure(),
        Some(PeerAuthFailure::WrongPin {
            expected: honest_server.fingerprint(),
            actual: impostor_server.fingerprint(),
        })
    );
    assert_eq!(client_tls.verifier.wrong_pin_rejections(), 1);
    assert_eq!(server_tls.verifier.eligibility_checks(), 0);
    assert_eq!(client_sign_calls.load(Ordering::Acquire), 0);
    assert_client_emitted_only_fatal_alert(&client_reply, &secrets, &token);

    // Case 2: Matching server pin, but corrupt server CertificateVerify signature
    let bad_server_identity = honest_server.identity().clone();
    let honest_copy = honest_server.clone();
    let bad_sig_server =
        IdentitySigner::new(CallbackSigner::new(bad_server_identity, move |msg| {
            let mut sig = honest_copy.sign(msg)?;
            sig[0] ^= 0xFF;
            Ok(sig)
        }));

    let (client_signer, client_sign_calls) = counting_signer(raw_client);
    let server_tls = pq_server_config(
        &bad_sig_server,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let client_tls = pq_client_config(
        honest_server.fingerprint(),
        &client_signer,
        Some(&token),
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();

    let (_err, client_reply, secrets) =
        run_until_client_rejects(client_tls.config, &server_tls.config);
    assert_eq!(
        client_tls.verifier.last_failure(),
        Some(PeerAuthFailure::FailedProof(
            VerifyError::SignatureVerificationFailed
        ))
    );
    assert_eq!(server_tls.verifier.eligibility_checks(), 0);
    assert_eq!(client_sign_calls.load(Ordering::Acquire), 0);
    assert_client_emitted_only_fatal_alert(&client_reply, &secrets, &token);
}

#[derive(Debug, Default)]
struct CaptureHsSecrets {
    server_hs: StdMutex<Option<Vec<u8>>>,
    client_hs: StdMutex<Option<Vec<u8>>>,
}

impl KeyLog for CaptureHsSecrets {
    fn log(&self, label: &str, _client_random: &[u8], secret: &[u8]) {
        match label {
            "SERVER_HANDSHAKE_TRAFFIC_SECRET" => {
                *self.server_hs.lock().unwrap() = Some(secret.to_vec());
            }
            "CLIENT_HANDSHAKE_TRAFFIC_SECRET" => {
                *self.client_hs.lock().unwrap() = Some(secret.to_vec());
            }
            _ => {}
        }
    }
}

/// Decrypts every TLS 1.3 encrypted (`0x17`) record in `wire` using `hs_secret`
/// (AES-256-GCM-SHA384) and returns `(inner_content_type, plaintext_without_type)`
/// for each record. Used to mathematically verify that a client aborted with
/// ONLY a 2-byte fatal TLS alert and emitted zero leaf or token bytes.
fn decrypt_tls13_records_sha384(wire: &[u8], hs_secret: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let key_bytes = tls13_hkdf_expand_label_sha384(hs_secret, b"key", 32);
    let iv_bytes = tls13_hkdf_expand_label_sha384(hs_secret, b"iv", 12);
    let open_key =
        aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &key_bytes).unwrap());

    let mut out = Vec::new();
    let mut offset = 0;
    let mut seq = 0u64;
    while offset < wire.len() {
        let rec_type = wire[offset];
        let version = [wire[offset + 1], wire[offset + 2]];
        let len = u16::from_be_bytes([wire[offset + 3], wire[offset + 4]]) as usize;
        let mut payload = wire[offset + 5..offset + 5 + len].to_vec();
        offset += 5 + len;
        if rec_type == 0x17 {
            let mut nonce = [0u8; 12];
            nonce.copy_from_slice(&iv_bytes);
            for (b, s) in nonce[4..].iter_mut().zip(seq.to_be_bytes()) {
                *b ^= s;
            }
            seq += 1;
            let aad_bytes = [
                rec_type,
                version[0],
                version[1],
                (payload.len() >> 8) as u8,
                (payload.len() & 0xff) as u8,
            ];
            let plaintext = open_key
                .open_in_place(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::from(aad_bytes),
                    &mut payload,
                )
                .unwrap();
            let (&inner_type, body) = plaintext.split_last().unwrap();
            out.push((inner_type, body.to_vec()));
        }
    }
    out
}

/// Runs a client-server handshake until the client rejects the server's flight,
/// returning `(client_err, client_reply_wire_bytes, captured_secrets)`.
fn run_until_client_rejects(
    client_cfg: Arc<ClientConfig>,
    server_cfg: &ServerConfig,
) -> (TlsError, Vec<u8>, Arc<CaptureHsSecrets>) {
    let secrets = Arc::new(CaptureHsSecrets::default());
    let mut srv = server_cfg.clone();
    srv.key_log = secrets.clone();
    let mut client = ClientConnection::new(
        client_cfg,
        ServerName::try_from(SERVING_IDENTITY_NAME).unwrap(),
    )
    .unwrap();
    let mut server = ServerConnection::new(Arc::new(srv)).unwrap();

    // 1. Client -> Server: ClientHello
    let mut c2s = Vec::new();
    client.write_tls(&mut c2s).unwrap();
    server.read_tls(&mut Cursor::new(&c2s)).unwrap();
    server.process_new_packets().unwrap();

    // 2. Server -> Client: ServerHello + EncryptedExtensions + CertificateRequest + Certificate + CertificateVerify + Finished
    let mut s2c = Vec::new();
    server.write_tls(&mut s2c).unwrap();
    let mut cursor = Cursor::new(s2c);
    let mut client_err = None;
    while cursor.position() < cursor.get_ref().len() as u64 {
        client.read_tls(&mut cursor).unwrap();
        if let Err(err) = client.process_new_packets() {
            client_err = Some(err);
            break;
        }
    }
    let err = client_err.expect("client must reject the server flight");
    let mut client_reply = Vec::new();
    client.write_tls(&mut client_reply).unwrap();
    (err, client_reply, secrets)
}

fn assert_client_emitted_only_fatal_alert(
    client_reply: &[u8],
    secrets: &CaptureHsSecrets,
    token: &InviteToken,
) {
    let client_hs = secrets
        .client_hs
        .lock()
        .unwrap()
        .clone()
        .expect("CLIENT_HANDSHAKE_TRAFFIC_SECRET captured");
    let decrypted = decrypt_tls13_records_sha384(client_reply, &client_hs);
    assert_eq!(
        decrypted.len(),
        1,
        "client must emit only a single encrypted fatal alert record"
    );
    assert_eq!(
        decrypted[0].0, 0x15,
        "client record must be TLS Alert (0x15), never Handshake/Certificate"
    );
    assert_eq!(decrypted[0].1.len(), 2, "TLS alert body must be 2 bytes");
    assert_eq!(decrypted[0].1[0], 2, "TLS alert level must be Fatal (2)");
    // Belt-and-suspenders: neither raw wire nor decrypted alert contains token bytes or CN.
    let cn = token.enrollment_common_name();
    assert!(
        !client_reply.windows(cn.len()).any(|w| w == cn.as_bytes()),
        "token CN must never appear on wire"
    );
}

/// Derives TLS 1.3 traffic key and IV using HKDF-Expand-Label over SHA-384
/// (matching `TLS13_AES_256_GCM_SHA384`).
fn tls13_hkdf_expand_label_sha384(secret: &[u8], label: &[u8], out_len: usize) -> Vec<u8> {
    let prk = hkdf::Prk::new_less_safe(hkdf::HKDF_SHA384, secret);
    let full_label = [b"tls13 ".as_slice(), label].concat();
    let mut info = Vec::with_capacity(2 + 1 + full_label.len() + 1);
    info.extend_from_slice(&(out_len as u16).to_be_bytes());
    info.push(full_label.len() as u8);
    info.extend_from_slice(&full_label);
    info.push(0); // empty context
    struct Len(usize);
    impl hkdf::KeyType for Len {
        fn len(&self) -> usize {
            self.0
        }
    }
    let info_slices = [info.as_slice()];
    let okm = prk.expand(&info_slices, Len(out_len)).unwrap();
    let mut out = vec![0u8; out_len];
    okm.fill(&mut out).unwrap();
    out
}

/// Proves that even after a server's certificate matches the expected pin AND
/// its `CertificateVerify` succeeds, a tampered server `Finished` verify_data
/// aborts the handshake BEFORE the client resolves or sends its leaf/token.
#[test]
fn tampered_server_finished_aborts_without_disclosing_client_leaf_or_token() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [20; 32]);
    let raw_client = deterministic_signer(IdentityKind::SoftwareMlDsa87, [21; 32]);
    let (client_signer, client_sign_calls) = counting_signer(raw_client);
    let token = InviteToken::from_bytes([0xCD; InviteToken::LEN]);

    let key_log = Arc::new(CaptureHsSecrets::default());
    let mut server_cfg = (*pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap()
    .config)
        .clone();
    server_cfg.key_log = key_log.clone();

    let client_tls = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        Some(&token),
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();

    let mut client = ClientConnection::new(
        client_tls.config,
        ServerName::try_from(SERVING_IDENTITY_NAME).unwrap(),
    )
    .unwrap();
    let mut server = ServerConnection::new(Arc::new(server_cfg)).unwrap();

    // 1. Client -> Server: ClientHello
    let mut c2s = Vec::new();
    client.write_tls(&mut c2s).unwrap();
    server.read_tls(&mut Cursor::new(&c2s)).unwrap();
    server.process_new_packets().unwrap();

    // 2. Server -> Client: ServerHello + CCS + encrypted handshake records
    //    (EncryptedExtensions, CertificateRequest, Certificate, CertificateVerify, Finished)
    let mut s2c = Vec::new();
    server.write_tls(&mut s2c).unwrap();
    let hs_secret = key_log
        .server_hs
        .lock()
        .unwrap()
        .clone()
        .expect("SERVER_HANDSHAKE_TRAFFIC_SECRET captured");
    assert_eq!(
        hs_secret.len(),
        48,
        "AES-256-GCM-SHA384 uses 48-byte secret"
    );

    let key_bytes = tls13_hkdf_expand_label_sha384(&hs_secret, b"key", 32);
    let iv_bytes = tls13_hkdf_expand_label_sha384(&hs_secret, b"iv", 12);
    let open_key =
        aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &key_bytes).unwrap());
    let seal_key =
        aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &key_bytes).unwrap());

    // Split server flight into TLS records and flip 1 bit inside the final
    // encrypted handshake record (which ends with the 52-byte TLS 1.3 Finished
    // message: 0x14 0x00 0x00 0x30 || 48-byte verify_data).
    let mut records: Vec<(u8, [u8; 2], Vec<u8>)> = Vec::new();
    let mut offset = 0;
    while offset < s2c.len() {
        let rec_type = s2c[offset];
        let version = [s2c[offset + 1], s2c[offset + 2]];
        let len = u16::from_be_bytes([s2c[offset + 3], s2c[offset + 4]]) as usize;
        let payload = s2c[offset + 5..offset + 5 + len].to_vec();
        records.push((rec_type, version, payload));
        offset += 5 + len;
    }

    let mut app_data_seq = 0u64;
    let last_app_idx = records
        .iter()
        .rposition(|(ty, _, _)| *ty == 0x17)
        .expect("encrypted handshake records present");

    let mut tampered_s2c = Vec::new();
    for (idx, (rec_type, version, mut payload)) in records.into_iter().enumerate() {
        if rec_type == 0x17 {
            let seq = app_data_seq;
            app_data_seq += 1;
            if idx == last_app_idx {
                let mut nonce = [0u8; 12];
                nonce.copy_from_slice(&iv_bytes);
                for (b, s) in nonce[4..].iter_mut().zip(seq.to_be_bytes()) {
                    *b ^= s;
                }
                let aad_bytes = [
                    rec_type,
                    version[0],
                    version[1],
                    (payload.len() >> 8) as u8,
                    (payload.len() & 0xff) as u8,
                ];
                let plaintext = open_key
                    .open_in_place(
                        aead::Nonce::assume_unique_for_key(nonce),
                        aead::Aad::from(aad_bytes),
                        &mut payload,
                    )
                    .unwrap();
                // Strip inner content type (0x16 = Handshake) and confirm the
                // tail of the plaintext is a Finished message (type 0x14, len 48).
                assert_eq!(*plaintext.last().unwrap(), 0x16);
                let hs_end = plaintext.len() - 1;
                assert_eq!(plaintext[hs_end - 52], 0x14, "Finished handshake type");
                assert_eq!(&plaintext[hs_end - 51..hs_end - 48], &[0x00, 0x00, 0x30]);
                // Flip 1 bit in the Finished verify_data ONLY (Certificate and
                // CertificateVerify remain untouched and cryptographically valid).
                plaintext[hs_end - 1] ^= 0x01;
                let mut reencrypted = plaintext.to_vec();
                seal_key
                    .seal_in_place_append_tag(
                        aead::Nonce::assume_unique_for_key(nonce),
                        aead::Aad::from(aad_bytes),
                        &mut reencrypted,
                    )
                    .unwrap();
                payload = reencrypted;
            }
        }
        tampered_s2c.push(rec_type);
        tampered_s2c.extend_from_slice(&version);
        tampered_s2c.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        tampered_s2c.extend_from_slice(&payload);
    }

    // Feed tampered server flight to client.
    let mut cursor = Cursor::new(tampered_s2c);
    let mut client_err = None;
    while cursor.position() < cursor.get_ref().len() as u64 {
        client.read_tls(&mut cursor).unwrap();
        if let Err(err) = client.process_new_packets() {
            client_err = Some(err);
            break;
        }
    }

    assert_eq!(
        client_err,
        Some(TlsError::DecryptError),
        "tampered server Finished must fail with DecryptError"
    );
    assert_eq!(
        client_tls.verifier.cert_verified_count(),
        1,
        "server Certificate passed pin check before Finished"
    );
    assert_eq!(
        client_tls.verifier.sig_verified_count(),
        1,
        "server CertificateVerify passed before Finished"
    );
    assert_eq!(
        client_sign_calls.load(Ordering::Acquire),
        0,
        "client MUST NOT sign when server Finished fails"
    );

    // Decrypt what the client writes back: ONLY a 2-byte fatal TLS alert,
    // NEVER a Certificate message and ZERO enrolment token bytes.
    let mut client_reply = Vec::new();
    client.write_tls(&mut client_reply).unwrap();
    assert_client_emitted_only_fatal_alert(&client_reply, &key_log, &token);
}

/// Decrypts every `0x17` encrypted TLS 1.3 handshake record in `wire` using
/// `hs_secret` (AES-256-GCM-SHA384), replaces the single Shaman extension
/// strategy byte (`from_strategy` -> `to_strategy`) inside the wire
/// `Certificate` message while leaving genuine `CertificateVerify` and
/// `Finished` untouched, and re-encrypts each record with its original sequence
/// number and nonce.
fn substitute_strategy_byte_in_wire_certificate(
    wire: &[u8],
    hs_secret: &[u8],
    format: u8,
    from_strategy: u8,
    to_strategy: u8,
) -> Vec<u8> {
    assert_eq!(hs_secret.len(), 48, "AES-256-GCM-SHA384 48-byte secret");
    let key_bytes = tls13_hkdf_expand_label_sha384(hs_secret, b"key", 32);
    let iv_bytes = tls13_hkdf_expand_label_sha384(hs_secret, b"iv", 12);
    let open_key =
        aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &key_bytes).unwrap());
    let seal_key =
        aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &key_bytes).unwrap());

    struct RawRecord {
        rec_type: u8,
        version: [u8; 2],
        payload: Vec<u8>,
        app_seq: Option<u64>,
        hs_inner_len: Option<usize>,
        inner_type: Option<u8>,
    }

    let mut records = Vec::new();
    let mut hs_stream = Vec::new();
    let mut offset = 0;
    let mut app_seq = 0u64;
    while offset < wire.len() {
        let rec_type = wire[offset];
        let version = [wire[offset + 1], wire[offset + 2]];
        let len = u16::from_be_bytes([wire[offset + 3], wire[offset + 4]]) as usize;
        let mut payload = wire[offset + 5..offset + 5 + len].to_vec();
        offset += 5 + len;

        if rec_type == 0x17 {
            let seq = app_seq;
            app_seq += 1;
            let mut nonce = [0u8; 12];
            nonce.copy_from_slice(&iv_bytes);
            for (b, s) in nonce[4..].iter_mut().zip(seq.to_be_bytes()) {
                *b ^= s;
            }
            let aad_bytes = [
                rec_type,
                version[0],
                version[1],
                (payload.len() >> 8) as u8,
                (payload.len() & 0xff) as u8,
            ];
            let plaintext = open_key
                .open_in_place(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::from(aad_bytes),
                    &mut payload,
                )
                .unwrap();
            let mut pt = plaintext.to_vec();
            while pt.last() == Some(&0) {
                pt.pop();
            }
            let inner_type = pt.pop().expect("TLS 1.3 inner content type");
            if inner_type == 0x16 {
                let inner_len = pt.len();
                hs_stream.extend_from_slice(&pt);
                records.push(RawRecord {
                    rec_type,
                    version,
                    payload: Vec::new(),
                    app_seq: Some(seq),
                    hs_inner_len: Some(inner_len),
                    inner_type: Some(inner_type),
                });
            } else {
                pt.push(inner_type);
                records.push(RawRecord {
                    rec_type,
                    version,
                    payload: pt,
                    app_seq: Some(seq),
                    hs_inner_len: None,
                    inner_type: Some(inner_type),
                });
            }
        } else {
            records.push(RawRecord {
                rec_type,
                version,
                payload,
                app_seq: None,
                hs_inner_len: None,
                inner_type: None,
            });
        }
    }

    // Locate the exact critical Shaman extension inside the Certificate message:
    // 06 14 <20-byte OID> 01 01 ff 04 04 04 02 <format> <from_strategy>
    let mut needle = Vec::with_capacity(2 + SHAMAN_IDENTITY_EXT_OID_BYTES.len() + 9);
    needle.extend_from_slice(&[0x06, SHAMAN_IDENTITY_EXT_OID_BYTES.len() as u8]);
    needle.extend_from_slice(&SHAMAN_IDENTITY_EXT_OID_BYTES);
    needle.extend_from_slice(&[
        0x01,
        0x01,
        0xff,
        0x04,
        0x04,
        0x04,
        0x02,
        format,
        from_strategy,
    ]);
    let mut replacement = needle.clone();
    *replacement.last_mut().unwrap() = to_strategy;

    let matches: Vec<usize> = hs_stream
        .windows(needle.len())
        .enumerate()
        .filter_map(|(idx, window)| (window == needle.as_slice()).then_some(idx))
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected exactly one Shaman identity extension in wire Certificate flight"
    );
    let pos = matches[0];
    hs_stream[pos..pos + needle.len()].copy_from_slice(&replacement);

    let mut hs_cursor = 0usize;
    let mut out = Vec::with_capacity(wire.len());
    for rec in records {
        let final_payload = if let Some(seq) = rec.app_seq {
            let mut plaintext = if let Some(inner_len) = rec.hs_inner_len {
                let mut slice = hs_stream[hs_cursor..hs_cursor + inner_len].to_vec();
                hs_cursor += inner_len;
                slice.push(rec.inner_type.unwrap());
                slice
            } else {
                rec.payload
            };
            let sealed_len = plaintext.len() + 16;
            let mut nonce = [0u8; 12];
            nonce.copy_from_slice(&iv_bytes);
            for (b, s) in nonce[4..].iter_mut().zip(seq.to_be_bytes()) {
                *b ^= s;
            }
            let aad_bytes = [
                rec.rec_type,
                rec.version[0],
                rec.version[1],
                (sealed_len >> 8) as u8,
                (sealed_len & 0xff) as u8,
            ];
            seal_key
                .seal_in_place_append_tag(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::from(aad_bytes),
                    &mut plaintext,
                )
                .unwrap();
            plaintext
        } else {
            rec.payload
        };
        out.push(rec.rec_type);
        out.extend_from_slice(&rec.version);
        out.extend_from_slice(&(final_payload.len() as u16).to_be_bytes());
        out.extend_from_slice(&final_payload);
    }
    assert_eq!(hs_cursor, hs_stream.len());
    out
}

/// Changing only the declared strategy byte (`0x01` hardware -> `0x03` software)
/// on the exact same ML-DSA-87 SPKI invalidates the TLS proof even on first use
/// (no prior pin), and fails `WrongPin` against a pinned peer even if freshly
/// re-signed.
#[test]
fn substituting_strategy_declaration_invalidates_proof_even_on_first_use() {
    let (hw_87, sw_87) = reused_ml_dsa_87_pair([0x77; 32]);
    assert_eq!(hw_87.identity().spki_der(), sw_87.identity().spki_der());
    assert_ne!(hw_87.fingerprint(), sw_87.fingerprint());

    // 1. Freshly re-signed software declaration against a client pinning the
    //    hardware identity fails with WrongPin without disclosing the client token.
    let raw_client = deterministic_signer(IdentityKind::HardwareMlDsa65, [0x78; 32]);
    let (client_signer, client_sign_calls) = counting_signer(raw_client);
    let token = InviteToken::from_bytes([0x33; InviteToken::LEN]);
    let sw_server_tls = pq_server_config(
        &sw_87,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let client_tls = pq_client_config(
        hw_87.fingerprint(),
        &client_signer,
        Some(&token),
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    let (_err, client_reply, secrets) =
        run_until_client_rejects(client_tls.config, &sw_server_tls.config);
    assert_eq!(
        client_tls.verifier.last_failure(),
        Some(PeerAuthFailure::WrongPin {
            expected: hw_87.fingerprint(),
            actual: sw_87.fingerprint(),
        })
    );
    assert_eq!(client_sign_calls.load(Ordering::Acquire), 0);
    assert_client_emitted_only_fatal_alert(&client_reply, &secrets, &token);

    // 2. Wire-level Server Certificate strategy substitution (`0x01` -> `0x03`)
    //    reusing the honest hardware server's genuine CertificateVerify:
    //    Even when the client pins the SUBSTITUTED software fingerprint (`sw_87`),
    //    the transcript hash changes so proof fails with FailedProof and zero
    //    client token disclosure.
    let server_key_log = Arc::new(CaptureHsSecrets::default());
    let mut honest_hw_server_cfg = (*pq_server_config(
        &hw_87,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap()
    .config)
        .clone();
    honest_hw_server_cfg.key_log = server_key_log.clone();

    let (client_signer2, client_sign_calls2) = counting_signer(deterministic_signer(
        IdentityKind::HardwareMlDsa65,
        [0x7a; 32],
    ));
    let client_tls_pinning_sw = pq_client_config(
        sw_87.fingerprint(),
        &client_signer2,
        Some(&token),
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();

    let mut client = ClientConnection::new(
        client_tls_pinning_sw.config,
        ServerName::try_from(SERVING_IDENTITY_NAME).unwrap(),
    )
    .unwrap();
    let mut server = ServerConnection::new(Arc::new(honest_hw_server_cfg)).unwrap();

    let mut c2s = Vec::new();
    client.write_tls(&mut c2s).unwrap();
    server.read_tls(&mut Cursor::new(&c2s)).unwrap();
    server.process_new_packets().unwrap();

    let mut s2c = Vec::new();
    server.write_tls(&mut s2c).unwrap();
    let server_hs = server_key_log
        .server_hs
        .lock()
        .unwrap()
        .clone()
        .expect("SERVER_HANDSHAKE_TRAFFIC_SECRET captured");
    let tampered_s2c = substitute_strategy_byte_in_wire_certificate(
        &s2c,
        &server_hs,
        0x01,
        IdentityStrategy::Hardware.to_byte(),
        IdentityStrategy::Software.to_byte(),
    );

    let mut cursor = Cursor::new(tampered_s2c);
    let mut client_err = None;
    while cursor.position() < cursor.get_ref().len() as u64 {
        client.read_tls(&mut cursor).unwrap();
        if let Err(err) = client.process_new_packets() {
            client_err = Some(err);
            break;
        }
    }
    assert!(
        client_err.is_some(),
        "wire strategy substitution on server Certificate must fail handshake"
    );
    assert_eq!(
        client_tls_pinning_sw.verifier.cert_verified_count(),
        1,
        "substituted server leaf matched sw_87 pin before CertificateVerify"
    );
    assert_eq!(
        client_tls_pinning_sw.verifier.last_failure(),
        Some(PeerAuthFailure::FailedProof(
            VerifyError::SignatureVerificationFailed
        ))
    );
    assert_eq!(client_sign_calls2.load(Ordering::Acquire), 0);
    let mut client_reply2 = Vec::new();
    client.write_tls(&mut client_reply2).unwrap();
    assert_client_emitted_only_fatal_alert(&client_reply2, &server_key_log, &token);

    // 3. Wire-level Client Certificate strategy substitution (`0x01` -> `0x03`)
    //    on FIRST USE (server uses `AllowAll` — NO prior pin on client!):
    //    Honest `hw_87` client signs genuine CertificateVerify over its `0x01`
    //    leaf; MITM flips ONLY `0x01` -> `0x03` in the encrypted client
    //    Certificate record and re-encrypts -> server verifies eligibility on
    //    the substituted `sw_87` identity and rejects the reused genuine proof
    //    with `PeerAuthFailure::FailedProof(SignatureVerificationFailed)`.
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa65, [0x79; 32]);
    let first_use_server_tls = pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let client_key_log = Arc::new(CaptureHsSecrets::default());
    let mut honest_hw_client_cfg = (*pq_client_config(
        server_signer.fingerprint(),
        &hw_87,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap()
    .config)
        .clone();
    honest_hw_client_cfg.key_log = client_key_log.clone();

    let mut client = ClientConnection::new(
        Arc::new(honest_hw_client_cfg),
        ServerName::try_from(SERVING_IDENTITY_NAME).unwrap(),
    )
    .unwrap();
    let mut server = ServerConnection::new(first_use_server_tls.config).unwrap();

    // ClientHello -> Server
    let mut c2s = Vec::new();
    client.write_tls(&mut c2s).unwrap();
    server.read_tls(&mut Cursor::new(&c2s)).unwrap();
    server.process_new_packets().unwrap();

    // ServerHello + Server flight -> Client
    let mut s2c = Vec::new();
    server.write_tls(&mut s2c).unwrap();
    let mut cursor = Cursor::new(&s2c);
    while cursor.position() < cursor.get_ref().len() as u64 {
        client.read_tls(&mut cursor).unwrap();
        client.process_new_packets().unwrap();
    }

    // Honest client emits Certificate (0x01) + genuine CertificateVerify + Finished
    let mut client_flight = Vec::new();
    client.write_tls(&mut client_flight).unwrap();
    let client_hs = client_key_log
        .client_hs
        .lock()
        .unwrap()
        .clone()
        .expect("CLIENT_HANDSHAKE_TRAFFIC_SECRET captured");
    let tampered_client_flight = substitute_strategy_byte_in_wire_certificate(
        &client_flight,
        &client_hs,
        0x01,
        IdentityStrategy::Hardware.to_byte(),
        IdentityStrategy::Software.to_byte(),
    );

    let mut cursor = Cursor::new(tampered_client_flight);
    let mut server_err = None;
    while cursor.position() < cursor.get_ref().len() as u64 {
        server.read_tls(&mut cursor).unwrap();
        if let Err(err) = server.process_new_packets() {
            server_err = Some(err);
            break;
        }
    }
    assert!(
        server_err.is_some(),
        "wire strategy substitution on client Certificate must fail even on first use"
    );
    assert_eq!(
        first_use_server_tls.verifier.eligibility_checks(),
        1,
        "server accepted substituted leaf into eligibility check on first use"
    );
    assert_eq!(
        first_use_server_tls.verifier.signature_verifications(),
        1,
        "server verified genuine CertificateVerify against substituted leaf transcript"
    );
    assert_eq!(
        first_use_server_tls.verifier.last_failure(),
        Some(PeerAuthFailure::FailedProof(
            VerifyError::SignatureVerificationFailed
        ))
    );
}

#[test]
fn composite_signature_rejects_corrupted_ml_dsa_half_or_corrupted_p256_half() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [30; 32]);
    let hybrid_client = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [31; 32]);

    for (label, corrupt_index) in [("ml-dsa-65 half", 0usize), ("p-256 half", 3315usize)] {
        let base = hybrid_client.clone();
        let bad_client = IdentitySigner::new(CallbackSigner::new(
            hybrid_client.identity().clone(),
            move |msg| {
                let mut sig = base.sign(msg)?;
                sig[corrupt_index] ^= 0x01;
                Ok(sig)
            },
        ));
        let server_tls = pq_server_config(
            &server_signer,
            Arc::new(AllowAll),
            vec![MULTIPLEXED.to_vec()],
            false,
        )
        .unwrap();
        let client_tls = pq_client_config(
            server_signer.fingerprint(),
            &bad_client,
            None,
            vec![MULTIPLEXED.to_vec()],
        )
        .unwrap();
        assert!(
            run_memory_handshake(client_tls.config, server_tls.config).is_err(),
            "corrupted {label} must fail handshake"
        );
        assert!(matches!(
            server_tls.verifier.last_failure(),
            Some(PeerAuthFailure::FailedProof(_))
        ));
    }
}

#[test]
fn pq_server_and_client_reject_classical_only_peers_and_emit_zero_resumption_tickets() {
    let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [40; 32]);
    let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa65, [41; 32]);

    // 1. Server emits zero TLS 1.3 tickets even when client tries to cache them.
    #[derive(Debug)]
    struct TicketSpy {
        inner: ClientSessionMemoryCache,
        inserted: AtomicUsize,
    }
    impl ClientSessionStore for TicketSpy {
        fn set_kx_hint(&self, server_name: ServerName<'static>, group: NamedGroup) {
            self.inner.set_kx_hint(server_name, group);
        }
        fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<NamedGroup> {
            self.inner.kx_hint(server_name)
        }
        fn set_tls12_session(&self, n: ServerName<'static>, v: Tls12ClientSessionValue) {
            self.inner.set_tls12_session(n, v);
        }
        fn tls12_session(&self, n: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
            self.inner.tls12_session(n)
        }
        fn remove_tls12_session(&self, n: &ServerName<'static>) {
            self.inner.remove_tls12_session(n);
        }
        fn insert_tls13_ticket(&self, n: ServerName<'static>, v: Tls13ClientSessionValue) {
            self.inserted.fetch_add(1, Ordering::AcqRel);
            self.inner.insert_tls13_ticket(n, v);
        }
        fn take_tls13_ticket(&self, n: &ServerName<'static>) -> Option<Tls13ClientSessionValue> {
            self.inner.take_tls13_ticket(n)
        }
    }

    let spy = Arc::new(TicketSpy {
        inner: ClientSessionMemoryCache::new(16),
        inserted: AtomicUsize::new(0),
    });
    let server_tls = pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let mut caching_client = (*pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap()
    .config)
        .clone();
    caching_client.resumption = Resumption::store(spy.clone());
    let caching_client = Arc::new(caching_client);

    for _ in 0..2 {
        let (c, s) =
            run_memory_handshake(caching_client.clone(), server_tls.config.clone()).unwrap();
        assert_eq!(c.handshake_kind(), Some(HandshakeKind::Full));
        assert_eq!(s.handshake_kind(), Some(HandshakeKind::Full));
    }
    assert_eq!(spy.inserted.load(Ordering::Acquire), 0);
    assert_eq!(server_tls.verifier.eligibility_checks(), 2);
    assert_eq!(server_tls.verifier.signature_verifications(), 2);

    // 2. Client ignores tickets from a server that tries to issue them.
    let mut ticket_server = (*pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap()
    .config)
        .clone();
    ticket_server.send_tls13_tickets = 2;
    let ticket_server = Arc::new(ticket_server);
    let client_tls = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    for _ in 0..2 {
        let (c, s) =
            run_memory_handshake(client_tls.config.clone(), ticket_server.clone()).unwrap();
        assert_eq!(c.handshake_kind(), Some(HandshakeKind::Full));
        assert_eq!(s.handshake_kind(), Some(HandshakeKind::Full));
    }

    // 3. Classical-only client cannot negotiate with PQ server (no classical KX fallback)
    let classical_provider = Arc::new(shaman_tls::testing::ring_provider());
    let classical_client = Arc::new(
        ClientConfig::builder_with_provider(classical_provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
                server_signer.fingerprint(),
            )))
            .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(certified_client_leaf(
                &client_signer,
                None,
            )))),
    );
    assert!(
        run_memory_handshake(classical_client, server_tls.config.clone()).is_err(),
        "PQ server must reject classical-only client"
    );

    // 4. PQ client refuses classical-only server (no classical retry)
    let classical_server = Arc::new(
        ServerConfig::builder_with_provider(classical_provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(Arc::new(PqClientVerifier::new(Arc::new(AllowAll))))
            .with_cert_resolver(Arc::new(SingleCertAndKey::from(certified_server_leaf(
                &server_signer,
            )))),
    );
    assert!(
        run_memory_handshake(client_tls.config, classical_server).is_err(),
        "PQ client must reject classical-only server"
    );
}

#[test]
fn unsupported_leaf_in_handshake_preserves_unsupported_diagnostic_distinct_from_failed_proof() {
    let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [60; 32]);
    let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [61; 32]);

    // Server presents leaf declaring unsupported format 0x02
    let unsupported_leaf = leaf_testing::custom_unsigned_leaf(
        0x02,
        0x01,
        server_signer.identity().spki_der(),
        Some("shaman-server"),
    );
    let server_ck = certified_custom_leaf(unsupported_leaf, &server_signer);
    let server_tls = pq_server_config_with_resolver(
        Arc::new(SingleCertAndKey::from(server_ck)),
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    let client_tls = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();

    assert!(run_memory_handshake(client_tls.config, server_tls.config).is_err());
    assert_eq!(
        client_tls.verifier.last_failure(),
        Some(PeerAuthFailure::Unsupported(
            DecodeError::UnsupportedFormat(0x02)
        ))
    );
}

#[test]
fn carried_server_resolver_requires_h2_alpn_before_presenting_leaf() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [70; 32]);
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [71; 32]);

    let carried_server = pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        true,
    )
    .unwrap();

    // Client without h2 ALPN is refused
    let non_h2_client = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![b"http/1.1".to_vec()],
    )
    .unwrap();
    assert!(run_memory_handshake(non_h2_client.config, carried_server.config.clone()).is_err());

    // Client with h2 ALPN succeeds
    let h2_client = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    let (c, _) = run_memory_handshake(h2_client.config, carried_server.config).unwrap();
    assert_eq!(c.alpn_protocol(), Some(MULTIPLEXED));
}

#[test]
fn pq_remote_store_keys_by_full_pin_and_preserves_authenticated_details() {
    let server_signer = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [80; 32]);
    let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [81; 32]);

    let server_tls = pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let client_tls = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    let (client_conn, _) = run_memory_handshake(client_tls.config, server_tls.config).unwrap();
    let auth_server = AuthenticatedServerConnection::from_client_connection(
        &client_conn,
        &server_signer.fingerprint(),
    )
    .unwrap();

    let store = PqRemoteStore::new();
    let grant = PeerGrantPreset::Operate.grant();
    let saved = store.upsert_authenticated(
        &auth_server,
        "workstation".to_owned(),
        vec![Way::Relay("https://relay.example.com".to_owned())],
        grant.clone(),
    );
    assert_eq!(saved.fingerprint, server_signer.fingerprint());
    assert_eq!(saved.strategy, IdentityStrategy::Hybrid);
    assert_eq!(saved.algorithm, IdentityAlgorithm::MlDsa65EcdsaP256Sha512);
    assert_eq!(
        store.find_by_authenticated_server(&auth_server),
        Some(saved.clone())
    );
    assert!(store.holds_pin(&server_signer.fingerprint()));
    assert!(!store.holds_pin(&Fingerprint::from_bytes([0x00; 32])));
    assert_eq!(
        store.remove_by_pin(&server_signer.fingerprint()),
        Some(saved)
    );
    assert!(!store.holds_pin(&server_signer.fingerprint()));
}

/// Ensure a server presenting a custom resolver with a wrong TLS signature scheme
/// fails proof verification with `VerifyError::SchemeMismatch`.
#[test]
fn wrong_tls_signature_scheme_fails_with_scheme_mismatch() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [90; 32]);
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [91; 32]);

    #[derive(Debug)]
    struct WrongSchemeKey {
        signer: IdentitySigner,
    }
    impl rustls::sign::SigningKey for WrongSchemeKey {
        fn choose_scheme(
            &self,
            offered: &[SignatureScheme],
        ) -> Option<Box<dyn rustls::sign::Signer>> {
            // Deliberately pick ML_DSA_65 (0x0905) for an ML-DSA-87 certificate!
            offered.contains(&SignatureScheme::ML_DSA_65).then(|| {
                Box::new(WrongSchemeSigner(self.signer.clone())) as Box<dyn rustls::sign::Signer>
            })
        }
        fn algorithm(&self) -> SignatureAlgorithm {
            SignatureAlgorithm::Unknown(0)
        }
        fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
            Some(SubjectPublicKeyInfoDer::from(
                self.signer.identity().spki_der(),
            ))
        }
    }
    #[derive(Debug)]
    struct WrongSchemeSigner(IdentitySigner);
    impl rustls::sign::Signer for WrongSchemeSigner {
        fn sign(&self, message: &[u8]) -> Result<Vec<u8>, TlsError> {
            self.0
                .sign(message)
                .map_err(|e| TlsError::General(e.to_string()))
        }
        fn scheme(&self) -> SignatureScheme {
            SignatureScheme::ML_DSA_65
        }
    }
    #[derive(Debug)]
    struct FixedServerCert(Arc<CertifiedKey>);
    impl ResolvesServerCert for FixedServerCert {
        fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            Some(self.0.clone())
        }
    }

    let bad_ck = Arc::new(CertifiedKey::new(
        vec![build_server_leaf(server_signer.identity())],
        Arc::new(WrongSchemeKey {
            signer: server_signer.clone(),
        }),
    ));
    let server_tls = pq_server_config_with_resolver(
        Arc::new(FixedServerCert(bad_ck)),
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    let client_tls = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    assert!(run_memory_handshake(client_tls.config, server_tls.config).is_err());
    assert_eq!(
        client_tls.verifier.last_failure(),
        Some(PeerAuthFailure::FailedProof(VerifyError::SchemeMismatch {
            expected: shaman_identity::TlsSignatureScheme::MlDsa87,
            actual: 0x0905,
        }))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn pq_tls_threads_origin_deadline_keeps_unrelated_io_responsive_and_recovers() {
    use std::{
        sync::{Mutex as StdMutex, mpsc},
        time::Duration,
    };

    use shaman_identity::{
        AttemptGuard, CanonicalIdentity, HardwareSigningJob, JobFailure, MAX_WAITING_SIGNATURES,
        ScheduledSigner, SignContext, Signer, SigningSchedulerConfig, SoftwareMlDsa87Signer,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    use super::tls::{pq_tls_accept_with_context, pq_tls_connect_with_context};

    type GateSlot = Arc<StdMutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>;

    struct GatedJob {
        inner: SoftwareMlDsa87Signer,
        gate: GateSlot,
    }

    impl HardwareSigningJob for GatedJob {
        fn sign_attempt(
            &mut self,
            message: &[u8],
            guard: &AttemptGuard,
        ) -> Result<Vec<u8>, JobFailure> {
            guard.check()?;
            if let Some((entered, release)) = self.gate.lock().unwrap().take() {
                let _ = entered.send(());
                let _ = release.recv();
            }
            self.inner.sign(message).map_err(JobFailure::from)
        }

        fn reopen(&mut self) -> Result<(), JobFailure> {
            Ok(())
        }
    }

    let sw = SoftwareMlDsa87Signer::from_seed(&[0x55; 32]);
    let hw_identity = CanonicalIdentity::hardware_ml_dsa_87(sw.public_key_bytes());
    let gate = Arc::new(StdMutex::new(None));
    let gate_clone = Arc::clone(&gate);
    let server_signer = IdentitySigner::new(
        ScheduledSigner::spawn_hardware(
            move || {
                Ok((
                    hw_identity,
                    GatedJob {
                        inner: sw,
                        gate: gate_clone,
                    },
                ))
            },
            SigningSchedulerConfig::default()
                .with_sign_timeout(Duration::from_secs(5))
                .with_shutdown_timeout(Duration::from_millis(200)),
        )
        .unwrap(),
    );
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x66; 32]);

    let server_tls = pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let client_tls = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(server_tls.config);
    let connector = TlsConnector::from(client_tls.config);

    // 1. Block the single hardware signing thread inside a real rustls ServerConnection handshake
    //    with a tight enclosing deadline (80ms < 5s) on a `current_thread` Tokio runtime.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *gate.lock().unwrap() = Some((entered_tx, release_rx));

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let acc1 = acceptor.clone();
    let accept_task = tokio::spawn(async move {
        pq_tls_accept_with_context(
            &acc1,
            server_io,
            SignContext::inbound().with_budget(Duration::from_millis(80)),
        )
        .await
    });
    let conn1 = connector.clone();
    let connect_task = tokio::spawn(async move {
        let name = rustls::pki_types::ServerName::try_from(SERVING_IDENTITY_NAME).unwrap();
        pq_tls_connect_with_context(&conn1, name, client_io, SignContext::local()).await
    });

    // Wait until the hardware signing thread is blocked inside rustls::sign::Signer::sign.
    tokio::task::spawn_blocking(move || entered_rx.recv().unwrap())
        .await
        .unwrap();

    // 2. Prove unrelated async I/O on the SAME `current_thread` runtime stays completely responsive!
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();
    let echo_server = tokio::spawn(async move {
        let (mut sock, _) = echo_listener.accept().await.unwrap();
        let mut buf = [0u8; 5];
        sock.read_exact(&mut buf).await.unwrap();
        sock.write_all(&buf).await.unwrap();
    });
    let mut echo_client = TcpStream::connect(echo_addr).await.unwrap();
    echo_client.write_all(b"hello").await.unwrap();
    let mut reply = [0u8; 5];
    tokio::time::timeout(
        Duration::from_millis(500),
        echo_client.read_exact(&mut reply),
    )
    .await
    .expect("unrelated I/O must not stall while hardware signer is blocked")
    .unwrap();
    assert_eq!(&reply, b"hello");
    echo_server.await.unwrap();

    // 3. The 80ms enclosing deadline expires independently of the blocked native call.
    let accept_res = tokio::time::timeout(Duration::from_secs(2), accept_task)
        .await
        .expect("enclosing deadline must bound synchronous rustls wait independently")
        .unwrap();
    assert!(accept_res.is_err());
    let _ = connect_task.await;

    // Confirm NO replacement worker was spawned.
    let mid_metrics = server_signer.signing_metrics().unwrap();
    assert_eq!(mid_metrics.spawned_workers, 1);
    assert_eq!(mid_metrics.inbound.timed_out, 1);

    // 4. Fill all 16 waiting slots with inbound work while the native call is still blocked,
    //    then confirm a local client TLS dial reclaims a reserved slot and succeeds on recovery!
    let mut queued_inbound = Vec::new();
    for i in 0..MAX_WAITING_SIGNATURES {
        queued_inbound.push(
            server_signer
                .submit_with_context(format!("burst-{i}").into_bytes(), &SignContext::inbound())
                .unwrap(),
        );
    }
    assert!(
        server_signer
            .submit_with_context(b"burst-overflow".to_vec(), &SignContext::inbound())
            .is_err()
    );

    // Drop one queued inbound request -> capacity freed immediately -> refill to 16.
    drop(queued_inbound.pop());
    assert_eq!(
        server_signer.signing_metrics().unwrap().waiting_inbound,
        MAX_WAITING_SIGNATURES - 1
    );
    queued_inbound.push(
        server_signer
            .submit_with_context(b"burst-refill".to_vec(), &SignContext::inbound())
            .unwrap(),
    );

    // Start a local client TLS dial using `server_signer` as the client identity against a peer
    // server -> reclaims newest inbound borrower and completes once the stuck call unblocks!
    let peer_server_tls = pq_server_config(
        &client_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let local_client_tls = pq_client_config(
        client_signer.fingerprint(),
        &server_signer,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .unwrap();
    let (local_c_io, local_s_io) = tokio::io::duplex(64 * 1024);
    let peer_acceptor = TlsAcceptor::from(peer_server_tls.config);
    let local_connector = TlsConnector::from(local_client_tls.config);

    let peer_task = tokio::spawn(async move {
        pq_tls_accept_with_context(&peer_acceptor, local_s_io, SignContext::inbound()).await
    });
    let local_task = tokio::spawn(async move {
        let name = rustls::pki_types::ServerName::try_from(SERVING_IDENTITY_NAME).unwrap();
        pq_tls_connect_with_context(&local_connector, name, local_c_io, SignContext::local()).await
    });

    // Wait until the local TLS client has entered the queue and reclaimed a borrowed inbound slot.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if server_signer
            .signing_metrics()
            .unwrap()
            .inbound
            .evicted_for_local
            >= 1
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "local TLS dial should reclaim a borrowed inbound waiting slot"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Release the stuck native call -> late result discarded -> local dial & remaining jobs recover!
    release_tx.send(()).unwrap();
    peer_task.await.unwrap().unwrap();
    local_task.await.unwrap().unwrap();
    // Drain the surviving 15 queued inbound jobs (the 16th was evicted for local).
    let evicted = queued_inbound.pop().unwrap();
    assert!(evicted.wait().unwrap_err().is_transient());
    for h in queued_inbound {
        h.await.unwrap();
    }

    let final_metrics = server_signer.signing_metrics().unwrap();
    assert_eq!(final_metrics.spawned_workers, 1);
    assert_eq!(final_metrics.late_results_discarded, 1);
    assert_eq!(final_metrics.inbound.evicted_for_local, 1);
    assert_eq!(final_metrics.local.succeeded, 1);
    assert_eq!(final_metrics.inbound.succeeded, 15);
}

#[tokio::test(flavor = "current_thread")]
async fn pq_tls_handshake_wakes_on_deadline_and_cancel_against_silent_peer_without_outer_timeout() {
    use std::time::Duration;

    use shaman_identity::{SignCancelToken, SignContext};
    use tokio_rustls::TlsAcceptor;

    use super::tls::pq_tls_accept_with_context;

    let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x71; 32]);
    let server_tls = pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(server_tls.config);

    // 1. Silent peer (never sends ClientHello) + enclosing deadline of 80ms:
    //    `pq_tls_accept_with_context` MUST wake on its own deadline timer without
    //    any outer `tokio::time::timeout`.
    let (_silent_client_a, server_io_a) = tokio::io::duplex(4096);
    let started_deadline = std::time::Instant::now();
    let err_deadline = pq_tls_accept_with_context(
        &acceptor,
        server_io_a,
        SignContext::inbound().with_budget(Duration::from_millis(80)),
    )
    .await
    .expect_err("silent peer must time out at enclosing_deadline");
    assert_eq!(err_deadline.kind(), std::io::ErrorKind::TimedOut);
    assert!(
        started_deadline.elapsed() < Duration::from_secs(2),
        "deadline wakeup took {:?}",
        started_deadline.elapsed()
    );

    // 2. Silent peer + external SignCancelToken cancellation after 30ms:
    //    `pq_tls_accept_with_context` MUST wake immediately when cancelled while
    //    parked on socket I/O.
    let (_silent_client_b, server_io_b) = tokio::io::duplex(4096);
    let cancel = SignCancelToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_trigger.cancel();
    });
    let started_cancel = std::time::Instant::now();
    let err_cancel = pq_tls_accept_with_context(
        &acceptor,
        server_io_b,
        SignContext::inbound().with_cancel(cancel),
    )
    .await
    .expect_err("silent peer must wake immediately when SignCancelToken cancels");
    assert_eq!(err_cancel.kind(), std::io::ErrorKind::Interrupted);
    assert!(
        started_cancel.elapsed() < Duration::from_secs(2),
        "cancel wakeup took {:?}",
        started_cancel.elapsed()
    );
}
