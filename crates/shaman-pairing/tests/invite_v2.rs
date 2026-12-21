//! Independent frozen fixtures and exhaustive edge-case tests for the version 2
//! Invite codec (#1132, ADR-0115, ADR-0118).

use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};

use serde::Deserialize;
use shaman_pairing::{
    MAX_PEER_NAME_CHARS,
    invite_v2::{
        ENROLLMENT_CN_PREFIX, ENROLLMENT_TOKEN_BASE64URL_LEN, EXTENDED_LENGTH_MARKER,
        INVITE_V2_PREFIX, IdentityPin, InviteEncodeError, InviteErrorKind, InviteToken, InviteV2,
        MAX_HOSTNAME_BYTES, MAX_INVITE_BINARY_BYTES, MAX_INVITE_ENCODED_BYTES,
        NEWER_INVITE_VERSION_MESSAGE, NEWER_INVITE_WAYS_MESSAGE, OLD_INVITE_MESSAGE,
        WAY_TYPE_HTTPS_RELAY, WAY_TYPE_IPV4, WAY_TYPE_IPV6, WAY_TYPE_LOOPBACK_HTTP_RELAY,
        WAY_TYPE_WSL, base32_encoded_len, decode_invite_v2_binary, encode_invite_v2,
        encode_invite_v2_binary, parse_invite_v2, parse_user_invite_v2, preview_invite_v2,
    },
};
use shaman_protocol::Way;

#[derive(Deserialize)]
struct FixtureFile {
    round_trip: Vec<RoundTripVector>,
    decode_mixed_unknown: Vec<MixedUnknownVector>,
    decode_unknown_only: Vec<UnknownOnlyVector>,
}

#[derive(Deserialize)]
struct RoundTripVector {
    name: String,
    pin_hex: String,
    token_hex: String,
    enrollment_cn: String,
    hostname: String,
    binary_len: usize,
    text_len: usize,
    binary_hex: String,
    text: String,
    ways: Vec<Way>,
}

#[derive(Deserialize)]
struct MixedUnknownVector {
    name: String,
    pin_hex: String,
    token_hex: String,
    enrollment_cn: String,
    hostname: String,
    binary_len: usize,
    text_len: usize,
    binary_hex: String,
    text: String,
    expected_ways: Vec<Way>,
}

#[derive(Deserialize)]
struct UnknownOnlyVector {
    name: String,
    binary_len: usize,
    text_len: usize,
    binary_hex: String,
    text: String,
}

fn decode_hex(hex: &str) -> Vec<u8> {
    let (pairs, rem) = hex.as_bytes().as_chunks::<2>();
    assert!(rem.is_empty(), "even hex length");
    pairs
        .iter()
        .map(|pair| {
            let s = std::str::from_utf8(pair).unwrap();
            u8::from_str_radix(s, 16).unwrap()
        })
        .collect()
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn fixture_file() -> FixtureFile {
    serde_json::from_str(include_str!("fixtures/invite_v2_vectors.json"))
        .expect("parse frozen invite v2 fixtures")
}

fn sample_pin() -> IdentityPin {
    IdentityPin::from_bytes([0x42; 32])
}

fn sample_token() -> InviteToken {
    InviteToken::from_bytes([0x99; 32])
}

fn sample_invite(ways: Vec<Way>) -> InviteV2 {
    InviteV2 {
        serving_pin: sample_pin(),
        token: sample_token(),
        hostname: "office-workstation".to_owned(),
        ways,
    }
}

/// Independent Base32 encoder for test construction of malformed binary payloads
/// (such as nonminimal lengths, truncated records, or unknown way types) that
/// the production encoder refuses to produce.
fn test_base32_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in bytes {
        acc = (acc << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((acc >> bits) & 0x1F) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((acc << (5 - bits)) & 0x1F) as usize] as char);
    }
    out
}

fn wrap_raw_v2(raw: &[u8]) -> String {
    format!("{INVITE_V2_PREFIX}{}", test_base32_encode(raw))
}

fn raw_header(hostname: &str) -> Vec<u8> {
    let mut raw = Vec::new();
    raw.extend_from_slice(sample_pin().as_bytes());
    raw.extend_from_slice(sample_token().as_bytes());
    raw.push(u8::try_from(hostname.len()).unwrap());
    raw.extend_from_slice(hostname.as_bytes());
    raw
}

#[test]
fn frozen_independent_binary_and_text_fixtures_match_byte_for_byte() {
    let fixtures = fixture_file();
    assert!(
        fixtures.round_trip.len() >= 5,
        "must cover the three prototype examples plus all-five-ways and extended lengths"
    );

    for vector in &fixtures.round_trip {
        let pin = IdentityPin::from_hex(&vector.pin_hex).expect("valid fixture pin");
        let token_bytes: [u8; 32] = decode_hex(&vector.token_hex)
            .try_into()
            .expect("32-byte fixture token");
        let token = InviteToken::from_bytes(token_bytes);
        let expected_binary = decode_hex(&vector.binary_hex);
        assert_eq!(expected_binary.len(), vector.binary_len, "{}", vector.name);
        assert_eq!(vector.text.len(), vector.text_len, "{}", vector.name);

        let invite = InviteV2 {
            serving_pin: pin,
            token: token.clone(),
            hostname: vector.hostname.clone(),
            ways: vector.ways.clone(),
        };

        // Binary encode matches frozen bytes exactly.
        let encoded_binary = encode_invite_v2_binary(&invite)
            .unwrap_or_else(|err| panic!("{}: binary encode failed: {err}", vector.name));
        assert_eq!(
            encode_hex(&encoded_binary),
            vector.binary_hex,
            "{}: binary bytes mismatch",
            vector.name
        );

        // Text encode matches frozen Base32 string exactly.
        let encoded_text = encode_invite_v2(&invite)
            .unwrap_or_else(|err| panic!("{}: text encode failed: {err}", vector.name));
        assert_eq!(
            &*encoded_text, vector.text,
            "{}: encoded text mismatch",
            vector.name
        );

        // Binary, strict text, user-input text and preview all decode cleanly.
        assert_eq!(
            decode_invite_v2_binary(&expected_binary).unwrap(),
            invite,
            "{}: binary decode",
            vector.name
        );
        assert_eq!(
            parse_invite_v2(&vector.text).unwrap(),
            invite,
            "{}: strict text decode",
            vector.name
        );
        assert_eq!(
            parse_user_invite_v2(&format!("  {}\n", vector.text)).unwrap(),
            invite,
            "{}: user-input text decode",
            vector.name
        );

        let preview = preview_invite_v2(&vector.text, false).unwrap();
        assert_eq!(preview.fingerprint, vector.pin_hex, "{}", vector.name);
        assert_eq!(preview.hostname, vector.hostname, "{}", vector.name);
        assert_eq!(preview.ways, vector.ways, "{}", vector.name);
        assert!(!preview.reaches_here, "{}", vector.name);

        // Equivalent raw and CN token encodings match frozen CN vector.
        let cn = token.enrollment_common_name();
        assert_eq!(cn.as_str(), vector.enrollment_cn, "{}", vector.name);
        assert_eq!(
            InviteToken::from_enrollment_common_name(cn.as_str()).unwrap(),
            token,
            "{}: CN round-trip",
            vector.name
        );
    }

    // Confirm exact dimensions of the three prototype fixtures from commit 3ffe3428.
    let lan_relay = fixtures
        .round_trip
        .iter()
        .find(|v| v.name == "prototype_lan_and_relay")
        .unwrap();
    assert_eq!((lan_relay.binary_len, lan_relay.text_len), (110, 186));
    let lan_only = fixtures
        .round_trip
        .iter()
        .find(|v| v.name == "prototype_lan_only")
        .unwrap();
    assert_eq!((lan_only.binary_len, lan_only.text_len), (77, 134));
    let multi = fixtures
        .round_trip
        .iter()
        .find(|v| v.name == "prototype_multi_address")
        .unwrap();
    assert_eq!((multi.binary_len, multi.text_len), (146, 244));

    for vector in &fixtures.decode_mixed_unknown {
        let expected_binary = decode_hex(&vector.binary_hex);
        assert_eq!(expected_binary.len(), vector.binary_len, "{}", vector.name);
        assert_eq!(vector.text.len(), vector.text_len, "{}", vector.name);

        let pin = IdentityPin::from_hex(&vector.pin_hex).unwrap();
        let token = InviteToken::from_bytes(decode_hex(&vector.token_hex).try_into().unwrap());
        let expected = InviteV2 {
            serving_pin: pin,
            token: token.clone(),
            hostname: vector.hostname.clone(),
            ways: vector.expected_ways.clone(),
        };
        assert_eq!(decode_invite_v2_binary(&expected_binary).unwrap(), expected);
        assert_eq!(parse_invite_v2(&vector.text).unwrap(), expected);
        assert_eq!(
            token.enrollment_common_name().as_str(),
            vector.enrollment_cn
        );
    }

    for vector in &fixtures.decode_unknown_only {
        let raw = decode_hex(&vector.binary_hex);
        assert_eq!(raw.len(), vector.binary_len, "{}", vector.name);
        assert_eq!(vector.text.len(), vector.text_len, "{}", vector.name);

        for err in [
            decode_invite_v2_binary(&raw).unwrap_err(),
            parse_invite_v2(&vector.text).unwrap_err(),
            parse_user_invite_v2(&vector.text).unwrap_err(),
            preview_invite_v2(&vector.text, false).unwrap_err(),
        ] {
            assert_eq!(err.kind(), InviteErrorKind::NewerVersion, "{}", vector.name);
            assert_eq!(err.message(), NEWER_INVITE_WAYS_MESSAGE, "{}", vector.name);
        }
    }
}

#[test]
fn extended_length_boundaries_and_nonminimal_lengths() {
    let prefix = "relay.example.com/";
    for value_len in [254_usize, 255, 256, 300] {
        let rest = format!("{prefix}{}", "a".repeat(value_len - prefix.len()));
        assert_eq!(rest.len(), value_len);
        let way = Way::Relay(format!("https://{rest}"));
        let invite = sample_invite(vec![way.clone()]);
        let binary = encode_invite_v2_binary(&invite).unwrap();
        let way_offset = 32 + 32 + 1 + invite.hostname.len();
        assert_eq!(binary[way_offset], WAY_TYPE_HTTPS_RELAY);
        if value_len <= 254 {
            assert_eq!(binary[way_offset + 1], value_len as u8);
            assert_eq!(&binary[way_offset + 2..], rest.as_bytes());
        } else {
            assert_eq!(binary[way_offset + 1], EXTENDED_LENGTH_MARKER);
            assert_eq!(
                u16::from_be_bytes([binary[way_offset + 2], binary[way_offset + 3]]),
                value_len as u16
            );
            assert_eq!(&binary[way_offset + 4..], rest.as_bytes());
        }
        let encoded = encode_invite_v2(&invite).unwrap();
        assert_eq!(parse_invite_v2(&encoded).unwrap(), invite);
    }

    // Nonminimal extended length (0xFF followed by u16 < 255) must be rejected
    // for both known and unknown way types.
    for (way_type, value) in [
        (WAY_TYPE_IPV4, vec![192, 168, 1, 20, 0x1e, 0x61]),
        (WAY_TYPE_HTTPS_RELAY, b"relay.example.com".to_vec()),
        (WAY_TYPE_LOOPBACK_HTTP_RELAY, b"127.0.0.1:8080".to_vec()),
        (WAY_TYPE_WSL, 4096_u32.to_be_bytes().to_vec()),
        (
            WAY_TYPE_HTTPS_RELAY,
            format!("{prefix}{}", "x".repeat(254 - prefix.len())).into_bytes(),
        ),
        (99, vec![]),
        (99, vec![1, 2, 3]),
        (99, vec![0xAA; 254]),
    ] {
        let mut raw = raw_header("workstation");
        raw.push(way_type);
        raw.push(EXTENDED_LENGTH_MARKER);
        raw.extend_from_slice(&u16::try_from(value.len()).unwrap().to_be_bytes());
        raw.extend_from_slice(&value);
        // Add a valid known way when testing an unknown way so the refusal must
        // come from nonminimal framing rather than unknown-only ways.
        if way_type == 99 {
            raw.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0x1e, 0x61]);
        }
        let err = decode_invite_v2_binary(&raw).unwrap_err();
        assert_eq!(
            err.kind(),
            InviteErrorKind::Malformed,
            "nonminimal length {} for type {way_type} must fail as Malformed",
            value.len()
        );
        let text_err = parse_invite_v2(&wrap_raw_v2(&raw)).unwrap_err();
        assert_eq!(text_err.kind(), InviteErrorKind::Malformed);
    }
}

#[test]
fn unknown_only_mixed_and_empty_way_offers() {
    // Empty offer (zero way records) is malformed on both encode and decode.
    assert_eq!(
        encode_invite_v2(&sample_invite(vec![])),
        Err(InviteEncodeError::EmptyWays)
    );
    let empty_raw = raw_header("workstation");
    assert_eq!(
        decode_invite_v2_binary(&empty_raw).unwrap_err().kind(),
        InviteErrorKind::Malformed
    );
    assert_eq!(
        parse_invite_v2(&wrap_raw_v2(&empty_raw))
            .unwrap_err()
            .kind(),
        InviteErrorKind::Malformed
    );

    // Encoding Way::Unknown is refused.
    assert!(matches!(
        encode_invite_v2(&sample_invite(vec![Way::Unknown])),
        Err(InviteEncodeError::InvalidWay(_))
    ));

    // Unknown-only ways (including type 0 and extended length unknown) -> NewerVersion.
    let mut unk_raw = raw_header("workstation");
    unk_raw.extend_from_slice(&[0, 0]);
    unk_raw.push(42);
    unk_raw.push(EXTENDED_LENGTH_MARKER);
    unk_raw.extend_from_slice(&300_u16.to_be_bytes());
    unk_raw.extend_from_slice(&[0x77; 300]);
    let err = parse_invite_v2(&wrap_raw_v2(&unk_raw)).unwrap_err();
    assert_eq!(err.kind(), InviteErrorKind::NewerVersion);
    assert_eq!(err.message(), NEWER_INVITE_WAYS_MESSAGE);

    // Mixed unknown + malformed known way -> Malformed (not NewerVersion).
    let mut mixed_bad = raw_header("workstation");
    mixed_bad.extend_from_slice(&[16, 3, 1, 2, 3]);
    mixed_bad.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0, 0]); // port 0
    assert_eq!(
        decode_invite_v2_binary(&mixed_bad).unwrap_err().kind(),
        InviteErrorKind::Malformed
    );

    // Mixed known + truncated unknown way -> Malformed.
    let mut mixed_trunc = raw_header("workstation");
    mixed_trunc.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0x1e, 0x61]);
    mixed_trunc.extend_from_slice(&[16, 5, 1, 2, 3]); // claims 5 bytes, only 3 present
    assert_eq!(
        decode_invite_v2_binary(&mixed_trunc).unwrap_err().kind(),
        InviteErrorKind::Malformed
    );
}

#[test]
fn duplicate_ways_are_rejected_on_encode_and_decode() {
    let ipv4 = Way::Direct("192.168.1.20:7777".parse().unwrap());
    let ipv6 = Way::Direct("[2001:db8::1]:7777".parse().unwrap());
    let https = Way::Relay("https://relay.example.com".to_owned());
    let http_loopback = Way::Relay("http://127.0.0.1:8080".to_owned());
    let wsl = Way::Wsl { port: 4096 };

    for dup in [
        vec![ipv4.clone(), ipv4.clone()],
        vec![ipv6.clone(), ipv6.clone()],
        vec![https.clone(), https.clone()],
        vec![http_loopback.clone(), http_loopback.clone()],
        vec![wsl.clone(), wsl.clone()],
        vec![ipv4.clone(), https.clone(), ipv4.clone()],
    ] {
        assert_eq!(
            encode_invite_v2(&sample_invite(dup.clone())),
            Err(InviteEncodeError::DuplicateWay),
            "encode duplicate {dup:?}"
        );
    }

    // Two eligible IPv6 direct ways differing only in flowinfo encode to the
    // exact same wire record and must be rejected as duplicates on encode.
    let v6 = "2001:db8::1".parse::<Ipv6Addr>().unwrap();
    let flow_a = Way::Direct(SocketAddr::V6(SocketAddrV6::new(v6, 7777, 0, 0)));
    let flow_b = Way::Direct(SocketAddr::V6(SocketAddrV6::new(v6, 7777, 9, 0)));
    assert_eq!(
        encode_invite_v2(&sample_invite(vec![flow_a.clone(), flow_b.clone()])),
        Err(InviteEncodeError::DuplicateWay)
    );
    // A single eligible IPv6 address with flowinfo encodes cleanly and decodes with flowinfo=0, scope_id=0.
    let encoded_flow = encode_invite_v2(&sample_invite(vec![flow_b])).unwrap();
    let decoded_flow = parse_invite_v2(&encoded_flow).unwrap();
    assert_eq!(decoded_flow.ways, vec![flow_a]);

    // Mapped IPv4 normalizes to IPv4 on encode and collides with its plain IPv4 form.
    let mapped = Way::Direct("[::ffff:192.168.1.20]:7777".parse().unwrap());
    assert_eq!(
        encode_invite_v2(&sample_invite(vec![ipv4.clone(), mapped.clone()])),
        Err(InviteEncodeError::DuplicateWay)
    );
    let encoded_mapped = encode_invite_v2(&sample_invite(vec![mapped])).unwrap();
    assert_eq!(parse_invite_v2(&encoded_mapped).unwrap().ways, vec![ipv4]);

    // Interface-scoped IPv6 and ineligible direct IP classes are rejected on encode.
    for ineligible in [
        Way::Direct(SocketAddr::V6(SocketAddrV6::new(v6, 7777, 0, 1))),
        Way::Direct("[fe80::1]:7777".parse().unwrap()),
        Way::Direct("169.254.1.2:7777".parse().unwrap()),
        Way::Direct("127.0.0.1:7777".parse().unwrap()),
        Way::Direct("[::1]:7777".parse().unwrap()),
        Way::Direct("[::ffff:127.0.0.1]:7777".parse().unwrap()),
        Way::Direct("0.0.0.0:7777".parse().unwrap()),
        Way::Direct("224.0.0.1:7777".parse().unwrap()),
        Way::Direct("255.255.255.255:7777".parse().unwrap()),
    ] {
        assert!(
            matches!(
                encode_invite_v2(&sample_invite(vec![ineligible.clone()])),
                Err(InviteEncodeError::InvalidWay(_))
            ),
            "encode must reject ineligible direct way {ineligible}"
        );
    }

    // On decode, a mapped IPv4 record in WAY_TYPE_IPV6 normalizes to IPv4 and
    // collides with WAY_TYPE_IPV4 as a malformed duplicate.
    let mut raw_mapped = raw_header("workstation");
    let mapped_ip: Ipv6Addr = "::ffff:192.168.1.20".parse().unwrap();
    raw_mapped.push(WAY_TYPE_IPV6);
    raw_mapped.push(18);
    raw_mapped.extend_from_slice(&mapped_ip.octets());
    raw_mapped.extend_from_slice(&7777_u16.to_be_bytes());
    let decoded_mapped = decode_invite_v2_binary(&raw_mapped).unwrap();
    assert_eq!(
        decoded_mapped.ways,
        vec![Way::Direct("192.168.1.20:7777".parse().unwrap())]
    );
    raw_mapped.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0x1e, 0x61]);
    assert_eq!(
        decode_invite_v2_binary(&raw_mapped).unwrap_err().kind(),
        InviteErrorKind::Malformed
    );

    // An older invite containing a link-local entry alongside an eligible way
    // previews cleanly by skipping the link-local entry without discarding the
    // other way.
    let mut raw_legacy = raw_header("workstation");
    let ll: Ipv6Addr = "fe80::1".parse().unwrap();
    raw_legacy.push(WAY_TYPE_IPV6);
    raw_legacy.push(18);
    raw_legacy.extend_from_slice(&ll.octets());
    raw_legacy.extend_from_slice(&7777_u16.to_be_bytes());
    raw_legacy.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0x1e, 0x61]);
    let legacy_decoded = decode_invite_v2_binary(&raw_legacy).unwrap();
    assert_eq!(
        legacy_decoded.preview(false).ways,
        vec![Way::Direct("192.168.1.20:7777".parse().unwrap())]
    );

    // Duplicate known ways separated by an unknown way on decode -> Malformed.
    let mut raw_dup = raw_header("workstation");
    raw_dup.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0x1e, 0x61]);
    raw_dup.extend_from_slice(&[77, 2, 0xaa, 0xbb]);
    raw_dup.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0x1e, 0x61]);
    assert_eq!(
        decode_invite_v2_binary(&raw_dup).unwrap_err().kind(),
        InviteErrorKind::Malformed
    );
}

#[test]
fn truncation_at_every_byte_boundary_is_rejected() {
    let prefix = "relay.example.com/";
    let long_relay = format!("https://{prefix}{}", "q".repeat(260 - prefix.len()));
    let invite = sample_invite(vec![
        Way::Direct("192.168.1.20:7777".parse().unwrap()),
        Way::Direct("[2001:db8::1]:8443".parse().unwrap()),
        Way::Relay(long_relay),
        Way::Relay("http://127.0.0.1:8080".to_owned()),
        Way::Wsl { port: 4096 },
    ]);
    let full = encode_invite_v2_binary(&invite).unwrap();
    assert_eq!(decode_invite_v2_binary(&full).unwrap(), invite);

    // Every single strict prefix of the payload must either be malformed or —
    // ONLY at exact record boundaries after at least one complete way — decode
    // to a strict prefix of ways. Check all mid-header and mid-record cuts!
    let way_starts = {
        let mut starts = Vec::new();
        let mut pos = 32 + 32 + 1 + invite.hostname.len();
        while pos < full.len() {
            starts.push(pos);
            let len_tag = full[pos + 1];
            let (hdr, val_len) = if len_tag < EXTENDED_LENGTH_MARKER {
                (2, usize::from(len_tag))
            } else {
                (
                    4,
                    usize::from(u16::from_be_bytes([full[pos + 2], full[pos + 3]])),
                )
            };
            pos += hdr + val_len;
        }
        starts
    };

    for cut in 0..full.len() {
        let slice = &full[..cut];
        let is_valid_prefix_boundary = way_starts.iter().skip(1).any(|&boundary| boundary == cut);
        if is_valid_prefix_boundary {
            assert!(
                decode_invite_v2_binary(slice).is_ok(),
                "exact record boundary {cut} should decode the preceding ways"
            );
        } else {
            let err = decode_invite_v2_binary(slice).unwrap_err();
            assert_eq!(
                err.kind(),
                InviteErrorKind::Malformed,
                "truncated payload at byte {cut} must fail as Malformed"
            );
            let text_err = parse_invite_v2(&wrap_raw_v2(slice)).unwrap_err();
            assert_eq!(text_err.kind(), InviteErrorKind::Malformed);
        }
    }

    // Trailing incomplete byte after a complete invite is rejected.
    let mut with_trailing = full.clone();
    with_trailing.push(WAY_TYPE_IPV4);
    assert_eq!(
        decode_invite_v2_binary(&with_trailing).unwrap_err().kind(),
        InviteErrorKind::Malformed
    );
}

#[test]
fn base32_trailing_bits_padding_case_and_whitespace_rules() {
    // Build invites of 5 consecutive binary lengths so every Base32 remainder
    // length (0, 2, 4, 5, 7) is exercised with real invites.
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut covered_remainders = [false; 8];
    for host_len in 1..=5 {
        let invite = InviteV2 {
            serving_pin: sample_pin(),
            token: sample_token(),
            hostname: "h".repeat(host_len),
            ways: vec![Way::Direct("192.168.1.20:7777".parse().unwrap())],
        };
        let encoded = encode_invite_v2(&invite).unwrap();
        let b32 = encoded.strip_prefix(INVITE_V2_PREFIX).unwrap();
        let rem = b32.len() % 8;
        covered_remainders[rem] = true;

        let trailing_mask: u8 = match rem {
            0 => 0,
            2 => 0b00011,
            4 => 0b01111,
            5 => 0b00001,
            7 => 0b00111,
            other => panic!("unexpected Base32 remainder {other}"),
        };
        if trailing_mask != 0 {
            let last_char = *b32.as_bytes().last().unwrap();
            let last_val = ALPHABET.iter().position(|&c| c == last_char).unwrap() as u8;
            for bad_bits in 1..=trailing_mask {
                let mut mutated = encoded.0.clone().into_bytes();
                *mutated.last_mut().unwrap() = ALPHABET[(last_val | bad_bits) as usize];
                let mutated = String::from_utf8(mutated).unwrap();
                assert_eq!(
                    parse_invite_v2(&mutated).unwrap_err().kind(),
                    InviteErrorKind::Malformed,
                    "noncanonical trailing bits {bad_bits:#b} on rem={rem}"
                );
                assert_eq!(
                    parse_user_invite_v2(&mutated).unwrap_err().kind(),
                    InviteErrorKind::Malformed
                );
            }
        }
    }
    assert!(covered_remainders[0]);
    assert!(covered_remainders[2]);
    assert!(covered_remainders[4]);
    assert!(covered_remainders[5]);
    assert!(covered_remainders[7]);

    let valid = encode_invite_v2(&sample_invite(vec![Way::Direct(
        "192.168.1.20:7777".parse().unwrap(),
    )]))
    .unwrap();

    // Lowercase Base32, uppercase prefix, padding `=`, and internal whitespace are rejected.
    let lower_payload = format!(
        "{INVITE_V2_PREFIX}{}",
        valid.strip_prefix(INVITE_V2_PREFIX).unwrap().to_lowercase()
    );
    let upper_prefix = format!(
        "SHAMAN-V2-{}",
        valid.strip_prefix(INVITE_V2_PREFIX).unwrap()
    );
    let padded = format!("{}====", valid.0);
    let mut internal_space = valid.0.clone();
    internal_space.insert(20, ' ');
    let mut internal_newline = valid.0.clone();
    internal_newline.insert(20, '\n');

    for bad in [
        lower_payload,
        upper_prefix,
        padded,
        internal_space,
        internal_newline,
        INVITE_V2_PREFIX.to_owned(),
    ] {
        assert_eq!(
            parse_invite_v2(&bad).unwrap_err().kind(),
            InviteErrorKind::Malformed,
            "strict decode {bad:?}"
        );
        assert_eq!(
            parse_user_invite_v2(&bad).unwrap_err().kind(),
            InviteErrorKind::Malformed,
            "user decode {bad:?}"
        );
    }

    // Surrounding whitespace is accepted ONLY on user input / preview, never strict decode.
    for wrapped in [
        format!(" {}", valid.0),
        format!("{}\n", valid.0),
        format!("\r\n\t  {}  \t\r\n", valid.0),
        format!("\u{00a0}{}\u{2003}", valid.0),
    ] {
        assert_eq!(
            parse_invite_v2(&wrapped).unwrap_err().kind(),
            InviteErrorKind::Malformed,
            "strict decode must reject surrounding whitespace: {wrapped:?}"
        );
        assert!(
            parse_user_invite_v2(&wrapped).is_ok(),
            "user decode must accept surrounding whitespace: {wrapped:?}"
        );
        assert!(
            preview_invite_v2(&wrapped, false).is_ok(),
            "preview must accept surrounding whitespace: {wrapped:?}"
        );
    }
}

#[test]
fn bad_ports_malformed_way_lengths_and_loopback_http_rules() {
    // Bad ports rejected on encode.
    for bad_way in [
        Way::Direct("192.168.1.20:0".parse().unwrap()),
        Way::Direct("[2001:db8::1]:0".parse().unwrap()),
        Way::Wsl { port: 0 },
        Way::Relay("https://relay.example.com:0".to_owned()),
        Way::Relay("https://relay.example.com:0/path".to_owned()),
        Way::Relay("https://[2001:db8::1]:0".to_owned()),
        Way::Relay("http://127.0.0.1:0".to_owned()),
        Way::Relay("http://127.0.0.1:0/path".to_owned()),
        Way::Relay("http://[::1]:0".to_owned()),
        Way::Relay("http://localhost:0".to_owned()),
        // Non-canonical default ports and malformed port syntax.
        Way::Relay("https://relay.example.com:443".to_owned()),
        Way::Relay("https://relay.example.com:08443".to_owned()),
        Way::Relay("https://relay.example.com:".to_owned()),
        Way::Relay("https://relay.example.com:65536".to_owned()),
        Way::Relay("http://127.0.0.1:80".to_owned()),
        Way::Relay("http://localhost:80".to_owned()),
    ] {
        assert!(
            matches!(
                encode_invite_v2(&sample_invite(vec![bad_way.clone()])),
                Err(InviteEncodeError::InvalidWay(_))
            ),
            "encode must reject {bad_way:?}"
        );
    }

    // Bad ports and wrong record lengths rejected on decode.
    let bad_records: &[(&str, &[u8])] = &[
        ("ipv4 port 0", &[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0, 0]),
        ("ipv4 too short", &[WAY_TYPE_IPV4, 5, 192, 168, 1, 20, 1]),
        (
            "ipv4 too long",
            &[WAY_TYPE_IPV4, 7, 192, 168, 1, 20, 0x1e, 0x61, 0],
        ),
        (
            "ipv6 port 0",
            &[
                WAY_TYPE_IPV6,
                18,
                0x20,
                0x01,
                0x0d,
                0xb8,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                1,
                0,
                0,
            ],
        ),
        (
            "ipv6 too short",
            &[
                WAY_TYPE_IPV6,
                17,
                0x20,
                0x01,
                0x0d,
                0xb8,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                1,
                1,
            ],
        ),
        ("wsl port 0", &[WAY_TYPE_WSL, 4, 0, 0, 0, 0]),
        ("wsl too short", &[WAY_TYPE_WSL, 3, 0, 0, 1]),
        ("wsl too long", &[WAY_TYPE_WSL, 5, 0, 0, 0, 1, 0]),
        ("https empty", &[WAY_TYPE_HTTPS_RELAY, 0]),
        ("http empty", &[WAY_TYPE_LOOPBACK_HTTP_RELAY, 0]),
        ("https invalid utf8", &[WAY_TYPE_HTTPS_RELAY, 2, 0xff, 0xfe]),
        (
            "http invalid utf8",
            &[WAY_TYPE_LOOPBACK_HTTP_RELAY, 2, 0xff, 0xfe],
        ),
    ];
    for (label, record) in bad_records {
        let mut raw = raw_header("workstation");
        raw.extend_from_slice(record);
        assert_eq!(
            decode_invite_v2_binary(&raw).unwrap_err().kind(),
            InviteErrorKind::Malformed,
            "binary decode must reject {label}"
        );
    }

    // Valid loopback HTTP relays round-trip as type 4.
    for valid_loopback in [
        "http://127.0.0.1",
        "http://127.0.0.1:8080",
        "http://127.4.5.6:9000/shaman/relay",
        "http://[::1]",
        "http://[::1]:8080/relay",
        "http://localhost",
        "http://localhost:8080/dev",
    ] {
        let invite = sample_invite(vec![Way::Relay(valid_loopback.to_owned())]);
        let binary = encode_invite_v2_binary(&invite).unwrap();
        let way_offset = 32 + 32 + 1 + invite.hostname.len();
        assert_eq!(
            binary[way_offset], WAY_TYPE_LOOPBACK_HTTP_RELAY,
            "{valid_loopback}"
        );
        let text = encode_invite_v2(&invite).unwrap();
        assert_eq!(parse_invite_v2(&text).unwrap(), invite);
    }

    // Non-loopback HTTP relays are rejected on both encode and decode with a
    // clear HTTPS requirement message.
    for non_loopback in [
        "relay.example.com",
        "relay.example.com:8080/path",
        "192.168.1.20:8080",
        "10.0.0.8:8080",
        "[::ffff:127.0.0.1]:8080",
        "[::]:8080",
        "0.0.0.0:8080",
        "localhost.:8080",
        "sub.localhost:8080",
    ] {
        let full = format!("http://{non_loopback}");
        let enc_err = encode_invite_v2(&sample_invite(vec![Way::Relay(full)])).unwrap_err();
        assert!(
            enc_err
                .to_string()
                .contains("non-loopback relay addresses must use https://"),
            "encode {non_loopback}: {enc_err}"
        );

        let mut raw = raw_header("workstation");
        raw.push(WAY_TYPE_LOOPBACK_HTTP_RELAY);
        raw.push(u8::try_from(non_loopback.len()).unwrap());
        raw.extend_from_slice(non_loopback.as_bytes());
        let dec_err = decode_invite_v2_binary(&raw).unwrap_err();
        assert_eq!(dec_err.kind(), InviteErrorKind::Malformed);
        assert!(
            dec_err
                .message()
                .contains("non-loopback relay addresses must use https://"),
            "decode {non_loopback}: {}",
            dec_err.message()
        );
    }

    // Non-canonical relay spellings are rejected on both encode and decode.
    for (way_type, after_scheme, full_for_encode) in [
        (
            WAY_TYPE_HTTPS_RELAY,
            "Relay.Example.com",
            "https://Relay.Example.com",
        ),
        (
            WAY_TYPE_HTTPS_RELAY,
            "relay.example.com/",
            "https://relay.example.com/",
        ),
        (
            WAY_TYPE_HTTPS_RELAY,
            "relay.example.com:443",
            "https://relay.example.com:443",
        ),
        (
            WAY_TYPE_HTTPS_RELAY,
            "relay.example.com/a/",
            "https://relay.example.com/a/",
        ),
        (
            WAY_TYPE_HTTPS_RELAY,
            "relay.example.com?q=1",
            "https://relay.example.com?q=1",
        ),
        (
            WAY_TYPE_HTTPS_RELAY,
            "relay.example.com#frag",
            "https://relay.example.com#frag",
        ),
        (
            WAY_TYPE_HTTPS_RELAY,
            "user:pass@relay.example.com",
            "https://user:pass@relay.example.com",
        ),
        (
            WAY_TYPE_HTTPS_RELAY,
            "https://relay.example.com",
            "relay.example.com",
        ),
        (
            WAY_TYPE_HTTPS_RELAY,
            "relay.example.com:0",
            "https://relay.example.com:0",
        ),
        (
            WAY_TYPE_LOOPBACK_HTTP_RELAY,
            "LocalHost:8080",
            "http://LocalHost:8080",
        ),
        (
            WAY_TYPE_LOOPBACK_HTTP_RELAY,
            "127.0.0.1:80",
            "http://127.0.0.1:80",
        ),
        (
            WAY_TYPE_LOOPBACK_HTTP_RELAY,
            "127.0.0.1/",
            "http://127.0.0.1/",
        ),
        (
            WAY_TYPE_LOOPBACK_HTTP_RELAY,
            "127.0.0.1:0",
            "http://127.0.0.1:0",
        ),
        (
            WAY_TYPE_LOOPBACK_HTTP_RELAY,
            " 127.0.0.1:8080",
            "http:// 127.0.0.1:8080",
        ),
        (
            WAY_TYPE_LOOPBACK_HTTP_RELAY,
            "127.0.0.1:8080 ",
            "http://127.0.0.1:8080 ",
        ),
    ] {
        assert!(
            matches!(
                encode_invite_v2(&sample_invite(vec![Way::Relay(full_for_encode.to_owned())])),
                Err(InviteEncodeError::InvalidWay(_))
            ),
            "encode must reject {full_for_encode:?}"
        );

        let mut raw = raw_header("workstation");
        raw.push(way_type);
        raw.push(u8::try_from(after_scheme.len()).unwrap());
        raw.extend_from_slice(after_scheme.as_bytes());
        assert_eq!(
            decode_invite_v2_binary(&raw).unwrap_err().kind(),
            InviteErrorKind::Malformed,
            "decode must reject {after_scheme:?}"
        );
    }
}

#[test]
fn hostile_hostnames_are_validated_on_codec_and_sanitised_on_preview() {
    let way = vec![Way::Direct("192.168.1.20:7777".parse().unwrap())];

    // Rejected on both encode and decode.
    let too_long_ascii = "n".repeat(MAX_HOSTNAME_BYTES + 1);
    let too_long_utf8 = "é".repeat(128); // 256 UTF-8 bytes
    for rejected in [
        "",
        "   ",
        "\u{3000}",
        " leading",
        "trailing ",
        " both ",
        "\u{00a0}nbsp",
        "line\nbreak",
        "carriage\rreturn",
        "tab\there",
        "null\0byte",
        "\x1b[31mred\x1b[0m",
        "del\x7fchar",
        "c1\u{85}nel",
        "c1\u{9b}31mcsi",
        too_long_ascii.as_str(),
        too_long_utf8.as_str(),
    ] {
        let invite = InviteV2 {
            serving_pin: sample_pin(),
            token: sample_token(),
            hostname: rejected.to_owned(),
            ways: way.clone(),
        };
        assert_eq!(
            encode_invite_v2(&invite),
            Err(InviteEncodeError::InvalidHostname),
            "encode must reject {rejected:?}"
        );
        if rejected.len() <= MAX_HOSTNAME_BYTES {
            let mut raw = raw_header(rejected);
            raw.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0x1e, 0x61]);
            assert_eq!(
                decode_invite_v2_binary(&raw).unwrap_err().kind(),
                InviteErrorKind::Malformed,
                "decode must reject {rejected:?}"
            );
        }
    }

    // Invalid UTF-8 bytes in binary hostname field are rejected.
    let mut bad_utf8 = Vec::new();
    bad_utf8.extend_from_slice(sample_pin().as_bytes());
    bad_utf8.extend_from_slice(sample_token().as_bytes());
    bad_utf8.push(2);
    bad_utf8.extend_from_slice(&[0xFF, 0xFE]);
    bad_utf8.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 168, 1, 20, 0x1e, 0x61]);
    assert_eq!(
        decode_invite_v2_binary(&bad_utf8).unwrap_err().kind(),
        InviteErrorKind::Malformed
    );

    // Valid on wire, sanitised in preview without losing visibility.
    let max_ascii = "n".repeat(MAX_HOSTNAME_BYTES);
    let max_shown = "n".repeat(MAX_PEER_NAME_CHARS);
    let stacked_marks = format!("x{}y", "\u{33f}".repeat(20));
    let expected_marks = format!("x{}y", "\u{33f}".repeat(4));
    for (hostname, expected_preview) in [
        ("workstation", "workstation"),
        ("Büro-Rechner", "Büro-Rechner"),
        ("evil\u{202e}txt.exe", "eviltxt.exe"),
        ("\u{2066}laptop\u{2069}\u{200b}", "laptop"),
        (
            "laptop\u{3000}\u{3000}Remote   already",
            "laptop Remote already",
        ),
        (max_ascii.as_str(), max_shown.as_str()),
        (stacked_marks.as_str(), expected_marks.as_str()),
    ] {
        let invite = InviteV2 {
            serving_pin: sample_pin(),
            token: sample_token(),
            hostname: hostname.to_owned(),
            ways: way.clone(),
        };
        let encoded = encode_invite_v2(&invite).unwrap();
        let preview = preview_invite_v2(&encoded, true).unwrap();
        assert_eq!(preview.hostname, expected_preview, "{hostname:?}");
        assert_eq!(preview.fingerprint, sample_pin().to_hex());
        assert!(preview.reaches_here);
    }

    // Unseen-only hostnames fall back to `machine <short-pin>`.
    for invisible in [
        "\u{202e}\u{200b}\u{2066}",
        "\u{2800}\u{2800}",
        "\u{301}\u{301}",
    ] {
        let invite = InviteV2 {
            serving_pin: sample_pin(),
            token: sample_token(),
            hostname: invisible.to_owned(),
            ways: way.clone(),
        };
        let encoded = encode_invite_v2(&invite).unwrap();
        let preview = preview_invite_v2(&encoded, false).unwrap();
        assert_eq!(
            preview.hostname,
            format!("machine {}", sample_pin().short_hex()),
            "{invisible:?}"
        );
    }
}

#[test]
fn thirty_two_kib_boundaries_on_encode_and_decode() {
    // Construct an invite whose exact binary payload is MAX_INVITE_BINARY_BYTES (20,473)
    // using a single extended-length HTTPS relay way:
    // header = 32 + 32 + 1 + 1 ("a") = 66 bytes
    // remaining = 20,473 - 66 = 20,407 bytes = 1 (type) + 3 (0xFF u16) + 20,403 (value).
    let header_len = 32 + 32 + 1 + 1;
    let max_way_value_len = MAX_INVITE_BINARY_BYTES - header_len - 4;
    let host_prefix = "relay.example.com/";
    let exact_rest = format!(
        "{host_prefix}{}",
        "a".repeat(max_way_value_len - host_prefix.len())
    );
    let exact_invite = InviteV2 {
        serving_pin: sample_pin(),
        token: sample_token(),
        hostname: "a".to_owned(),
        ways: vec![Way::Relay(format!("https://{exact_rest}"))],
    };

    let exact_binary = encode_invite_v2_binary(&exact_invite).unwrap();
    assert_eq!(exact_binary.len(), MAX_INVITE_BINARY_BYTES);
    let exact_text = encode_invite_v2(&exact_invite).unwrap();
    assert_eq!(
        exact_text.len(),
        INVITE_V2_PREFIX.len() + base32_encoded_len(MAX_INVITE_BINARY_BYTES)
    );
    assert_eq!(exact_text.len(), 32_767);
    assert!(exact_text.len() <= MAX_INVITE_ENCODED_BYTES);

    // Exact boundary decodes on every path.
    assert_eq!(
        decode_invite_v2_binary(&exact_binary).unwrap(),
        exact_invite
    );
    assert_eq!(parse_invite_v2(&exact_text).unwrap(), exact_invite);
    assert_eq!(parse_user_invite_v2(&exact_text).unwrap(), exact_invite);
    // 32,767 + '\n' = 32,768 bytes -> still within 32 KiB on user input!
    let exact_with_nl = format!("{}\n", exact_text.0);
    assert_eq!(exact_with_nl.len(), MAX_INVITE_ENCODED_BYTES);
    assert_eq!(parse_user_invite_v2(&exact_with_nl).unwrap(), exact_invite);
    // 32,767 + "\r\n" = 32,769 bytes -> exceeds 32 KiB BEFORE trim!
    let over_with_crlf = format!("{}\r\n", exact_text.0);
    assert_eq!(over_with_crlf.len(), MAX_INVITE_ENCODED_BYTES + 1);
    assert_eq!(
        parse_user_invite_v2(&over_with_crlf).unwrap_err().kind(),
        InviteErrorKind::Malformed
    );

    // Adding 1 byte to binary payload (20,474 bytes -> 32,769 encoded bytes) fails on encode
    // and never silently drops ways.
    let over_invite = InviteV2 {
        serving_pin: sample_pin(),
        token: sample_token(),
        hostname: "a".to_owned(),
        ways: vec![Way::Relay(format!("https://{exact_rest}b"))],
    };
    assert_eq!(
        encode_invite_v2(&over_invite),
        Err(InviteEncodeError::TooLarge {
            encoded_bytes: 32_769,
            max_bytes: MAX_INVITE_ENCODED_BYTES,
        })
    );
    assert_eq!(
        encode_invite_v2_binary(&over_invite),
        Err(InviteEncodeError::TooLarge {
            encoded_bytes: 32_769,
            max_bytes: MAX_INVITE_ENCODED_BYTES,
        })
    );

    // More than 64 direct IP ways refuses explicitly via category bound rather than truncating.
    let mut too_many_ips = Vec::new();
    for i in 0_u16..65 {
        too_many_ips.push(Way::Direct(
            format!("192.0.2.{}:{}", (i % 250) + 1, 1000 + i)
                .parse()
                .unwrap(),
        ));
    }
    assert!(matches!(
        encode_invite_v2(&sample_invite(too_many_ips)),
        Err(InviteEncodeError::TooManyWays(_))
    ));

    // Multi-way oversize invite within category counts (16 long relays > 32 KiB)
    // refuses explicitly with TooLarge rather than dropping any way.
    let many_ways: Vec<Way> = (0..16)
        .map(|i| {
            Way::Relay(format!(
                "https://relay{i}.example.com/{}",
                "r".repeat(2_200)
            ))
        })
        .collect();
    assert!(matches!(
        encode_invite_v2(&sample_invite(many_ways)),
        Err(InviteEncodeError::TooLarge { .. })
    ));

    // Impossible way counts (> max ways that can fit in 32 KiB even at 3 bytes
    // per record) fail immediately with TooLarge before allocating per-way sets.
    let impossible_ways = vec![Way::Direct("192.0.2.1:7777".parse().unwrap()); 10_000];
    let Err(InviteEncodeError::TooLarge {
        encoded_bytes,
        max_bytes,
    }) = encode_invite_v2(&sample_invite(impossible_ways))
    else {
        panic!("expected TooLarge for impossible way count");
    };
    assert_eq!(max_bytes, MAX_INVITE_ENCODED_BYTES);
    assert!(encoded_bytes > MAX_INVITE_ENCODED_BYTES);

    // A single canonical relay URL longer than u16::MAX reports the accurate
    // full encoded size (including header and framing), without overflowing.
    let huge_rest = format!("relay.example.com/{}", "z".repeat(70_000));
    let huge_invite = InviteV2 {
        serving_pin: sample_pin(),
        token: sample_token(),
        hostname: "a".to_owned(),
        ways: vec![Way::Relay(format!("https://{huge_rest}"))],
    };
    let expected_huge_binary = header_len + 4 + huge_rest.len();
    assert_eq!(
        encode_invite_v2(&huge_invite),
        Err(InviteEncodeError::TooLarge {
            encoded_bytes: INVITE_V2_PREFIX.len() + base32_encoded_len(expected_huge_binary),
            max_bytes: MAX_INVITE_ENCODED_BYTES,
        })
    );

    // `base32_encoded_len` saturates cleanly on overflow.
    assert_eq!(base32_encoded_len(usize::MAX), usize::MAX);

    // Binary decode rejects 20,474 bytes; text decode rejects 32,769 bytes on
    // v2, v1 and v3 alike.
    let mut over_binary = exact_binary.clone();
    over_binary.push(0);
    assert_eq!(over_binary.len(), MAX_INVITE_BINARY_BYTES + 1);
    assert_eq!(
        decode_invite_v2_binary(&over_binary).unwrap_err().kind(),
        InviteErrorKind::Malformed
    );
    for prefix in ["shaman-v2-", "shaman-v1-", "shaman-v3-"] {
        let over_text = format!(
            "{prefix}{}",
            "A".repeat(MAX_INVITE_ENCODED_BYTES + 1 - prefix.len())
        );
        assert_eq!(over_text.len(), MAX_INVITE_ENCODED_BYTES + 1);
        assert_eq!(
            parse_invite_v2(&over_text).unwrap_err().kind(),
            InviteErrorKind::Malformed,
            "strict oversize {prefix}"
        );
        assert_eq!(
            parse_user_invite_v2(&over_text).unwrap_err().kind(),
            InviteErrorKind::Malformed,
            "user oversize {prefix}"
        );
    }
}

#[test]
fn old_newer_and_malformed_categories_are_preserved_through_preview() {
    // Old v1 invites: refused without fallback, asking to update the other machine.
    for old in [
        "shaman-v1-eyJ3IjpbXX0",
        "shaman-v1-@@@",
        "shaman-v1-",
        "  shaman-v1-eyJ3IjpbXX0\n",
    ] {
        let err = preview_invite_v2(old, false).unwrap_err();
        assert_eq!(err.kind(), InviteErrorKind::OlderVersion, "{old:?}");
        assert_eq!(err.message(), OLD_INVITE_MESSAGE, "{old:?}");
    }

    // Newer versions: ask for a local update.
    for newer in [
        "shaman-v3-AAAA",
        "shaman-v10-anything",
        "shaman-v999999999999999999999999999-AAAA",
        "  shaman-v4-AAAA\n",
    ] {
        let err = preview_invite_v2(newer, false).unwrap_err();
        assert_eq!(err.kind(), InviteErrorKind::NewerVersion, "{newer:?}");
        assert_eq!(err.message(), NEWER_INVITE_VERSION_MESSAGE, "{newer:?}");
    }

    // Malformed prefixes and non-canonical version tags stay Malformed.
    for malformed in [
        "",
        "   ",
        "eyJ3IjpbXX0",
        "shaman-",
        "shaman-v2",
        "shaman-v-AAAA",
        "shaman-v0-AAAA",
        "shaman-v01-AAAA",
        "shaman-v02-AAAA",
        "shaman-v03-AAAA",
        "shaman-vx-AAAA",
        "shaman-foo-AAAA",
        "SHAMAN-v2-AAAA",
        "shaman-V2-AAAA",
    ] {
        let err = preview_invite_v2(malformed, false).unwrap_err();
        assert_eq!(err.kind(), InviteErrorKind::Malformed, "{malformed:?}");
    }

    let missing_prefix = preview_invite_v2("eyJ3IjpbXX0", false).unwrap_err();
    assert_eq!(
        missing_prefix.message(),
        "Invite must start with `shaman-`; was all of it copied?"
    );
}

#[test]
fn os_token_generation_and_equivalent_raw_and_cn_encodings() {
    // Generate 64 tokens from OS CSPRNG: all distinct, and not constrained by
    // UUID v4 fixed version/variant nibbles (byte 6 high nibble = 0x40,
    // byte 8 top two bits = 0x80).
    let tokens: Vec<InviteToken> = (0..64)
        .map(|_| shaman_pairing::generate_invite_token().expect("OS CSPRNG produces 32 bytes"))
        .collect();
    for i in 0..tokens.len() {
        for j in (i + 1)..tokens.len() {
            assert_ne!(tokens[i], tokens[j], "OS tokens must be distinct");
        }
    }
    assert!(
        tokens.iter().any(|t| (t.as_bytes()[6] & 0xF0) != 0x40),
        "tokens must come directly from OS CSPRNG, not UUID v4"
    );
    assert!(
        tokens.iter().any(|t| (t.as_bytes()[8] & 0xC0) != 0x80),
        "tokens must come directly from OS CSPRNG, not UUID v4"
    );

    // Injectable RNG failure propagates cleanly (even after partial writes).
    assert_eq!(
        InviteToken::generate_with(|bytes| {
            bytes[0] = 0xAA;
            Err("rng unavailable")
        }),
        Err("rng unavailable")
    );

    // Equivalent raw and CN encodings across boundary bit patterns and random tokens.
    let mut seq = [0_u8; 32];
    for (i, slot) in seq.iter_mut().enumerate() {
        *slot = i as u8;
    }
    for token in [
        InviteToken::from_bytes([0x00; 32]),
        InviteToken::from_bytes([0xFF; 32]),
        InviteToken::from_bytes(seq),
        tokens[0].clone(),
    ] {
        let cn = token.enrollment_common_name();
        assert!(cn.starts_with(ENROLLMENT_CN_PREFIX));
        assert_eq!(
            cn.len(),
            ENROLLMENT_CN_PREFIX.len() + ENROLLMENT_TOKEN_BASE64URL_LEN
        );
        let b64 = cn.strip_prefix(ENROLLMENT_CN_PREFIX).unwrap();
        assert_eq!(b64.len(), ENROLLMENT_TOKEN_BASE64URL_LEN);
        assert!(!b64.contains('='));
        assert!(!b64.contains('+'));
        assert!(!b64.contains('/'));
        assert_eq!(InviteToken::from_base64url(b64).unwrap(), token);
        assert_eq!(
            InviteToken::from_enrollment_common_name(cn.as_str()).unwrap(),
            token
        );

        // Non-canonical base64url trailing bits (bottom 2 bits of 43rd char) must fail!
        const B64URL: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let last_idx = B64URL
            .iter()
            .position(|&c| c == *b64.as_bytes().last().unwrap())
            .unwrap();
        assert_eq!(last_idx & 0b11, 0);
        for bad_bits in 1..=3 {
            let mut mutated = cn.as_str().to_owned().into_bytes();
            *mutated.last_mut().unwrap() = B64URL[last_idx | bad_bits];
            let mutated = String::from_utf8(mutated).unwrap();
            assert!(
                InviteToken::from_enrollment_common_name(&mutated).is_err(),
                "noncanonical base64url trailing bits {bad_bits:#b} must be rejected"
            );
        }
    }

    // Malformed CNs are rejected.
    let valid_cn = tokens[0].enrollment_common_name();
    let valid_b64 = valid_cn.strip_prefix(ENROLLMENT_CN_PREFIX).unwrap();
    for bad_cn in [
        format!(" {valid_cn}", valid_cn = valid_cn.as_str()),
        format!("{valid_cn}\n", valid_cn = valid_cn.as_str()),
        format!("{}=", valid_cn.as_str()),
        valid_cn.as_str()[..valid_cn.len() - 1].to_owned(),
        format!("SHAMAN-INVITE-{valid_b64}"),
        valid_b64.to_owned(),
        format!("{ENROLLMENT_CN_PREFIX}{}", "A".repeat(42)),
        format!("{ENROLLMENT_CN_PREFIX}{}", "+".repeat(43)),
    ] {
        assert!(
            InviteToken::from_enrollment_common_name(&bad_cn).is_err(),
            "bad CN must be rejected: {bad_cn:?}"
        );
    }
}

#[test]
fn token_and_invite_secrets_are_redacted_in_debug_and_errors() {
    let raw_token: [u8; 32] = [
        0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe, 0xba, 0xbe, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd,
        0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0xfe, 0x55, 0xaa, 0x33, 0xcc, 0x0f, 0xf0,
        0x77, 0x88,
    ];
    let token = InviteToken::from_bytes(raw_token);
    let token_hex = encode_hex(&raw_token);
    let token_b32 = test_base32_encode(&raw_token);
    let cn = token.enrollment_common_name();
    let token_b64 = cn.strip_prefix(ENROLLMENT_CN_PREFIX).unwrap().to_owned();

    let invite = InviteV2 {
        serving_pin: sample_pin(),
        token: token.clone(),
        hostname: "office-workstation".to_owned(),
        ways: vec![Way::Direct("192.168.1.20:7777".parse().unwrap())],
    };
    let encoded = encode_invite_v2(&invite).unwrap();

    // Also trigger encode and decode errors involving this token to verify
    // error formatting never leaks it.
    let bad_invite = InviteV2 {
        serving_pin: sample_pin(),
        token: token.clone(),
        hostname: "bad\nhost".to_owned(),
        ways: vec![Way::Direct("192.168.1.20:7777".parse().unwrap())],
    };
    let enc_err = encode_invite_v2(&bad_invite).unwrap_err();
    let mut bad_encoded = encoded.0.clone();
    bad_encoded.push('!');
    let dec_err = parse_invite_v2(&bad_encoded).unwrap_err();

    let outputs = [
        ("InviteToken Debug", format!("{token:?}")),
        ("EnrollmentCommonName Debug", format!("{cn:?}")),
        ("InviteV2 Debug", format!("{invite:?}")),
        ("InviteText Debug", format!("{encoded:?}")),
        ("InviteEncodeError Debug", format!("{enc_err:?}")),
        ("InviteEncodeError Display", format!("{enc_err}")),
        ("InviteDecodeError Debug", format!("{dec_err:?}")),
        ("InviteDecodeError Display", format!("{dec_err}")),
    ];

    assert_eq!(format!("{token:?}"), "InviteToken(..)");
    assert_eq!(format!("{cn:?}"), "EnrollmentCommonName(..)");
    assert_eq!(format!("{encoded:?}"), "InviteText(..)");

    for (label, text) in outputs {
        for secret in [
            token_hex.as_str(),
            token_b64.as_str(),
            &token_b32[..24],
            encoded.0.as_str(),
            "deadbeef",
            "222, 173",
        ] {
            assert!(
                !text.contains(secret),
                "{label} leaked secret substring {secret:?}: {text}"
            );
        }
    }
}

#[test]
fn identity_pin_enforces_canonical_64_lowercase_hex() {
    let bytes = [0x0A; 32];
    let pin = IdentityPin::from_bytes(bytes);
    let hex = pin.to_hex();
    assert_eq!(hex.len(), 64);
    assert_eq!(hex, "0a".repeat(32));
    assert_eq!(pin.to_string(), hex);
    assert_eq!(pin.short_hex(), "0a0a0a0a");
    assert_eq!(IdentityPin::from_hex(&hex).unwrap(), pin);
    assert_eq!(IdentityPin::try_from(bytes.as_slice()).unwrap(), pin);

    for bad in [
        "0A".repeat(32),
        "0a".repeat(31),
        "0a".repeat(33),
        format!("{}zz", "0a".repeat(31)),
        String::new(),
    ] {
        assert!(IdentityPin::from_hex(&bad).is_err(), "{bad:?}");
    }
}

// ---------------------------------------------------------------------------
// Staged Phase 1 v2 Invite codec (types 1..=15, #1172, Spec #1168)
// ---------------------------------------------------------------------------

mod staged_v2 {
    use std::{
        net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
        num::NonZeroU16,
    };

    use serde::Deserialize;
    use shaman_pairing::{
        DirectAddressPolicy, DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts,
        HostnameProvenance, IpProvenance, MAX_DIRECT_ADDRESSES, MAX_DIRECT_HOSTNAMES, MAX_RELAYS,
        MAX_WSL_WAYS, StagedDirectWay, StagedWay,
        invite_v2::{
            EXTENDED_LENGTH_MARKER, INVITE_V2_PREFIX, IdentityPin, InviteEncodeError,
            InviteErrorKind, InviteToken, MAX_INVITE_BINARY_BYTES, MAX_INVITE_ENCODED_BYTES,
            NEWER_INVITE_VERSION_MESSAGE, NEWER_INVITE_WAYS_MESSAGE, OLD_INVITE_MESSAGE,
            StagedInviteV2, WAY_TYPE_CONFIGURED_HOSTNAME, WAY_TYPE_DUAL_CONFIGURED_HOSTNAME,
            WAY_TYPE_DUAL_INVITE_ONLY_HOSTNAME, WAY_TYPE_DUAL_IPV4, WAY_TYPE_DUAL_IPV6,
            WAY_TYPE_DUAL_MANUAL_IPV4, WAY_TYPE_DUAL_MANUAL_IPV6, WAY_TYPE_HTTPS_RELAY,
            WAY_TYPE_INVITE_ONLY_HOSTNAME, WAY_TYPE_IPV4, WAY_TYPE_IPV6,
            WAY_TYPE_LOOPBACK_HTTP_RELAY, WAY_TYPE_MANUAL_IPV4, WAY_TYPE_MANUAL_IPV6, WAY_TYPE_WSL,
            WayLimitKind, WayLimitOverflow, decode_staged_invite_v2_binary,
            encode_staged_invite_v2, encode_staged_invite_v2_binary,
            encode_staged_invite_v2_with_policy, parse_staged_invite_v2,
            parse_staged_user_invite_v2, preview_staged_invite_v2,
        },
    };

    use super::{
        decode_hex, encode_hex, raw_header, sample_pin, sample_token, test_base32_encode,
        wrap_raw_v2,
    };

    #[derive(Deserialize)]
    struct StagedFixtureFile {
        round_trip: Vec<StagedRoundTripVector>,
        decode_mixed_unknown: Vec<StagedMixedUnknownVector>,
        decode_unknown_only: Vec<StagedUnknownOnlyVector>,
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum FixtureWay {
        Ip {
            origin: IpProvenance,
            ip: IpAddr,
            tcp: u16,
            #[serde(default)]
            udp: Option<u16>,
        },
        Hostname {
            origin: HostnameProvenance,
            host: String,
            tcp: u16,
            #[serde(default)]
            udp: Option<u16>,
        },
        Relay {
            url: String,
        },
        Wsl {
            port: u32,
        },
    }

    impl FixtureWay {
        fn to_staged(&self) -> StagedWay {
            match self {
                Self::Ip {
                    origin,
                    ip,
                    tcp,
                    udp,
                } => StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                    ip: *ip,
                    ports: DirectPorts {
                        tcp: NonZeroU16::new(*tcp).unwrap(),
                        udp: udp.map(|p| NonZeroU16::new(p).unwrap()),
                    },
                    provenance: *origin,
                })),
                Self::Hostname {
                    origin,
                    host,
                    tcp,
                    udp,
                } => StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                    host: DirectHostname::parse_exact(host).unwrap(),
                    ports: DirectPorts {
                        tcp: NonZeroU16::new(*tcp).unwrap(),
                        udp: udp.map(|p| NonZeroU16::new(p).unwrap()),
                    },
                    provenance: *origin,
                    follows_listener: false,
                })),
                Self::Relay { url } => StagedWay::Relay(url.clone()),
                Self::Wsl { port } => StagedWay::Wsl { port: *port },
            }
        }
    }

    #[derive(Deserialize)]
    struct StagedRoundTripVector {
        name: String,
        pin_hex: String,
        token_hex: String,
        enrollment_cn: String,
        hostname: String,
        binary_len: usize,
        text_len: usize,
        binary_hex: String,
        text: String,
        ways: Vec<FixtureWay>,
    }

    #[derive(Deserialize)]
    struct StagedMixedUnknownVector {
        name: String,
        pin_hex: String,
        token_hex: String,
        enrollment_cn: String,
        hostname: String,
        binary_len: usize,
        text_len: usize,
        binary_hex: String,
        text: String,
        expected_ways: Vec<FixtureWay>,
    }

    #[derive(Deserialize)]
    struct StagedUnknownOnlyVector {
        name: String,
        binary_len: usize,
        text_len: usize,
        binary_hex: String,
        text: String,
    }

    fn staged_fixtures() -> StagedFixtureFile {
        serde_json::from_str(include_str!("fixtures/invite_v2_staged_vectors.json"))
            .expect("parse frozen staged invite v2 fixtures")
    }

    fn auto_ip(ip: &str, tcp: u16, udp: Option<u16>) -> StagedWay {
        StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
            ip: ip.parse().unwrap(),
            ports: DirectPorts {
                tcp: NonZeroU16::new(tcp).unwrap(),
                udp: udp.map(|p| NonZeroU16::new(p).unwrap()),
            },
            provenance: IpProvenance::Automatic,
        }))
    }

    fn manual_ip(ip: &str, tcp: u16, udp: Option<u16>) -> StagedWay {
        StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
            ip: ip.parse().unwrap(),
            ports: DirectPorts {
                tcp: NonZeroU16::new(tcp).unwrap(),
                udp: udp.map(|p| NonZeroU16::new(p).unwrap()),
            },
            provenance: IpProvenance::Manual,
        }))
    }

    fn host_way(
        host: &str,
        tcp: u16,
        udp: Option<u16>,
        provenance: HostnameProvenance,
    ) -> StagedWay {
        StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
            host: DirectHostname::parse_exact(host).unwrap(),
            ports: DirectPorts {
                tcp: NonZeroU16::new(tcp).unwrap(),
                udp: udp.map(|p| NonZeroU16::new(p).unwrap()),
            },
            provenance,
            follows_listener: false,
        }))
    }

    fn sample_staged(ways: Vec<StagedWay>) -> StagedInviteV2 {
        StagedInviteV2 {
            serving_pin: sample_pin(),
            token: sample_token(),
            hostname: "office-workstation".to_owned(),
            ways,
        }
    }

    fn assert_no_version_or_floor_words(message: &str) {
        let lower = message.to_ascii_lowercase();
        assert!(
            !lower.contains("version") && !lower.contains("floor"),
            "update guidance must never mention 'version' or 'floor': {message:?}"
        );
    }

    #[test]
    fn staged_frozen_independent_vectors_pin_exact_bytes_for_types_1_through_15() {
        assert_eq!(WAY_TYPE_IPV4, 1);
        assert_eq!(WAY_TYPE_IPV6, 2);
        assert_eq!(WAY_TYPE_HTTPS_RELAY, 3);
        assert_eq!(WAY_TYPE_LOOPBACK_HTTP_RELAY, 4);
        assert_eq!(WAY_TYPE_WSL, 5);
        assert_eq!(WAY_TYPE_CONFIGURED_HOSTNAME, 6);
        assert_eq!(WAY_TYPE_MANUAL_IPV4, 7);
        assert_eq!(WAY_TYPE_MANUAL_IPV6, 8);
        assert_eq!(WAY_TYPE_INVITE_ONLY_HOSTNAME, 9);
        assert_eq!(WAY_TYPE_DUAL_IPV4, 10);
        assert_eq!(WAY_TYPE_DUAL_IPV6, 11);
        assert_eq!(WAY_TYPE_DUAL_CONFIGURED_HOSTNAME, 12);
        assert_eq!(WAY_TYPE_DUAL_MANUAL_IPV4, 13);
        assert_eq!(WAY_TYPE_DUAL_MANUAL_IPV6, 14);
        assert_eq!(WAY_TYPE_DUAL_INVITE_ONLY_HOSTNAME, 15);

        let fixtures = staged_fixtures();
        assert_eq!(fixtures.round_trip.len(), 4);

        for vector in &fixtures.round_trip {
            let pin = IdentityPin::from_hex(&vector.pin_hex).unwrap();
            let token = InviteToken::from_bytes(decode_hex(&vector.token_hex).try_into().unwrap());
            let expected_binary = decode_hex(&vector.binary_hex);
            assert_eq!(expected_binary.len(), vector.binary_len, "{}", vector.name);
            assert_eq!(vector.text.len(), vector.text_len, "{}", vector.name);

            let invite = StagedInviteV2 {
                serving_pin: pin,
                token: token.clone(),
                hostname: vector.hostname.clone(),
                ways: vector.ways.iter().map(FixtureWay::to_staged).collect(),
            };

            let encoded_binary = encode_staged_invite_v2_binary(&invite)
                .unwrap_or_else(|err| panic!("{}: binary encode failed: {err}", vector.name));
            assert_eq!(
                encode_hex(&encoded_binary),
                vector.binary_hex,
                "{}: binary bytes mismatch",
                vector.name
            );

            let encoded_text = encode_staged_invite_v2(&invite)
                .unwrap_or_else(|err| panic!("{}: text encode failed: {err}", vector.name));
            assert_eq!(
                &*encoded_text, vector.text,
                "{}: text mismatch",
                vector.name
            );

            assert_eq!(
                decode_staged_invite_v2_binary(&expected_binary).unwrap(),
                invite,
                "{}: binary decode",
                vector.name
            );
            assert_eq!(
                parse_staged_invite_v2(&vector.text).unwrap(),
                invite,
                "{}: strict text decode",
                vector.name
            );
            assert_eq!(
                parse_staged_user_invite_v2(&format!("  {}\n", vector.text)).unwrap(),
                invite,
                "{}: user text decode",
                vector.name
            );

            let preview = preview_staged_invite_v2(&vector.text).unwrap();
            assert_eq!(preview.server_pin, pin, "{}", vector.name);
            assert_eq!(preview.suggested_name, vector.hostname, "{}", vector.name);
            assert_eq!(preview.ways.len(), invite.ways.len(), "{}", vector.name);
            assert_eq!(
                token.enrollment_common_name().as_str(),
                vector.enrollment_cn,
                "{}",
                vector.name
            );
        }

        for vector in &fixtures.decode_mixed_unknown {
            let raw = decode_hex(&vector.binary_hex);
            assert_eq!(raw.len(), vector.binary_len, "{}", vector.name);
            assert_eq!(vector.text.len(), vector.text_len, "{}", vector.name);
            let pin = IdentityPin::from_hex(&vector.pin_hex).unwrap();
            let token = InviteToken::from_bytes(decode_hex(&vector.token_hex).try_into().unwrap());
            let expected = StagedInviteV2 {
                serving_pin: pin,
                token: token.clone(),
                hostname: vector.hostname.clone(),
                ways: vector
                    .expected_ways
                    .iter()
                    .map(FixtureWay::to_staged)
                    .collect(),
            };
            assert_eq!(decode_staged_invite_v2_binary(&raw).unwrap(), expected);
            assert_eq!(parse_staged_invite_v2(&vector.text).unwrap(), expected);
            assert_eq!(
                token.enrollment_common_name().as_str(),
                vector.enrollment_cn
            );
        }

        for vector in &fixtures.decode_unknown_only {
            let raw = decode_hex(&vector.binary_hex);
            assert_eq!(raw.len(), vector.binary_len, "{}", vector.name);
            assert_eq!(vector.text.len(), vector.text_len, "{}", vector.name);
            for err in [
                decode_staged_invite_v2_binary(&raw).unwrap_err(),
                parse_staged_invite_v2(&vector.text).unwrap_err(),
                parse_staged_user_invite_v2(&vector.text).unwrap_err(),
                preview_staged_invite_v2(&vector.text).unwrap_err(),
            ] {
                assert_eq!(err.kind(), InviteErrorKind::NewerVersion, "{}", vector.name);
                assert_eq!(err.message(), NEWER_INVITE_WAYS_MESSAGE, "{}", vector.name);
                assert_no_version_or_floor_words(err.message());
            }
        }

        assert_no_version_or_floor_words(OLD_INVITE_MESSAGE);
        assert_no_version_or_floor_words(NEWER_INVITE_VERSION_MESSAGE);
        assert_no_version_or_floor_words(NEWER_INVITE_WAYS_MESSAGE);
    }

    #[test]
    fn staged_malformed_lengths_zero_ports_utf8_hostnames_and_nonminimal_framing() {
        let ipv6_bytes: [u8; 16] = "2001:db8::1".parse::<Ipv6Addr>().unwrap().octets();

        // Wrong lengths and zero ports for TCP IPv4/IPv6 (types 1, 2, 7, 8)
        // and dual-port IPv4/IPv6 (types 10, 11, 13, 14).
        let mut bad_records: Vec<(String, Vec<u8>)> = Vec::new();
        for t in [WAY_TYPE_IPV4, WAY_TYPE_MANUAL_IPV4] {
            bad_records.push((format!("type {t} empty"), vec![t, 0]));
            bad_records.push((format!("type {t} short 5"), vec![t, 5, 192, 0, 2, 1, 1]));
            bad_records.push((
                format!("type {t} long 7"),
                vec![t, 7, 192, 0, 2, 1, 0x1e, 0x61, 0],
            ));
            bad_records.push((
                format!("type {t} dual-sized 8"),
                vec![t, 8, 192, 0, 2, 1, 0x1e, 0x61, 0x1e, 0x61],
            ));
            bad_records.push((format!("type {t} tcp 0"), vec![t, 6, 192, 0, 2, 1, 0, 0]));
        }
        for t in [WAY_TYPE_DUAL_IPV4, WAY_TYPE_DUAL_MANUAL_IPV4] {
            bad_records.push((format!("type {t} empty"), vec![t, 0]));
            bad_records.push((
                format!("type {t} tcp-sized 6"),
                vec![t, 6, 192, 0, 2, 1, 0x1e, 0x61],
            ));
            bad_records.push((
                format!("type {t} short 7"),
                vec![t, 7, 192, 0, 2, 1, 0x1e, 0x61, 0x1e],
            ));
            bad_records.push((
                format!("type {t} long 9"),
                vec![t, 9, 192, 0, 2, 1, 0x1e, 0x61, 0x1e, 0x61, 0],
            ));
            bad_records.push((
                format!("type {t} tcp 0"),
                vec![t, 8, 192, 0, 2, 1, 0, 0, 0x1e, 0x61],
            ));
            bad_records.push((
                format!("type {t} udp 0"),
                vec![t, 8, 192, 0, 2, 1, 0x1e, 0x61, 0, 0],
            ));
            bad_records.push((
                format!("type {t} both 0"),
                vec![t, 8, 192, 0, 2, 1, 0, 0, 0, 0],
            ));
        }
        for t in [WAY_TYPE_IPV6, WAY_TYPE_MANUAL_IPV6] {
            let mut short = vec![t, 17];
            short.extend_from_slice(&ipv6_bytes);
            short.push(1);
            bad_records.push((format!("type {t} short 17"), short));

            let mut long = vec![t, 19];
            long.extend_from_slice(&ipv6_bytes);
            long.extend_from_slice(&[0x1e, 0x61, 0]);
            bad_records.push((format!("type {t} long 19"), long));

            let mut zero = vec![t, 18];
            zero.extend_from_slice(&ipv6_bytes);
            zero.extend_from_slice(&[0, 0]);
            bad_records.push((format!("type {t} tcp 0"), zero));
        }
        for t in [WAY_TYPE_DUAL_IPV6, WAY_TYPE_DUAL_MANUAL_IPV6] {
            let mut short = vec![t, 18];
            short.extend_from_slice(&ipv6_bytes);
            short.extend_from_slice(&[0x1e, 0x61]);
            bad_records.push((format!("type {t} tcp-sized 18"), short));

            let mut long = vec![t, 21];
            long.extend_from_slice(&ipv6_bytes);
            long.extend_from_slice(&[0x1e, 0x61, 0x1e, 0x61, 0]);
            bad_records.push((format!("type {t} long 21"), long));

            let mut tcp_zero = vec![t, 20];
            tcp_zero.extend_from_slice(&ipv6_bytes);
            tcp_zero.extend_from_slice(&[0, 0, 0x1e, 0x61]);
            bad_records.push((format!("type {t} tcp 0"), tcp_zero));

            let mut udp_zero = vec![t, 20];
            udp_zero.extend_from_slice(&ipv6_bytes);
            udp_zero.extend_from_slice(&[0x1e, 0x61, 0, 0]);
            bad_records.push((format!("type {t} udp 0"), udp_zero));
        }

        // Hostname types 6, 9 (TCP) and 12, 15 (dual): short lengths, zero ports,
        // invalid UTF-8, IP literals, disguised IPs, URLs, credentials, paths,
        // whitespace, control/bidi, oversized labels.
        for t in [WAY_TYPE_CONFIGURED_HOSTNAME, WAY_TYPE_INVITE_ONLY_HOSTNAME] {
            bad_records.push((format!("type {t} empty"), vec![t, 0]));
            bad_records.push((format!("type {t} len 1"), vec![t, 1, b'a']));
            bad_records.push((format!("type {t} len 2 empty host"), vec![t, 2, 0x1e, 0x61]));
            bad_records.push((
                format!("type {t} tcp 0"),
                [&[t, 13][..], b"box.example", &[0, 0]].concat(),
            ));
            bad_records.push((
                format!("type {t} invalid utf8"),
                vec![t, 4, 0xff, 0xfe, 0x1e, 0x61],
            ));
            for bad_host in [
                " 1.example",
                "box.example ",
                "https://box.example",
                "user@box.example",
                "box.example/path",
                "192.168.1.20",
                "2130706433",
                "0x7f000001",
                "box\u{202e}.example",
                "box\n.example",
                &"a".repeat(64),
            ] {
                let mut val = bad_host.as_bytes().to_vec();
                val.extend_from_slice(&7777_u16.to_be_bytes());
                let mut rec = vec![t, u8::try_from(val.len()).unwrap()];
                rec.extend_from_slice(&val);
                bad_records.push((format!("type {t} bad host {bad_host:?}"), rec));
            }
        }
        for t in [
            WAY_TYPE_DUAL_CONFIGURED_HOSTNAME,
            WAY_TYPE_DUAL_INVITE_ONLY_HOSTNAME,
        ] {
            bad_records.push((format!("type {t} empty"), vec![t, 0]));
            bad_records.push((format!("type {t} len 3"), vec![t, 3, b'a', 0x1e, 0x61]));
            bad_records.push((
                format!("type {t} len 4 empty host"),
                vec![t, 4, 0x1e, 0x61, 0x1e, 0x61],
            ));
            bad_records.push((
                format!("type {t} tcp 0"),
                [&[t, 15][..], b"box.example", &[0, 0, 0x1e, 0x61]].concat(),
            ));
            bad_records.push((
                format!("type {t} udp 0"),
                [&[t, 15][..], b"box.example", &[0x1e, 0x61, 0, 0]].concat(),
            ));
            bad_records.push((
                format!("type {t} invalid utf8"),
                vec![t, 6, 0xff, 0xfe, 0x1e, 0x61, 0x1e, 0x61],
            ));
            bad_records.push((
                format!("type {t} ip literal"),
                [&[t, 16][..], b"192.168.1.20", &[0x1e, 0x61, 0x1e, 0x61]].concat(),
            ));
        }

        // Nonminimal extended length (`0xFF` + u16 < 255) on types 6..=15 & unknown 16.
        for (label, way_type, value) in [
            (
                "nonminimal type 6",
                WAY_TYPE_CONFIGURED_HOSTNAME,
                [b"box.example".as_slice(), &7777_u16.to_be_bytes()].concat(),
            ),
            (
                "nonminimal type 7",
                WAY_TYPE_MANUAL_IPV4,
                vec![192, 0, 2, 1, 0x1e, 0x61],
            ),
            (
                "nonminimal type 10",
                WAY_TYPE_DUAL_IPV4,
                vec![192, 0, 2, 1, 0x1e, 0x61, 0x1e, 0x61],
            ),
            (
                "nonminimal type 15",
                WAY_TYPE_DUAL_INVITE_ONLY_HOSTNAME,
                [
                    b"box.example".as_slice(),
                    &7777_u16.to_be_bytes(),
                    &7777_u16.to_be_bytes(),
                ]
                .concat(),
            ),
            ("nonminimal unknown 16", 16, vec![1, 2, 3]),
        ] {
            let mut rec = vec![way_type, EXTENDED_LENGTH_MARKER];
            rec.extend_from_slice(&u16::try_from(value.len()).unwrap().to_be_bytes());
            rec.extend_from_slice(&value);
            if way_type == 16 {
                rec.extend_from_slice(&[WAY_TYPE_IPV4, 6, 192, 0, 2, 1, 0x1e, 0x61]);
            }
            bad_records.push((label.to_owned(), rec));
        }

        for (label, rec) in &bad_records {
            let mut raw = raw_header("workstation");
            raw.extend_from_slice(rec);
            let err = decode_staged_invite_v2_binary(&raw).unwrap_err();
            assert_eq!(
                err.kind(),
                InviteErrorKind::Malformed,
                "staged binary decode must reject {label}"
            );
            assert_eq!(
                parse_staged_invite_v2(&wrap_raw_v2(&raw))
                    .unwrap_err()
                    .kind(),
                InviteErrorKind::Malformed,
                "staged text decode must reject {label}"
            );
        }

        // Mixed unknown + malformed known type 6 -> Malformed (not NewerVersion).
        let mut mixed_bad = raw_header("workstation");
        mixed_bad.extend_from_slice(&[16, 3, 1, 2, 3]);
        mixed_bad.extend_from_slice(&[WAY_TYPE_CONFIGURED_HOSTNAME, 2, 0x1e, 0x61]);
        assert_eq!(
            decode_staged_invite_v2_binary(&mixed_bad)
                .unwrap_err()
                .kind(),
            InviteErrorKind::Malformed
        );

        // Ineligible direct IP rejected on encode, skipped on preview without losing valid ways.
        for ineligible in [
            auto_ip("169.254.1.2", 7777, None),
            manual_ip("fe80::1", 7777, Some(7777)),
            auto_ip("127.0.0.1", 7777, None),
            manual_ip("::ffff:127.0.0.1", 7777, None),
            auto_ip("0.0.0.0", 7777, None),
            manual_ip("224.0.0.1", 7777, None),
            auto_ip("255.255.255.255", 7777, None),
        ] {
            assert!(
                matches!(
                    encode_staged_invite_v2(&sample_staged(vec![ineligible.clone()])),
                    Err(InviteEncodeError::InvalidWay(_))
                ),
                "encode must reject ineligible {ineligible:?}"
            );
        }
        // Loopback is allowed only under explicit ALLOWING_LOOPBACK policy.
        let loopback_invite = sample_staged(vec![auto_ip("127.0.0.1", 7777, None)]);
        assert!(
            encode_staged_invite_v2_with_policy(
                &loopback_invite,
                DirectAddressPolicy::ALLOWING_LOOPBACK
            )
            .is_ok()
        );
        // Link-local record alongside a valid configured hostname skips only the link-local entry on preview.
        let mut raw_ll = raw_header("workstation");
        raw_ll.push(WAY_TYPE_MANUAL_IPV6);
        raw_ll.push(18);
        raw_ll.extend_from_slice(&"fe80::1".parse::<Ipv6Addr>().unwrap().octets());
        raw_ll.extend_from_slice(&7777_u16.to_be_bytes());
        raw_ll.push(WAY_TYPE_CONFIGURED_HOSTNAME);
        raw_ll.push(13);
        raw_ll.extend_from_slice(b"box.example");
        raw_ll.extend_from_slice(&7777_u16.to_be_bytes());
        let decoded_ll = decode_staged_invite_v2_binary(&raw_ll).unwrap();
        let preview = decoded_ll.preview();
        assert_eq!(preview.ways.len(), 1);
        assert_eq!(preview.ways[0].address, "box.example:7777");
        assert_eq!(preview.dial_ways().len(), 1);
    }

    #[test]
    fn staged_duplicates_within_origin_case_idna_and_cross_origin_overlaps() {
        // Same-origin duplicates must fail on BOTH encode and decode.
        let duplicate_sets: Vec<(&str, Vec<StagedWay>)> = vec![
            (
                "auto ipv4 dup",
                vec![
                    auto_ip("192.0.2.10", 7777, None),
                    auto_ip("192.0.2.10", 7777, None),
                ],
            ),
            (
                "manual ipv4 dup",
                vec![
                    manual_ip("192.0.2.10", 7777, None),
                    manual_ip("192.0.2.10", 7777, None),
                ],
            ),
            (
                "auto mapped ipv4 dup",
                vec![
                    auto_ip("192.0.2.10", 7777, None),
                    auto_ip("::ffff:192.0.2.10", 7777, None),
                ],
            ),
            (
                "manual mapped ipv4 dual dup",
                vec![
                    manual_ip("192.0.2.10", 7777, Some(7777)),
                    manual_ip("::ffff:192.0.2.10", 7777, Some(7777)),
                ],
            ),
            (
                "auto dual equal-port ipv4 dup",
                vec![
                    auto_ip("192.0.2.10", 7777, Some(7777)),
                    auto_ip("192.0.2.10", 7777, Some(7777)),
                ],
            ),
            (
                "manual dual distinct-port ipv4 dup",
                vec![
                    manual_ip("192.0.2.10", 7777, Some(8443)),
                    manual_ip("192.0.2.10", 7777, Some(8443)),
                ],
            ),
            (
                "persistent hostname case-insensitive dup",
                vec![
                    host_way("Box.Example", 7777, None, HostnameProvenance::Persistent),
                    host_way("box.example", 7777, None, HostnameProvenance::Persistent),
                ],
            ),
            (
                "invite-only hostname IDNA/punycode dup",
                vec![
                    host_way("Büro.Example", 7777, None, HostnameProvenance::InviteOnly),
                    host_way(
                        "xn--bro-hoa.example",
                        7777,
                        None,
                        HostnameProvenance::InviteOnly,
                    ),
                ],
            ),
            (
                "persistent hostname Unicode case equal-port dual dup",
                vec![
                    host_way(
                        "Büro.Example",
                        7777,
                        Some(7777),
                        HostnameProvenance::Persistent,
                    ),
                    host_way(
                        "BÜRO.EXAMPLE",
                        7777,
                        Some(7777),
                        HostnameProvenance::Persistent,
                    ),
                ],
            ),
            (
                "invite-only hostname case dual dup",
                vec![
                    host_way(
                        "Box.Example",
                        7777,
                        Some(8443),
                        HostnameProvenance::InviteOnly,
                    ),
                    host_way(
                        "box.example",
                        7777,
                        Some(8443),
                        HostnameProvenance::InviteOnly,
                    ),
                ],
            ),
            (
                "relay dup",
                vec![
                    StagedWay::Relay("https://relay.example.com".to_owned()),
                    StagedWay::Relay("https://relay.example.com".to_owned()),
                ],
            ),
            (
                "wsl dup",
                vec![StagedWay::Wsl { port: 4096 }, StagedWay::Wsl { port: 4096 }],
            ),
        ];

        for (label, ways) in duplicate_sets {
            assert_eq!(
                encode_staged_invite_v2(&sample_staged(ways)),
                Err(InviteEncodeError::DuplicateWay),
                "encode must reject {label}"
            );
        }

        // Decode-side duplicate checks (including case/IDNA, mapped IPv4, and
        // TCP + dual within the same origin).
        let decode_dup_records: Vec<(&str, Vec<u8>)> = vec![
            (
                "decode persistent case dup",
                [
                    &[WAY_TYPE_CONFIGURED_HOSTNAME, 13][..],
                    b"Box.Example",
                    &7777_u16.to_be_bytes(),
                    &[WAY_TYPE_CONFIGURED_HOSTNAME, 13],
                    b"box.example",
                    &7777_u16.to_be_bytes(),
                ]
                .concat(),
            ),
            (
                "decode invite-only IDNA dup",
                [
                    &[WAY_TYPE_INVITE_ONLY_HOSTNAME, 15][..],
                    "Büro.Example".as_bytes(),
                    &7777_u16.to_be_bytes(),
                    &[WAY_TYPE_INVITE_ONLY_HOSTNAME, 21],
                    b"xn--bro-hoa.example",
                    &7777_u16.to_be_bytes(),
                ]
                .concat(),
            ),
            (
                "decode auto equal-port dual dup",
                [
                    &[WAY_TYPE_DUAL_IPV4, 8, 192, 0, 2, 10][..],
                    &7777_u16.to_be_bytes(),
                    &7777_u16.to_be_bytes(),
                    &[WAY_TYPE_DUAL_IPV4, 8, 192, 0, 2, 10],
                    &7777_u16.to_be_bytes(),
                    &7777_u16.to_be_bytes(),
                ]
                .concat(),
            ),
            (
                "decode manual mapped ipv4 + ipv4",
                [
                    &[WAY_TYPE_MANUAL_IPV6, 18][..],
                    &"::ffff:192.0.2.10".parse::<Ipv6Addr>().unwrap().octets(),
                    &7777_u16.to_be_bytes(),
                    &[WAY_TYPE_MANUAL_IPV4, 6, 192, 0, 2, 10],
                    &7777_u16.to_be_bytes(),
                ]
                .concat(),
            ),
        ];
        for (label, recs) in decode_dup_records {
            let mut raw = raw_header("workstation");
            raw.extend_from_slice(&recs);
            assert_eq!(
                decode_staged_invite_v2_binary(&raw).unwrap_err().kind(),
                InviteErrorKind::Malformed,
                "{label}"
            );
        }

        // Distinct effective ports (TCP-only vs TCP+UDP, or different UDP ports)
        // for the same destination+TCP within one origin are distinct per
        // DirectPorts / StagedOffer::build (#506, Spec #1168) and round-trip.
        let distinct_effective_ports = sample_staged(vec![
            auto_ip("192.0.2.10", 7777, None),
            auto_ip("192.0.2.10", 7777, Some(7777)),
            auto_ip("192.0.2.10", 7777, Some(8443)),
            host_way("Box.Example", 7777, None, HostnameProvenance::Persistent),
            host_way(
                "box.example",
                7777,
                Some(8443),
                HostnameProvenance::Persistent,
            ),
            host_way(
                "Box.Example",
                7777,
                Some(9443),
                HostnameProvenance::Persistent,
            ),
        ]);
        let distinct_encoded = encode_staged_invite_v2(&distinct_effective_ports).unwrap();
        assert_eq!(
            parse_staged_invite_v2(&distinct_encoded).unwrap(),
            distinct_effective_ports
        );

        // Cross-origin overlaps + relative vs absolute hostnames + equal dual
        // ports all survive independently and deduplicate for dialling!
        let rich = sample_staged(vec![
            auto_ip("192.168.1.20", 7777, None),
            manual_ip("192.168.1.20", 7777, None),
            auto_ip("2001:db8::1", 7777, Some(7777)),
            manual_ip("2001:db8::1", 7777, Some(7777)),
            auto_ip("198.51.100.20", 7777, Some(7777)),
            manual_ip("198.51.100.20", 7777, None),
            host_way("Büro.Example", 7777, None, HostnameProvenance::Persistent),
            host_way(
                "xn--bro-hoa.example",
                7777,
                None,
                HostnameProvenance::InviteOnly,
            ),
            host_way("Büro.Example.", 7777, None, HostnameProvenance::Persistent),
            StagedWay::Wsl { port: 4096 },
            StagedWay::Relay("https://relay.example.com".to_owned()),
        ]);

        let encoded = encode_staged_invite_v2(&rich).unwrap();
        let decoded = parse_staged_invite_v2(&encoded).unwrap();
        assert_eq!(decoded, rich);

        // Dial plan puts WSL first, dials each matching endpoint ONCE, keeps
        // relative and absolute hostnames distinct, and keeps dual vs TCP-only
        // distinct.
        let dial_plan = decoded.dial_plan(DirectAddressPolicy::STANDARD);
        assert_eq!(dial_plan.len(), 8);
        assert_eq!(dial_plan[0], StagedWay::Wsl { port: 4096 });
        assert_eq!(dial_plan[1], auto_ip("192.168.1.20", 7777, None));
        assert_eq!(dial_plan[2], auto_ip("2001:db8::1", 7777, Some(7777)));
        assert_eq!(dial_plan[3], auto_ip("198.51.100.20", 7777, Some(7777)));
        assert_eq!(dial_plan[4], manual_ip("198.51.100.20", 7777, None));
        assert_eq!(
            dial_plan[5],
            host_way("Büro.Example", 7777, None, HostnameProvenance::Persistent)
        );
        assert_eq!(
            dial_plan[6],
            host_way("Büro.Example.", 7777, None, HostnameProvenance::Persistent)
        );
        assert_eq!(
            dial_plan[7],
            StagedWay::Relay("https://relay.example.com".to_owned())
        );
    }

    #[test]
    fn staged_category_limits_and_32_kib_ceiling_reject_overflow_without_truncating() {
        // Exactly 64 IPs (32 automatic + 32 manual) + 16 hostnames (8 persistent
        // + 8 invite-only) + 16 relays + 1 WSL = 97 ways succeeds cleanly.
        let mut full_ways = Vec::new();
        for i in 0..32u16 {
            full_ways.push(auto_ip(&format!("198.51.100.{}", i + 1), 7000 + i, None));
            full_ways.push(manual_ip(
                &format!("2001:db8::{:x}", i + 1),
                8000 + i,
                Some(8000 + i),
            ));
        }
        for i in 0..8u16 {
            full_ways.push(host_way(
                &format!("auto-{i}.example"),
                7777,
                None,
                HostnameProvenance::Persistent,
            ));
            full_ways.push(host_way(
                &format!("manual-{i}.example"),
                8443,
                Some(8443),
                HostnameProvenance::InviteOnly,
            ));
        }
        for i in 0..MAX_RELAYS {
            full_ways.push(StagedWay::Relay(format!("https://relay-{i}.example.com")));
        }
        full_ways.push(StagedWay::Wsl { port: 4096 });
        assert_eq!(
            full_ways.len(),
            MAX_DIRECT_ADDRESSES + MAX_DIRECT_HOSTNAMES + MAX_RELAYS + MAX_WSL_WAYS
        );

        let full_invite = sample_staged(full_ways.clone());
        let encoded = encode_staged_invite_v2(&full_invite).unwrap();
        assert!(encoded.len() <= MAX_INVITE_ENCODED_BYTES);
        let decoded = parse_staged_invite_v2(&encoded).unwrap();
        assert_eq!(decoded, full_invite);

        // Overflow each category by 1 on BOTH encode and raw binary decode.
        // 1. 65 IPs (64 + 1 manual)
        let mut over_ips = full_ways.clone();
        over_ips.push(manual_ip("203.0.113.99", 9999, None));
        assert_eq!(
            encode_staged_invite_v2(&sample_staged(over_ips)),
            Err(InviteEncodeError::TooManyWays(WayLimitOverflow {
                kind: WayLimitKind::DirectAddresses,
                count: MAX_DIRECT_ADDRESSES + 1,
                limit: MAX_DIRECT_ADDRESSES,
            }))
        );
        let mut raw_over_ips = encode_staged_invite_v2_binary(&full_invite).unwrap();
        raw_over_ips.extend_from_slice(&[WAY_TYPE_MANUAL_IPV4, 6, 203, 0, 113, 99, 0x27, 0x0f]);
        let dec_err = decode_staged_invite_v2_binary(&raw_over_ips).unwrap_err();
        assert_eq!(dec_err.kind(), InviteErrorKind::Malformed);
        assert_eq!(
            dec_err.way_limit_exceeded(),
            Some(WayLimitOverflow {
                kind: WayLimitKind::DirectAddresses,
                count: MAX_DIRECT_ADDRESSES + 1,
                limit: MAX_DIRECT_ADDRESSES,
            })
        );
        // Reader-facing decode error must NOT tell the reader to pass issuer CLI flags.
        assert!(
            !dec_err.message().contains("--no-addresses"),
            "reader decode error must not suggest issuer flags: {}",
            dec_err.message()
        );
        // Issuer-facing encode errors include actionable remedies (including WSL and 32 KiB).
        let wsl_overflow = WayLimitOverflow {
            kind: WayLimitKind::Wsl,
            count: 2,
            limit: 1,
        };
        assert!(wsl_overflow.to_string().contains("at most one WSL way"));
        let too_large_msg = InviteEncodeError::TooLarge {
            encoded_bytes: 32_769,
            max_bytes: MAX_INVITE_ENCODED_BYTES,
        }
        .to_string();
        assert!(
            too_large_msg.contains("remove extra"),
            "TooLarge error must include an actionable remedy: {too_large_msg}"
        );

        // 2. 17 hostnames
        let mut over_hosts = full_ways.clone();
        over_hosts.push(host_way(
            "extra.example",
            7777,
            None,
            HostnameProvenance::InviteOnly,
        ));
        assert_eq!(
            encode_staged_invite_v2(&sample_staged(over_hosts)),
            Err(InviteEncodeError::TooManyWays(WayLimitOverflow {
                kind: WayLimitKind::Hostnames,
                count: MAX_DIRECT_HOSTNAMES + 1,
                limit: MAX_DIRECT_HOSTNAMES,
            }))
        );
        let mut raw_over_hosts = encode_staged_invite_v2_binary(&full_invite).unwrap();
        raw_over_hosts.push(WAY_TYPE_INVITE_ONLY_HOSTNAME);
        raw_over_hosts.push(15);
        raw_over_hosts.extend_from_slice(b"extra.example");
        raw_over_hosts.extend_from_slice(&7777_u16.to_be_bytes());
        assert_eq!(
            decode_staged_invite_v2_binary(&raw_over_hosts)
                .unwrap_err()
                .way_limit_exceeded(),
            Some(WayLimitOverflow {
                kind: WayLimitKind::Hostnames,
                count: MAX_DIRECT_HOSTNAMES + 1,
                limit: MAX_DIRECT_HOSTNAMES,
            })
        );

        // 3. 17 relays
        let mut over_relays = full_ways.clone();
        over_relays.push(StagedWay::Relay(
            "https://relay-extra.example.com".to_owned(),
        ));
        assert_eq!(
            encode_staged_invite_v2(&sample_staged(over_relays)),
            Err(InviteEncodeError::TooManyWays(WayLimitOverflow {
                kind: WayLimitKind::Relays,
                count: MAX_RELAYS + 1,
                limit: MAX_RELAYS,
            }))
        );
        let mut raw_over_relays = encode_staged_invite_v2_binary(&full_invite).unwrap();
        let extra_relay = b"relay-extra.example.com";
        raw_over_relays.push(WAY_TYPE_HTTPS_RELAY);
        raw_over_relays.push(u8::try_from(extra_relay.len()).unwrap());
        raw_over_relays.extend_from_slice(extra_relay);
        assert_eq!(
            decode_staged_invite_v2_binary(&raw_over_relays)
                .unwrap_err()
                .way_limit_exceeded(),
            Some(WayLimitOverflow {
                kind: WayLimitKind::Relays,
                count: MAX_RELAYS + 1,
                limit: MAX_RELAYS,
            })
        );

        // 4. 2 WSL ways (distinct ports)
        let mut over_wsl = full_ways.clone();
        over_wsl.push(StagedWay::Wsl { port: 4097 });
        assert_eq!(
            encode_staged_invite_v2(&sample_staged(over_wsl)),
            Err(InviteEncodeError::TooManyWays(WayLimitOverflow {
                kind: WayLimitKind::Wsl,
                count: MAX_WSL_WAYS + 1,
                limit: MAX_WSL_WAYS,
            }))
        );
        let mut raw_over_wsl = encode_staged_invite_v2_binary(&full_invite).unwrap();
        raw_over_wsl.push(WAY_TYPE_WSL);
        raw_over_wsl.push(4);
        raw_over_wsl.extend_from_slice(&4097_u32.to_be_bytes());
        assert_eq!(
            decode_staged_invite_v2_binary(&raw_over_wsl)
                .unwrap_err()
                .way_limit_exceeded(),
            Some(WayLimitOverflow {
                kind: WayLimitKind::Wsl,
                count: MAX_WSL_WAYS + 1,
                limit: MAX_WSL_WAYS,
            })
        );

        // 5. Full 97 ways + well-framed unknown record still succeeds (unknowns skipped).
        let mut with_unknown = encode_staged_invite_v2_binary(&full_invite).unwrap();
        with_unknown.extend_from_slice(&[16, 4, 0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(
            decode_staged_invite_v2_binary(&with_unknown).unwrap(),
            full_invite
        );

        // 6. Within category counts (16 relays) but exceeding 32 KiB encoded -> TooLarge.
        let huge_relays: Vec<StagedWay> = (0..MAX_RELAYS)
            .map(|i| {
                StagedWay::Relay(format!(
                    "https://relay-{i}.example.com/{}",
                    "p".repeat(1_400)
                ))
            })
            .collect();
        assert!(matches!(
            encode_staged_invite_v2(&sample_staged(huge_relays)),
            Err(InviteEncodeError::TooLarge {
                encoded_bytes,
                max_bytes: MAX_INVITE_ENCODED_BYTES,
            }) if encoded_bytes > MAX_INVITE_ENCODED_BYTES
        ));

        // 7. Binary decode rejects MAX_INVITE_BINARY_BYTES + 1.
        let over_bin = vec![0u8; MAX_INVITE_BINARY_BYTES + 1];
        assert_eq!(
            decode_staged_invite_v2_binary(&over_bin)
                .unwrap_err()
                .kind(),
            InviteErrorKind::Malformed
        );

        // 8. Secret token is redacted in StagedInviteV2 Debug output.
        let token_hex = encode_hex(full_invite.token.as_bytes());
        let token_b32 = test_base32_encode(full_invite.token.as_bytes());
        let debug_str = format!("{full_invite:?}");
        assert!(!debug_str.contains(&token_hex));
        assert!(!debug_str.contains(&token_b32[..16]));
        assert!(!debug_str.contains(&encoded.0));
        let _ = (
            INVITE_V2_PREFIX,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1),
        );
    }
}
