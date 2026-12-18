use shaman_identity::testing::all_deterministic_signers;
use shaman_relay_protocol::{v2, v3::*};

const ADDRESS: &str = "https://relay.example";
const NONCE: [u8; 32] = [0x42; 32];

#[test]
fn each_strategy_signs_the_complete_unstable_three_transcript() {
    for signer in all_deterministic_signers([17; 32]) {
        let identity = signer.identity();
        let mut expected = b"shaman-relay identity proof\0\0\0\0\x0aunstable-3\0\0\0\x15https://relay.example\0\0\0\x20".to_vec();
        expected.extend(NONCE);
        expected.extend(
            u32::try_from(identity.as_bytes().len())
                .unwrap()
                .to_be_bytes(),
        );
        expected.extend(identity.as_bytes());
        assert_eq!(
            proof_message(VERSION, ADDRESS, &NONCE, identity).unwrap(),
            expected
        );
        assert!(proof_message(Version::Unstable(2), ADDRESS, &NONCE, identity).is_err());
        assert!(proof_message(VERSION, "https://relay.example/", &NONCE, identity).is_err());
        assert!(proof_message(VERSION, ADDRESS, &NONCE[1..], identity).is_err());
    }
}

use futures_executor::block_on;
use shaman_identity::{IdentitySigner, SignContext};

fn open(signer: &IdentitySigner, offered: bool, enabled: bool) -> (Control, Control) {
    open_with_login(
        signer,
        offered,
        enabled,
        Some(Account {
            provider: "test".into(),
            username: "fixture".into(),
        }),
    )
}

fn open_with_login(
    signer: &IdentitySigner,
    offered: bool,
    enabled: bool,
    login: Option<Account>,
) -> (Control, Control) {
    let (opening, hello) = Opening::start(signer, ADDRESS, offered);
    let (issued, challenge) = Challenge::issue(
        ADDRESS,
        Some(&signer.fingerprint().to_hex()),
        &hello,
        enabled,
    )
    .unwrap();
    let (pending, proof) = block_on(opening.answer(&challenge, &SignContext::local())).unwrap();
    let verified = issued.verify(&proof).unwrap();
    assert_eq!(verified.identity(), signer.identity());
    let (relay, proven) = verified.proven(login);
    let endpoint = pending.finish(&proven).unwrap();
    (endpoint, relay)
}

#[test]
fn packet_support_requires_an_offer_and_confirmation_on_each_proven_socket() {
    for (offered, enabled) in [(true, true), (true, false), (false, true), (false, false)] {
        let signer = &all_deterministic_signers([11; 32])[0];
        let (endpoint, relay) = open(signer, offered, enabled);
        for mut side in [endpoint, relay] {
            assert_eq!(side.packets(), offered && enabled);
            if !side.packets() {
                assert!(side.server(&S::PacketWait).is_err());
                assert!(
                    side.server(&S::PacketJoin {
                        server: signer.fingerprint()
                    })
                    .is_err()
                );
                assert!(
                    side.server(&S::PacketAccept {
                        join: Token([3; 32])
                    })
                    .is_err()
                );
                side.server(&S::Wait).unwrap();
            }
        }
    }
}

use RelayMessage as R;
use ServerMessage as S;

#[test]
fn only_a_fresh_proven_target_can_spend_the_reach_once() {
    let [a, b, ..] = all_deterministic_signers([9; 32]);
    let (_, mut wait) = open(&b, true, true);
    let (_, mut caller) = open(&a, true, true);
    let (_, mut accept) = open(&b, true, true);
    let (_, mut wrong) = open(&a, true, true);
    caller
        .server(&S::PacketJoin {
            server: b.fingerprint(),
        })
        .unwrap();
    wait.server(&S::PacketWait).unwrap();
    assert!(caller.reach(&wait).is_err());
    wait.relay(&R::PacketWaiting).unwrap();
    let reach = caller.reach(&wait).unwrap();
    wait.relay(&reach).unwrap();
    let R::PacketReach { join } = reach else {
        panic!()
    };
    let take = S::PacketAccept { join };
    assert!(wait.server(&take).is_err());
    wrong.server(&take).unwrap();
    assert!(caller.accept(&mut wrong).is_err());
    accept.server(&take).unwrap();
    caller.accept(&mut accept).unwrap();
    assert!(caller.accept(&mut accept).is_err());
    assert!(caller.reach(&wait).is_err());
}

#[test]
fn phase_three_ignores_remote_formats_and_never_issues_keys() {
    let [a, ..] = all_deterministic_signers([7; 32]);
    let (mut endpoint, mut relay, _) = joined(&a);
    let unknown = Formats::try_from(vec![254, 255]).unwrap();
    assert!(
        endpoint
            .server(&S::Offer {
                formats: unknown.clone()
            })
            .is_err()
    );
    endpoint
        .server(&S::Offer {
            formats: Formats::default(),
        })
        .unwrap();
    relay
        .server(&S::Offer {
            formats: unknown.clone(),
        })
        .unwrap();
    assert!(
        endpoint
            .relay(&R::Select {
                formats: unknown.clone(),
                selected: Some(254)
            })
            .is_err()
    );
    endpoint
        .relay(&R::Select {
            formats: unknown,
            selected: None,
        })
        .unwrap();
    relay
        .relay(&R::Select {
            formats: Formats::default(),
            selected: None,
        })
        .unwrap();
    for side in [endpoint, relay] {
        assert_eq!(side.selected(), None);
        assert!(side.permits_binary(1200));
        assert!(!side.permits_binary(1201));
    }
}

#[path = "relay_control/wire.rs"]
mod wire;

fn joined(a: &IdentitySigner) -> (Control, Control, Recovery) {
    let ((client, caller, recovery), _) = both_legs(a);
    (client, caller, recovery)
}

type JoinedLeg = (Control, Control, Recovery);

fn both_legs(a: &IdentitySigner) -> (JoinedLeg, JoinedLeg) {
    let b = &all_deterministic_signers([40; 32])[1];
    let (mut client, mut caller) = open(a, true, true);
    let (_, mut wait) = open(b, true, true);
    let (mut serving, mut accept) = open(b, true, true);
    wait.server(&S::PacketWait).unwrap();
    wait.relay(&R::PacketWaiting).unwrap();
    for c in [&mut client, &mut caller] {
        c.server(&S::PacketJoin {
            server: b.fingerprint(),
        })
        .unwrap();
        assert!(!c.permits_binary(1));
    }
    let R::PacketReach { join } = caller.reach(&wait).unwrap() else {
        panic!()
    };
    for c in [&mut serving, &mut accept] {
        c.server(&S::PacketAccept { join }).unwrap();
    }
    let (outgoing, incoming) = caller.accept(&mut accept).unwrap();
    for c in [&mut client, &mut caller] {
        assert!(c.relay(&incoming).is_err());
        c.relay(&outgoing).unwrap();
    }
    for c in [&mut serving, &mut accept] {
        assert!(c.relay(&outgoing).is_err());
        c.relay(&incoming).unwrap();
    }
    let (R::PacketJoined { recovery }, R::PacketJoined { recovery: other }) = (outgoing, incoming)
    else {
        panic!()
    };
    assert!(recovery.association == other.association && recovery.credential != other.credential);
    ((client, caller, recovery), (serving, accept, other))
}

#[test]
fn recovery_requires_the_lost_owner_and_a_fresh_socket_and_rotates_once() {
    use std::time::{Duration, Instant};
    let [a, b, ..] = all_deterministic_signers([4; 32]);
    let (_, mut owner, old) = joined(&a);
    let now = Instant::now();
    let request = S::PacketRecover { recovery: old };
    let (mut client, mut replacement) = open(&a, true, true);
    let (_, mut wrong) = open(&b, true, true);
    for c in [&mut client, &mut replacement, &mut wrong] {
        c.server(&request).unwrap();
        assert!(c.relay(&R::PacketRecovered { recovery: old }).is_err());
    }
    assert!(owner.replace(&mut replacement, now).is_err());
    owner.lost(now + Duration::from_secs(15)).unwrap();
    assert!(!owner.permits_binary(1));
    assert!(owner.replace(&mut wrong, now).is_err());
    let rotated = owner
        .replace(&mut replacement, now + Duration::from_millis(14999))
        .unwrap();
    for c in [&mut client, &mut replacement] {
        c.relay(&rotated).unwrap();
        assert!(c.permits_binary(1));
        assert!(c.relay(&rotated).is_err());
    }
    let (_, mut replay) = open(&a, true, true);
    replay.server(&request).unwrap();
    assert!(owner.replace(&mut replay, now).is_err());
    replacement.lost(now).unwrap();
    assert!(replacement.replace(&mut replay, now).is_err());
}

#[test]
fn byte_wait_and_join_have_no_packet_transitions() {
    let [a, b, ..] = all_deterministic_signers([6; 32]);
    let join = Token([3; 32]);
    let (client, relay) = open(&b, true, true);
    for mut wait in [client, relay] {
        wait.server(&S::Wait).unwrap();
        assert!(wait.relay(&R::PacketWaiting).is_err());
        wait.relay(&R::Waiting).unwrap();
        assert!(wait.relay(&R::PacketReach { join }).is_err());
        wait.relay(&R::Reach { join }).unwrap();
        assert!(wait.server(&S::Accept { join }).is_err());
    }
    for (who, request) in [
        (
            &a,
            S::Join {
                server: b.fingerprint(),
            },
        ),
        (&b, S::Accept { join }),
    ] {
        let (client, relay) = open(who, false, false);
        for mut side in [client, relay] {
            side.server(&request).unwrap();
            assert!(!side.permits_binary(1));
            side.relay(&R::Joined).unwrap();
            assert!(side.permits_binary(1201));
            assert!(side.server(&S::PacketRelease).is_err());
            assert!(side.relay(&R::Ping { id: 3 }).is_err());
        }
    }
}

#[test]
fn login_listing_and_forget_keep_the_byte_wire_and_fresh_accept_rule() {
    let [a, ..] = all_deterministic_signers([8; 32]);
    let (client, relay) = open(&a, true, true);
    for mut side in [client, relay] {
        side.server(&S::ListLogins).unwrap();
        side.relay(&R::Refused {
            refusal: Refusal::LoginNeeded,
            message: String::new(),
        })
        .unwrap();
        assert_eq!(side.server(&S::Wait), Err(Refusal::LoginNeeded));
        side.server(&S::BeginLogin {
            hostname: "fixture".into(),
        })
        .unwrap();
        side.relay(&R::LoginStarted {
            verification_uri: "https://login.example".into(),
            user_code: "fixture".into(),
            expires_in_seconds: 60,
        })
        .unwrap();
        side.relay(&R::LoginDone {
            account: Account {
                provider: "test".into(),
                username: "fixture".into(),
            },
        })
        .unwrap();
        side.server(&S::ListLogins).unwrap();
        let reply=R::decode(r#"{"type":"logins","logins":[null,{"fingerprint":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}"#).unwrap();
        assert!(matches!(&reply,R::Logins{logins,cut_short:false} if logins.len()==1));
        side.relay(&reply).unwrap();
        assert!(
            side.server(&S::PacketAccept {
                join: Token([4; 32])
            })
            .is_err()
        );
        side.server(&S::Forget).unwrap();
        side.relay(&R::Forgotten).unwrap();
        assert!(side.server(&S::Wait).is_err());
    }
}

#[test]
fn packet_refusal_and_release_are_terminal_and_liveness_is_directional() {
    let [a, ..] = all_deterministic_signers([5; 32]);
    let (client, relay, _) = joined(&a);
    for mut c in [client, relay] {
        assert!(!c.permits_binary(0));
        c.server(&S::Ping { id: 1 }).unwrap();
        c.relay(&R::Ping { id: 2 }).unwrap();
        assert!(c.server(&S::Ping { id: 3 }).is_err());
        assert!(c.server(&S::Pong { id: 1 }).is_err());
        c.server(&S::Pong { id: 2 }).unwrap();
        c.relay(&R::Pong { id: 1 }).unwrap();
        assert!(c.relay(&R::Pong { id: 1 }).is_err());
        c.server(&S::PacketRelease).unwrap();
        assert!(!c.permits_binary(1));
        assert!(c.lost(std::time::Instant::now()).is_err());
        c.relay(&R::PacketClosed {
            reason: CloseReason::Released,
        })
        .unwrap();
        assert!(c.server(&S::Ping { id: 4 }).is_err());
    }
    let (client, relay) = open(&a, true, true);
    for mut c in [client, relay] {
        c.server(&S::PacketWait).unwrap();
        assert!(
            c.relay(&R::PacketReach {
                join: Token([1; 32])
            })
            .is_err()
        );
        c.relay(&R::PacketRefused {
            reason: PacketRefusal::Disabled,
        })
        .unwrap();
        assert!(c.relay(&R::PacketWaiting).is_err());
        assert!(c.server(&S::Wait).is_err());
    }
}

#[test]
fn challenge_checks_the_last_pin_byte_before_proof_and_never_reuses_a_nonce() {
    let [a, ..] = all_deterministic_signers([44; 32]);
    let (opening, hello) = Opening::start(&a, ADDRESS, true);
    let pin = a.fingerprint().to_hex();
    let mut changed = *a.fingerprint().as_bytes();
    changed[31] ^= 1;
    for header in [
        None,
        Some(&pin[..62]),
        Some(&Fingerprint::from_bytes(changed).to_hex()),
        Some(&pin.to_uppercase()),
    ] {
        assert!(matches!(
            Challenge::issue(ADDRESS, header, &hello, true),
            Err(Refusal::Unexpected)
        ));
    }
    let issue = || Challenge::issue(ADDRESS, Some(&pin), &hello, true).unwrap();
    let (first, challenge) = issue();
    let (second, other) = issue();
    assert!(challenge != other);
    let (_, proof) = block_on(opening.answer(&challenge, &SignContext::local())).unwrap();
    assert!(matches!(second.verify(&proof), Err(Refusal::WrongProof)));
    first.verify(&proof).unwrap();
    for (version, relay, nonce) in [
        (VERSION, "https://other.example", 32),
        (Version::Unstable(2), ADDRESS, 32),
        (VERSION, ADDRESS, 31),
    ] {
        let (opening, _) = Opening::start(&a, ADDRESS, true);
        let invalid = R::Challenge {
            version,
            relay: relay.into(),
            nonce: Bytes(vec![0; nonce]),
        };
        assert!(matches!(
            block_on(opening.answer(&invalid, &SignContext::local())),
            Err(OpeningError::Unexpected)
        ));
    }
    for key in [vec![], vec![1, 255], vec![0; v2::MAX_IDENTITY_LEN + 1]] {
        let bad = S::Hello {
            versions: SPOKEN.to_vec(),
            identity: Bytes(key),
            packets: true,
        };
        assert!(matches!(
            Challenge::issue(ADDRESS, Some(&pin), &bad, true),
            Err(Refusal::UnsupportedKey)
        ));
    }
}

#[test]
fn login_needed_keeps_the_proven_socket_open_for_login() {
    let [signer, ..] = all_deterministic_signers([15; 32]);
    let (endpoint, relay) = open_with_login(&signer, true, true, None);
    for mut leg in [endpoint, relay] {
        for request in [S::ListLogins, S::Wait] {
            assert_eq!(leg.server(&request), Err(Refusal::LoginNeeded));
            leg.relay(&R::Refused {
                refusal: Refusal::LoginNeeded,
                message: String::new(),
            })
            .unwrap();
        }
        leg.server(&S::BeginLogin {
            hostname: "fixture".into(),
        })
        .unwrap();
    }
}

#[test]
fn udp_staging_requires_mutual_opt_in_on_that_socket() {
    let [a, ..] = all_deterministic_signers([7; 32]);
    let (mut endpoint, mut relay, _) = joined(&a);
    for (local, remote, expected) in [
        (false, false, None),
        (true, false, None),
        (false, true, None),
        (true, true, Some(1)),
    ] {
        endpoint.stage_udp(local).unwrap();
        relay.stage_udp(remote).unwrap();
        let offer = S::Offer {
            formats: endpoint.formats(),
        };
        endpoint.server(&offer).unwrap();
        relay.server(&offer).unwrap();
        let S::Offer { formats } = offer else {
            unreachable!()
        };
        let select = relay.selection(&formats);
        relay.relay(&select).unwrap();
        endpoint.relay(&select).unwrap();
        assert_eq!(endpoint.selected(), expected);
        assert_eq!(relay.selected(), expected);
        assert!(endpoint.permits_binary(1200));
    }
}

#[path = "relay_control/udp.rs"]
mod udp;
