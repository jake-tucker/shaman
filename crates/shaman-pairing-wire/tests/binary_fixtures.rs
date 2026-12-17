//! Binary compatibility fixtures for the non-JSON parts of the post-quantum
//! Pairing wire introduced at `PROTOCOL_FLOOR = 147` (ADR-0117, Spec #1130):
//!
//! 1. Canonical post-quantum identities (ML-DSA-87, ML-DSA-65, and RFC 10073
//!    composite ML-DSA-65 + ECDSA-P256-SHA512) and BLAKE3-256 fingerprints.
//! 2. RFC 9925 unsigned X.509 leaves, including the `0x0906`, `0x0905`, and
//!    `0xFE45` TLS 1.3 signature schemes and enrolment token CN encoding.
//! 3. Binary `shaman-v2-` Invites (Base32 text and raw binary framing).
//! 4. Experimental `shaman-interactive/1` binary wire frames and ALPN suite.
//!
//! Every fixture asserts exact pinned golden bytes, fingerprints, and strings
//! (not round-trip identity alone) so any accidental wire-format drift fails
//! CI immediately.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use shaman_identity::{
    CanonicalIdentity, ML_DSA_65_PUBLIC_KEY_LEN, ML_DSA_87_PUBLIC_KEY_LEN, P256PublicKey,
    TlsSignatureScheme,
};
use shaman_pairing::{
    DirectAddressPolicy, DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts,
    HostnameProvenance, IpProvenance, StagedDirectWay, StagedWay,
    discovery::{DISCOVERY_INSTANCE_LEN, DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
    format_discovery_txt_records,
    invite_v2::{
        IdentityPin, InviteToken, InviteV2, StagedInviteV2, decode_invite_v2_binary,
        decode_staged_invite_v2_binary, encode_invite_v2, encode_invite_v2_binary,
        encode_live_invite_v2_with_policy, encode_staged_invite_v2_binary_with_policy,
        parse_invite_v2,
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

fn hex_decode(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0, "even hex length");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct GoldenIdentityVector<'a> {
    name: &'a str,
    identity: &'a CanonicalIdentity,
    total_len: usize,
    prefix: [u8; 2],
    spki_header_hex: &'a str,
    fingerprint_hex: &'a str,
    server_header_hex: &'a str,
    client_header_hex: &'a str,
    enroll_header_hex: &'a str,
    leaf_trailer_hex: &'a str,
}

#[test]
fn canonical_pq_identities_and_unsigned_leaves_match_golden_vectors() {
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

    let vectors = [
        GoldenIdentityVector {
            name: "software-ml-dsa-87",
            identity: &software_87,
            total_len: 2616,
            prefix: [0x01, 0x03],
            spki_header_hex: "30820a32300b060960864801650304031303820a2100",
            fingerprint_hex: "262947ec721380e10b94cdb9de70709cd2868487a928285d203a87b009db43ba",
            server_header_hex: "30820ad830820ac5a003020102020101300a06082b0601050507062430183116301406035504030c0d7368616d616e2d7365727665723020170d3235303130313030303030305a180f39393939313233313233353935395a30183116301406035504030c0d7368616d616e2d736572766572",
            client_header_hex: "30820ab830820aa5a003020102020101300a06082b060105050706243010310e300c06082b060105050719010c003020170d3235303130313030303030305a180f39393939313233313233353935395a3000",
            enroll_header_hex: "30820afc30820ae9a003020102020101300a06082b060105050706243010310e300c06082b060105050719010c003020170d3235303130313030303030305a180f39393939313233313233353935395a30443142304006035504030c397368616d616e2d696e766974652d516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b49",
            leaf_trailer_hex: "a3233021301f06146982f78ce29debbf82be939e919fde8cac84cb7e0101ff040404020103300a06082b06010505070624030100",
        },
        GoldenIdentityVector {
            name: "hardware-ml-dsa-87",
            identity: &hardware_87,
            total_len: 2616,
            prefix: [0x01, 0x01],
            spki_header_hex: "30820a32300b060960864801650304031303820a2100",
            fingerprint_hex: "df47e818c6acc33198b37959df030416a75192e8447b2a33dcc2857fcd81cbc0",
            server_header_hex: "30820ad830820ac5a003020102020101300a06082b0601050507062430183116301406035504030c0d7368616d616e2d7365727665723020170d3235303130313030303030305a180f39393939313233313233353935395a30183116301406035504030c0d7368616d616e2d736572766572",
            client_header_hex: "30820ab830820aa5a003020102020101300a06082b060105050706243010310e300c06082b060105050719010c003020170d3235303130313030303030305a180f39393939313233313233353935395a3000",
            enroll_header_hex: "30820afc30820ae9a003020102020101300a06082b060105050706243010310e300c06082b060105050719010c003020170d3235303130313030303030305a180f39393939313233313233353935395a30443142304006035504030c397368616d616e2d696e766974652d516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b49",
            leaf_trailer_hex: "a3233021301f06146982f78ce29debbf82be939e919fde8cac84cb7e0101ff040404020101300a06082b06010505070624030100",
        },
        GoldenIdentityVector {
            name: "hardware-ml-dsa-65",
            identity: &hardware_65,
            total_len: 1976,
            prefix: [0x01, 0x01],
            spki_header_hex: "308207b2300b0609608648016503040312038207a100",
            fingerprint_hex: "ed52fb6a8089c789ff6403571f90cba9598c7eccf7d1b9b6cbe91d66c6f465c0",
            server_header_hex: "3082085830820845a003020102020101300a06082b0601050507062430183116301406035504030c0d7368616d616e2d7365727665723020170d3235303130313030303030305a180f39393939313233313233353935395a30183116301406035504030c0d7368616d616e2d736572766572",
            client_header_hex: "3082083830820825a003020102020101300a06082b060105050706243010310e300c06082b060105050719010c003020170d3235303130313030303030305a180f39393939313233313233353935395a3000",
            enroll_header_hex: "3082087c30820869a003020102020101300a06082b060105050706243010310e300c06082b060105050719010c003020170d3235303130313030303030305a180f39393939313233313233353935395a30443142304006035504030c397368616d616e2d696e766974652d516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b49",
            leaf_trailer_hex: "a3233021301f06146982f78ce29debbf82be939e919fde8cac84cb7e0101ff040404020101300a06082b06010505070624030100",
        },
        GoldenIdentityVector {
            name: "hybrid-ml-dsa-65-ecdsa-p256-sha512",
            identity: &hybrid,
            total_len: 2040,
            prefix: [0x01, 0x02],
            spki_header_hex: "308207f2300a06082b0601050507062d038207e200",
            fingerprint_hex: "5fb159d89c48c090b6cb138f056c3fa6f0b0d3370fe1762ce458a9883288fc23",
            server_header_hex: "3082089830820885a003020102020101300a06082b0601050507062430183116301406035504030c0d7368616d616e2d7365727665723020170d3235303130313030303030305a180f39393939313233313233353935395a30183116301406035504030c0d7368616d616e2d736572766572",
            client_header_hex: "3082087830820865a003020102020101300a06082b060105050706243010310e300c06082b060105050719010c003020170d3235303130313030303030305a180f39393939313233313233353935395a3000",
            enroll_header_hex: "308208bc308208a9a003020102020101300a06082b060105050706243010310e300c06082b060105050719010c003020170d3235303130313030303030305a180f39393939313233313233353935395a30443142304006035504030c397368616d616e2d696e766974652d516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b4a43516b49",
            leaf_trailer_hex: "a3233021301f06146982f78ce29debbf82be939e919fde8cac84cb7e0101ff040404020102300a06082b06010505070624030100",
        },
    ];

    let token = InviteToken::from_bytes([0x42_u8; 32]);
    for v in vectors {
        let name = v.name;
        assert_eq!(v.identity.as_bytes().len(), v.total_len, "{name} len");
        assert_eq!(&v.identity.as_bytes()[..2], &v.prefix, "{name} prefix");
        let spki_hdr = hex_decode(v.spki_header_hex);
        assert_eq!(
            &v.identity.spki_der()[..spki_hdr.len()],
            spki_hdr.as_slice(),
            "{name} SPKI header"
        );
        assert_eq!(
            v.identity.fingerprint().to_hex(),
            v.fingerprint_hex,
            "{name} fingerprint"
        );

        let trailer = hex_decode(v.leaf_trailer_hex);
        let assemble_golden = |hdr_hex: &str| {
            let mut der = hex_decode(hdr_hex);
            der.extend_from_slice(v.identity.spki_der());
            der.extend_from_slice(&trailer);
            der
        };

        let golden_server = assemble_golden(v.server_header_hex);
        let server_leaf = build_server_leaf(v.identity);
        assert_eq!(
            server_leaf.as_ref(),
            golden_server.as_slice(),
            "{name} server leaf DER"
        );
        let parsed_server =
            parse_unsigned_leaf(&server_leaf, &[], LeafRole::Server).expect("parse server leaf");
        assert_eq!(parsed_server.identity, *v.identity);
        assert_eq!(parsed_server.enrollment_token, None);

        let golden_client = assemble_golden(v.client_header_hex);
        let client_leaf = build_client_leaf(v.identity, None);
        assert_eq!(
            client_leaf.as_ref(),
            golden_client.as_slice(),
            "{name} client leaf DER"
        );
        let parsed_client =
            parse_unsigned_leaf(&client_leaf, &[], LeafRole::Client).expect("parse client leaf");
        assert_eq!(parsed_client.identity, *v.identity);
        assert_eq!(parsed_client.enrollment_token, None);

        let golden_enroll = assemble_golden(v.enroll_header_hex);
        let enroll_leaf = build_client_leaf(v.identity, Some(&token));
        assert_eq!(
            enroll_leaf.as_ref(),
            golden_enroll.as_slice(),
            "{name} enroll leaf DER"
        );
        let parsed_enroll =
            parse_unsigned_leaf(&enroll_leaf, &[], LeafRole::Client).expect("parse enroll leaf");
        assert_eq!(parsed_enroll.identity, *v.identity);
        assert_eq!(parsed_enroll.enrollment_token.as_ref(), Some(&token));
    }
}

#[test]
fn invite_v2_binary_and_text_match_golden_vectors() {
    const GOLDEN_INVITE_BINARY_HEX: &str = "1111111111111111111111111111111111111111111111111111111111111111\
         2222222222222222222222222222222222222222222222222222222222222222\
         0c666978747572652d686f7374\
         0106c000020a20fb\
         031172656c61792e6578616d706c652e636f6d";
    const GOLDEN_INVITE_TEXT: &str = "shaman-v2-CEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEISEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIQMMZUXQ5DVOJSS22DPON2ACBWAAABAUIH3AMIXEZLMMF4S4ZLYMFWXA3DFFZRW63I";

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
    assert_eq!(hex_encode(&binary), GOLDEN_INVITE_BINARY_HEX);
    assert_eq!(
        decode_invite_v2_binary(&hex_decode(GOLDEN_INVITE_BINARY_HEX))
            .expect("decode golden binary invite"),
        invite
    );

    let text = encode_invite_v2(&invite).expect("encode text invite");
    assert_eq!(text.0, GOLDEN_INVITE_TEXT);
    assert_eq!(
        parse_invite_v2(GOLDEN_INVITE_TEXT).expect("decode golden text invite"),
        invite
    );
}

#[test]
fn interactive_pairing_v1_frames_match_golden_vectors() {
    assert_eq!(INTERACTIVE_ALPN, b"shaman-interactive/1");
    assert_eq!(SUITE_ID, "shaman-interactive/1");

    let mut golden_commitment = Vec::with_capacity(FRAME_COMMITMENT_LEN);
    golden_commitment.push(FRAME_COMMITMENT);
    golden_commitment.extend_from_slice(&[0xBB_u8; COMMITMENT_LEN]);
    let commitment = encode_commitment_frame(&[0xBB_u8; COMMITMENT_LEN]);
    assert_eq!(commitment.as_slice(), golden_commitment.as_slice());
    assert_eq!(
        decode_commitment_frame(&golden_commitment).expect("decode golden commitment"),
        [0xBB_u8; COMMITMENT_LEN]
    );

    let mut golden_response = Vec::with_capacity(FRAME_RESPONSE_LEN);
    golden_response.push(FRAME_RESPONSE);
    golden_response.extend_from_slice(&[0xCC_u8; SHARE_LEN]);
    let response = encode_response_frame(&[0xCC_u8; SHARE_LEN]);
    assert_eq!(response.as_bytes(), golden_response.as_slice());
    assert_eq!(
        decode_response_frame(&golden_response)
            .expect("decode golden response")
            .as_bytes(),
        &[0xCC_u8; SHARE_LEN]
    );

    let mut golden_opening = Vec::with_capacity(FRAME_OPENING_LEN);
    golden_opening.push(FRAME_OPENING);
    golden_opening.extend_from_slice(&[0xAA_u8; SHARE_LEN]);
    golden_opening.extend_from_slice(&[0xDD_u8; SALT_LEN]);
    let opening = encode_opening_frame(&[0xAA_u8; SHARE_LEN], &[0xDD_u8; SALT_LEN]);
    assert_eq!(opening.as_bytes(), golden_opening.as_slice());
    let (share, salt) = decode_opening_frame(&golden_opening).expect("decode golden opening");
    assert_eq!(share.as_bytes(), &[0xAA_u8; SHARE_LEN]);
    assert_eq!(salt.as_bytes(), &[0xDD_u8; SALT_LEN]);

    const GOLDEN_DELIVERED_INVITE: &str = "shaman-v2-GMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZUIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRAHMRSXG23UN5YAGELSMVWGC6JOMV4GC3LQNRSS4Y3PNU";
    let invite = InviteV2 {
        serving_pin: IdentityPin::from_bytes([0x33_u8; 32]),
        token: InviteToken::from_bytes([0x44_u8; 32]),
        hostname: "desktop".to_owned(),
        ways: vec![Way::Relay("https://relay.example.com".to_owned())],
    };
    let invite_text = encode_invite_v2(&invite).expect("encode invite");
    assert_eq!(invite_text.0, GOLDEN_DELIVERED_INVITE);

    let mut golden_invite_frame = Vec::with_capacity(5 + GOLDEN_DELIVERED_INVITE.len());
    golden_invite_frame.push(FRAME_INVITE);
    golden_invite_frame.extend_from_slice(&(GOLDEN_DELIVERED_INVITE.len() as u32).to_be_bytes());
    golden_invite_frame.extend_from_slice(GOLDEN_DELIVERED_INVITE.as_bytes());
    let invite_frame = encode_invite_frame(&invite_text.0).expect("encode invite frame");
    assert_eq!(invite_frame.as_slice(), golden_invite_frame.as_slice());
    let decoded_invite =
        decode_invite_frame(&golden_invite_frame).expect("decode golden invite frame");
    assert_eq!(decoded_invite.as_str(), GOLDEN_DELIVERED_INVITE);
}

#[test]
fn phase1_invite_v2_tcp_and_dual_port_binary_vectors() {
    let pin = IdentityPin::from_bytes([0x11_u8; 32]);
    let token = InviteToken::from_bytes([0x22_u8; 32]);
    let tcp_port = std::num::NonZeroU16::new(8443).unwrap();
    let udp_port = std::num::NonZeroU16::new(8444).unwrap();
    let policy = DirectAddressPolicy::STANDARD;

    // 1. Live Phase 1 writer emits ONLY TCP forms (types 1, 2, 6, 7, 8, 9) and
    //    matches exact pinned binary bytes.
    let tcp_only = StagedInviteV2 {
        serving_pin: pin,
        token: token.clone(),
        hostname: "fixture-host".to_owned(),
        ways: vec![
            StagedWay::Direct(StagedDirectWay::Ip(
                DirectIpEndpoint::new(
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), 8443),
                    None,
                    IpProvenance::Automatic,
                    policy,
                )
                .unwrap(),
            )),
            StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                host: DirectHostname::parse("workstation.example.com").unwrap(),
                ports: DirectPorts::tcp_only(tcp_port),
                provenance: HostnameProvenance::Persistent,
                follows_listener: false,
            })),
            StagedWay::Direct(StagedDirectWay::Ip(
                DirectIpEndpoint::new(
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 20)), 9443),
                    None,
                    IpProvenance::Manual,
                    policy,
                )
                .unwrap(),
            )),
            StagedWay::Direct(StagedDirectWay::Ip(
                DirectIpEndpoint::new(
                    SocketAddr::new(
                        IpAddr::V6("2001:db8::20".parse::<Ipv6Addr>().unwrap()),
                        9443,
                    ),
                    None,
                    IpProvenance::Manual,
                    policy,
                )
                .unwrap(),
            )),
            StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                host: DirectHostname::parse("edge.example.com").unwrap(),
                ports: DirectPorts::tcp_only(tcp_port),
                provenance: HostnameProvenance::InviteOnly,
                follows_listener: false,
            })),
        ],
    };

    const GOLDEN_PHASE1_TCP_HEX: &str = "\
        1111111111111111111111111111111111111111111111111111111111111111\
        2222222222222222222222222222222222222222222222222222222222222222\
        0c666978747572652d686f7374\
        0106c000020a20fb\
        0619776f726b73746174696f6e2e6578616d706c652e636f6d20fb\
        0706c633641424e3\
        081220010db800000000000000000000002024e3\
        0912656467652e6578616d706c652e636f6d20fb";

    let encoded_bin = encode_staged_invite_v2_binary_with_policy(&tcp_only, policy)
        .expect("encode phase1 TCP binary");
    assert_eq!(hex_encode(&encoded_bin), GOLDEN_PHASE1_TCP_HEX);
    assert!(encode_live_invite_v2_with_policy(&tcp_only, policy).is_ok());

    // 2. Dual-port inputs (types 10..=15) are REFUSED by live Phase 1 writer
    //    and ACCEPTED by Phase 1 readers using TCP.
    let dual_port = StagedInviteV2 {
        serving_pin: pin,
        token,
        hostname: "fixture-host".to_owned(),
        ways: vec![
            StagedWay::Direct(StagedDirectWay::Ip(
                DirectIpEndpoint::new(
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), 8443),
                    Some(udp_port),
                    IpProvenance::Automatic,
                    policy,
                )
                .unwrap(),
            )),
            StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                host: DirectHostname::parse("dual.example.com").unwrap(),
                ports: DirectPorts::dual(tcp_port, udp_port),
                provenance: HostnameProvenance::Persistent,
                follows_listener: false,
            })),
        ],
    };
    assert!(
        encode_live_invite_v2_with_policy(&dual_port, policy).is_err(),
        "live Phase 1 writer must never emit dual-port records (types 10..=15)"
    );
    let dual_bin = encode_staged_invite_v2_binary_with_policy(&dual_port, policy)
        .expect("encode dual-port binary fixture");
    let decoded_staged = decode_staged_invite_v2_binary(&dual_bin).expect("decode dual-port");
    assert_eq!(decoded_staged, dual_port);
    let projected = decode_invite_v2_binary(&dual_bin).expect("project dual-port to TCP Ways");
    assert_eq!(
        projected.ways,
        vec![
            Way::Direct("192.0.2.10:8443".parse().unwrap()),
            Way::Hostname {
                host: "dual.example.com".to_owned(),
                port: 8443,
            },
        ]
    );
}

#[test]
fn phase1_lan_discovery_instance_and_empty_txt_golden_vector() {
    let secret = DiscoverySecret::from_bytes([0x5A; 32]);
    let pin = IdentityPin::from_bytes([0x11; 32]);
    let nonce = DiscoveryNonce::from_bytes([0x22; 16]);
    let instance = DiscoveryInstance::for_announcement(&secret, &pin, nonce);
    let encoded = instance.encode();
    assert_eq!(encoded.len(), DISCOVERY_INSTANCE_LEN);
    assert_eq!(
        DiscoveryInstance::parse(&encoded).expect("round-trip instance"),
        instance
    );
    assert_eq!(
        instance.ephemeral_srv_target(),
        "eirceirceirceirceirceircei.local."
    );
    assert!(
        format_discovery_txt_records(None).is_empty(),
        "Phase 1 LAN discovery advertisements must emit empty TXT with no `q`"
    );
}
