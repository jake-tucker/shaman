use super::*;

const RELAY: &str = include_str!("../fixtures/relay.jsonl");
const SERVER: &str = include_str!("../fixtures/server.jsonl");

#[test]
fn every_control_frame_has_a_stable_direction_and_encoding() {
    for line in SERVER.lines() {
        let frame = S::decode(line).unwrap();
        assert_eq!(frame.encode().unwrap(), line);
        if !matches!(frame, S::Ping { .. } | S::Pong { .. } | S::Withdraw { .. }) {
            assert!(R::decode(line).is_err());
        }
    }
    for line in RELAY.lines() {
        let frame = R::decode(line).unwrap();
        assert_eq!(frame.encode().unwrap(), line);
        if !matches!(frame, R::Ping { .. } | R::Pong { .. } | R::Withdraw { .. }) {
            assert!(S::decode(line).is_err());
        }
    }
}

#[test]
fn both_cutover_directions_refuse_before_interpreting_identity() {
    assert_eq!(shaman_relay_protocol::SPOKEN, &[Version::Unstable(3)]);
    let old = r#"{"type":"hello","versions":["unstable-2"],"key":"AQ"}"#;
    let new = r#"{"type":"hello","versions":["unstable-3"],"key":"AQ","packets":true}"#;
    let error = Challenge::issue(ADDRESS, None, &S::decode(old).unwrap(), true)
        .err()
        .unwrap();
    let v2::ServerMessage::Hello { versions, .. } = serde_json::from_str(new).unwrap() else {
        panic!()
    };
    let behind = v2::agree(&versions, &[Version::Unstable(2)]).unwrap_err();
    let lines: Vec<_> = RELAY.lines().rev().take(2).collect();
    let old_refusal = v2::RelayMessage::Refused {
        refusal: Refusal::VersionNotSupported {
            versions: [Version::Unstable(2)].to_vec(),
            behind,
        },
        message: "Update the relay.".into(),
    };
    assert_eq!(serde_json::to_string(&old_refusal).unwrap(), lines[0]);
    assert!(matches!(
        R::decode(lines[0]),
        Ok(R::Refused {
            refusal: Refusal::VersionNotSupported {
                behind: Side::Relay,
                ..
            },
            ..
        })
    ));
    assert_eq!(
        R::Refused {
            refusal: error,
            message: "Update Shaman.".into()
        }
        .encode()
        .unwrap(),
        lines[1]
    );
    assert!(matches!(
        serde_json::from_str::<v2::RelayMessage>(lines[1]),
        Ok(v2::RelayMessage::Refused {
            refusal: Refusal::VersionNotSupported {
                behind: Side::Server,
                ..
            },
            ..
        })
    ));
}

#[test]
fn malformed_unknown_and_oversized_frames_never_become_commands() {
    for line in [
        r#"{"type":"packet_accept","join":"AA"}"#,
        r#"{"type":"packet_accept","join":"!"}"#,
        r#"{"type":"packet_join","server":"aa"}"#,
        r#"{"type":"packet_join","server":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
        r#"{"type":"hello","versions":[],"key":"AQ","packets":1}"#,
        r#"{"type":"packet_wait","type":"wait"}"#,
        r#"{"type":"offer","formats":[1,1]}"#,
        r#"{"type":"offer","formats":[256]}"#,
        r#"{"type":"offer","formats":[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16]}"#,
        r#"{"type":"rekey","serial":0}"#,
        r#"{"type":"future"}"#,
    ] {
        assert!(S::decode(line).is_err(), "{line}")
    }
    assert!(R::decode(r#"{"type":"challenge","version":"unstable-03","nonce":"AA","relay":"https://relay.example"}"#).is_err());
    assert!(R::decode(r#"{"type":"packet_reach","join":"AA"}"#).is_err());
    assert!(R::decode(r#"{"type":"future"}"#).is_err());
    assert!(matches!(
        S::decode(r#"{"type":"packet_wait","future":true}"#),
        Ok(S::PacketWait)
    ));
    assert!(matches!(
        R::decode(r#"{"type":"packet_refused","reason":"future"}"#),
        Ok(R::PacketRefused {
            reason: PacketRefusal::Unrecognized
        })
    ));
    let too_long = " ".repeat(shaman_relay_protocol::MAX_MESSAGE_LEN);
    assert!(S::decode(&(too_long.clone() + r#"{"type":"wait"}"#)).is_err());
    assert!(S::BeginLogin { hostname: too_long }.encode().is_err());
}

#[test]
fn captured_signatures_verify_only_for_the_pinned_transcript() {
    let mut lines = include_str!("../fixtures/proofs.jsonl").lines();
    for signer in all_deterministic_signers([17; 32]) {
        let hello = lines.next().unwrap();
        let proof = lines.next().unwrap();
        assert_eq!(
            Opening::start(&signer, ADDRESS, true).1.encode().unwrap(),
            hello
        );
        let S::Proof { signature } = S::decode(proof).unwrap() else {
            panic!()
        };
        let id = signer.identity();
        id.verify(
            &proof_message(VERSION, ADDRESS, &NONCE, id).unwrap(),
            &signature.0,
        )
        .unwrap();
        for other in [
            {
                let mut legacy = proof_message(VERSION, ADDRESS, &NONCE, id).unwrap();
                legacy[v2::PROOF_CONTEXT.len() + 4 + "unstable-".len()] = b'2';
                legacy
            },
            proof_message(VERSION, "https://other.example", &NONCE, id).unwrap(),
            proof_message(VERSION, ADDRESS, &[0; 32], id).unwrap(),
            proof_message(
                VERSION,
                ADDRESS,
                &NONCE,
                all_deterministic_signers([18; 32])[0].identity(),
            )
            .unwrap(),
        ] {
            assert!(id.verify(&other, &signature.0).is_err())
        }
    }
    assert!(lines.next().is_none());
}

#[test]
fn unsupported_protocol_takes_precedence_over_an_oversized_identity() {
    let hello = |version| {
        let text = serde_json::to_string(&S::Hello {
            versions: vec![version],
            identity: Bytes(vec![0; v2::MAX_IDENTITY_LEN + 1]),
            packets: false,
        })
        .unwrap();
        Challenge::issue(ADDRESS, None, &S::decode(&text).unwrap(), true)
            .err()
            .unwrap()
    };
    assert_eq!(
        hello(Version::Unstable(2)),
        Refusal::VersionNotSupported {
            versions: SPOKEN.to_vec(),
            behind: Side::Server,
        }
    );
    assert_eq!(hello(VERSION), Refusal::UnsupportedKey);
}

#[test]
fn malformed_credentials_never_reach_negotiation() {
    use serde_json::json;
    let line = RELAY
        .lines()
        .find(|line| line.starts_with(r#"{"type":"credentials","#))
        .unwrap();
    let frame: serde_json::Value = serde_json::from_str(line).unwrap();
    // Four legal labels whose separators bring the name to 254 bytes.
    let long_host = "a".repeat(62) + &format!(".{}", "b".repeat(63)).repeat(3);
    for (field, value) in [
        ("to_relay", frame["grant"]["to_endpoint"].clone()),
        ("host", json!("bad..example")),
        ("host", json!("-bad.example")),
        ("host", json!("bad.example:443")),
        ("host", json!(long_host)),
        ("port", json!(0)),
        ("serial", json!(0)),
        ("expires_unix_seconds", json!(0)),
        ("route", json!(Token([0; 10]))),
        ("route", json!(Token([0; 12]))),
    ] {
        let mut bad = frame.clone();
        bad["grant"][field] = value;
        assert!(R::decode(&bad.to_string()).is_err(), "{field}");
    }
}
