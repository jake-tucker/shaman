//! The core pairing with a real Serving Server in process by pasting its
//! Invite, as the phone does: on one side a Server of Shaman's own, Serving
//! on loopback, and on the other nothing but the core in a directory of its
//! own, proving a key the test holds apart from it, as the app holds a
//! phone's.

use std::{
    net::{Ipv6Addr, SocketAddr},
    time::Duration,
};

use shaman::protocol::Way;
use shaman_thin_client::{
    BeginsIn, InviteReading, LandingOrigin, PairingOutcome, ScanWords, TryInstead, WayState,
};

use crate::support::{self, Gate, Phone, ServingServer};

/// The name this phone gives the Serving Server.
const DESK: &str = "desk";

/// An Invite's text, as `read_invite` reads it.
fn readable(reading: InviteReading) -> shaman_thin_client::ReadInvite {
    match reading {
        InviteReading::Readable { invite } => invite,
        InviteReading::Unreadable { message } => panic!("the Invite is unreadable: {message}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_invite_is_read_for_the_confirmation_screen_dialling_nothing() {
    let server = ServingServer::start("thin-read").await;
    let gate = Gate::open(server.serving_address()).await;
    let invite = server.invite(vec![Way::Direct(gate.address())]).await;
    let phone = Phone::new();

    let read = readable(phone.core.read_invite(format!("  {invite}\n")));
    assert_eq!(read.hostname, server.hostname());
    assert_eq!(read.fingerprint, server.fingerprint());
    assert_eq!(read.ways.len(), 1);
    assert_eq!(read.ways[0].address, gate.address().to_string());
    assert_eq!(read.ways[0].note, None);
    assert_eq!(
        read.remote_name,
        server.hostname(),
        "offered from the hostname"
    );
    assert_eq!(read.held, None);
    assert_eq!(read.device_name, "iPhone");

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(gate.dialled(), 0, "nothing is dialled before Pair");
    assert!(server.peers().await.is_empty());
    assert_eq!(phone.landing_origin().await, LandingOrigin::Nowhere);
    phone.shutdown();
    server.shutdown().await;
}

#[test]
fn a_malformed_invite_reads_as_its_parse_error() {
    let phone = Phone::new();
    let InviteReading::Unreadable { message } = phone.core.read_invite("shaman-v2-@@@".to_owned())
    else {
        panic!("a malformed Invite was read");
    };
    assert!(message.contains("Invite"), "{message}");
    let InviteReading::Unreadable { message } = phone.core.read_invite("shaman-v1-@@@".to_owned())
    else {
        panic!("a legacy Invite was read");
    };
    assert_eq!(
        message,
        "Update Shaman on the other machine and create a new invite."
    );
    let InviteReading::Unreadable { message } = phone.core.read_invite("hello".to_owned()) else {
        panic!("a malformed Invite was read");
    };
    assert_eq!(
        message,
        "Invite must start with `shaman-`; was all of it copied?"
    );
    phone.shutdown();
}

/// A scanner stops at the first code that is an Invite, a malformed one or
/// one from a newer Shaman included, so that the confirmation screen says
/// what is wrong with it, and passes over anything else it reads.
#[tokio::test(flavor = "multi_thread")]
async fn a_scanned_code_is_an_invite_by_its_form() {
    let server = ServingServer::start("thin-scan").await;
    let invite = server
        .invite(vec![Way::Direct("192.0.2.7:7791".parse().unwrap())])
        .await;
    let phone = Phone::new();
    for scanned in [
        invite.clone(),
        format!("{invite}\n"),
        "shaman-v1-@@@".to_owned(),
        "shaman-v2-eyJ3IjpbXX0".to_owned(),
    ] {
        assert!(phone.core.is_invite(scanned.clone()), "{scanned:?}");
    }
    for scanned in [
        "https://example.com".to_owned(),
        format!("https://example.com/?invite={invite}"),
        "WIFI:S:home;T:WPA;P:secret;;".to_owned(),
        "shaman".to_owned(),
        String::new(),
    ] {
        assert!(!phone.core.is_invite(scanned.clone()), "{scanned:?}");
    }
    phone.shutdown();
    server.shutdown().await;
}

#[test]
fn where_pairing_begins_says_to_scan_the_servers_code_or_paste_its_invite() {
    let phone = Phone::new();
    assert_eq!(
        phone.core.pairing_prompt(),
        "On the server, run /serve in Shaman and press q to show a QR code, or run `shaman serve \
         invite` to copy the invite, then scan the code or paste the invite here."
    );
    phone.shutdown();
}

#[test]
fn the_scanner_says_what_it_looks_for_and_why_it_cannot_scan() {
    let phone = Phone::new();
    assert_eq!(
        phone.core.scan_words(),
        ScanWords {
            looking: "Looking for a Shaman invite".to_owned(),
            passed_over: "That code is not a Shaman invite".to_owned(),
            camera_refused: "Shaman may not use the camera. Allow it in the Settings app to scan, \
                             or paste the invite."
                .to_owned(),
            no_camera: "This phone has no camera that can scan. Paste the invite instead."
                .to_owned(),
            camera_failed: "The camera stopped scanning. Paste the invite instead.".to_owned(),
        }
    );
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_names_both_sides_stands_the_landing_there_and_survives_a_relaunch() {
    let server = ServingServer::start("thin-pair").await;
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    let phone = Phone::new();

    let paired = phone
        .window
        .confirm_pairing(invite, format!(" {DESK} "), "Pocket".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        }
    );
    let origin = LandingOrigin::Remote {
        name: DESK.to_owned(),
        begins_in: BeginsIn::remote(DESK, None),
    };
    assert_eq!(phone.landing_origin().await, origin);
    let initial = phone.servers().await;
    assert_eq!(initial.remotes.len(), 1);
    assert_eq!(initial.remotes[0].ways[0].state, WayState::NotChecked);
    phone
        .core
        .check_connectivity(initial.remotes[0].remote.clone())
        .await
        .expect("check connectivity");
    let servers = phone
        .servers_until(|servers| {
            servers.remotes.iter().all(|remote| {
                remote
                    .ways
                    .iter()
                    .all(|way| way.state == WayState::Answering)
            })
        })
        .await;
    assert_eq!(servers.remotes.len(), 1);
    let remote = &servers.remotes[0];
    assert_eq!(remote.name, DESK);
    assert_eq!(remote.fingerprint, server.fingerprint());
    assert_eq!(remote.ways.len(), 1);
    assert_eq!(remote.ways[0].state, WayState::Answering);
    assert_eq!(remote.ways[0].words, "answering");
    assert_eq!(
        phone.device().await.name,
        "Pocket",
        "the name chosen is kept"
    );

    let peers = server.peers().await;
    assert_eq!(peers.len(), 1);
    assert_eq!(
        peers[0].name, "Pocket",
        "the phone names itself so to the Server"
    );
    assert_eq!(peers[0].fingerprint, phone.fingerprint());
    assert!(
        server.offers().await.is_empty(),
        "the phone makes no offer to pair back"
    );

    let phone = phone.relaunched();
    assert_eq!(phone.landing_origin().await, origin);
    let relaunched_initial = phone.servers().await;
    assert_eq!(
        relaunched_initial.remotes[0].ways[0].state,
        WayState::NotChecked
    );
    phone
        .core
        .check_connectivity(relaunched_initial.remotes[0].remote.clone())
        .await
        .expect("check relaunched connectivity");
    let servers = phone
        .servers_until(|servers| {
            servers
                .remotes
                .first()
                .is_some_and(|remote| remote.ways[0].state == WayState::Answering)
        })
        .await;
    assert_eq!(servers.remotes.len(), 1);
    assert_eq!(servers.remotes[0].name, DESK);
    assert_eq!(phone.device().await.name, "Pocket");
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_and_relaunch_succeed_with_ml_dsa_65_phone_identity() {
    let server = ServingServer::start("thin-pair-65").await;
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    let phone = Phone::new_ml_dsa_65();

    let paired = phone
        .window
        .confirm_pairing(invite, DESK.to_owned(), "Pocket-65".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        }
    );

    let device = phone.device().await;
    assert_eq!(device.name, "Pocket-65");
    assert_eq!(device.identity_status, "In the Secure Enclave (ML-DSA-65)");
    assert_eq!(device.fingerprint.len(), 64);

    let peers = server.peers().await;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].name, "Pocket-65");
    assert_eq!(peers[0].fingerprint, phone.fingerprint());
    let peer_identity = peers[0]
        .identity
        .as_ref()
        .expect("server records phone ML-DSA-65 identity details");
    assert_eq!(
        peer_identity.strategy,
        shaman::protocol::IdentityStrategyTag::Hardware
    );
    assert_eq!(
        peer_identity.algorithm,
        shaman::protocol::IdentityAlgorithmTag::MlDsa65
    );

    let phone = phone.relaunched();
    let relaunched_device = phone.device().await;
    assert_eq!(relaunched_device.fingerprint, device.fingerprint);
    assert_eq!(
        relaunched_device.identity_status,
        "In the Secure Enclave (ML-DSA-65)"
    );
    let relaunched_initial = phone.servers().await;
    phone
        .core
        .check_connectivity(relaunched_initial.remotes[0].remote.clone())
        .await
        .expect("check ml-dsa-65 connectivity");
    let servers = phone
        .servers_until(|servers| {
            servers
                .remotes
                .first()
                .is_some_and(|remote| remote.ways[0].state == WayState::Answering)
        })
        .await;
    assert_eq!(servers.remotes.len(), 1);
    assert_eq!(servers.remotes[0].name, DESK);

    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_keeps_dialling_until_a_way_answers() {
    let server = ServingServer::start("thin-keeps-dialling").await;
    let gate = Gate::held(server.serving_address()).await;
    let invite = server.invite(vec![Way::Direct(gate.address())]).await;
    let phone = Phone::new();

    let opening = gate.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        opening.open_now();
    });
    let paired = phone
        .window
        .confirm_pairing(invite, DESK.to_owned(), "iPhone".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        },
        "dialled again once the way answered, with no second tap"
    );
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_no_way_answers_fails_offering_to_try_again_and_keeps_nothing() {
    let server = ServingServer::start("thin-unanswered").await;
    let gate = Gate::held(server.serving_address()).await;
    let invite = server.invite(vec![Way::Direct(gate.address())]).await;
    let phone = Phone::new();

    let began = tokio::time::Instant::now();
    let failed = phone
        .window
        .confirm_pairing(invite.clone(), DESK.to_owned(), "Pocket".to_owned())
        .await;
    let PairingOutcome::Failed { message, again } = failed else {
        panic!("paired where no way answered: {failed:?}");
    };
    assert_eq!(again, TryInstead::TryAgain);
    assert!(
        message.starts_with("No way this invite offers answered"),
        "{message}"
    );
    // It dials again only where the next dial would begin in time, so it
    // gives up no more than one wait between dials early.
    let timings = support::timings();
    assert!(
        began.elapsed() >= timings.pairing_keeps_dialling - timings.pairing_redial,
        "kept dialling first"
    );
    assert!(phone.servers().await.remotes.is_empty(), "nothing is kept");
    assert_eq!(phone.landing_origin().await, LandingOrigin::Nowhere);
    assert_eq!(phone.device().await.name, "iPhone", "nor the name");
    assert!(server.peers().await.is_empty());

    // The Invite was never spent, so trying again with it pairs.
    gate.open_now();
    let paired = phone
        .window
        .confirm_pairing(invite, DESK.to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        }
    );
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spent_invite_fails_in_the_servers_words_offering_to_scan_again() {
    let server = ServingServer::start("thin-spent").await;
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    let first = Phone::new();
    assert!(matches!(
        first
            .window
            .confirm_pairing(invite.clone(), DESK.to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));

    let second = Phone::new();
    let failed = second
        .window
        .confirm_pairing(invite, DESK.to_owned(), "iPhone".to_owned())
        .await;
    assert_eq!(
        failed,
        PairingOutcome::Failed {
            message: "Invite has already been spent".to_owned(),
            again: TryInstead::ScanAgain,
        }
    );
    assert!(second.servers().await.remotes.is_empty());
    first.shutdown();
    second.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn names_either_side_would_not_keep_are_refused_beside_them_dialling_nothing() {
    let server = ServingServer::start("thin-names").await;
    let gate = Gate::open(server.serving_address()).await;
    let invite = server.invite(vec![Way::Direct(gate.address())]).await;
    let phone = Phone::new();

    let refused = phone
        .window
        .confirm_pairing(invite.clone(), DESK.to_owned(), "everywhere".to_owned())
        .await;
    assert!(
        matches!(refused, PairingOutcome::DeviceNameRefused { .. }),
        "{refused:?}"
    );
    let refused = phone
        .window
        .confirm_pairing(invite, "  ".to_owned(), "iPhone".to_owned())
        .await;
    assert!(
        matches!(refused, PairingOutcome::RemoteNameRefused { .. }),
        "{refused:?}"
    );
    assert_eq!(gate.dialled(), 0);
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invite_from_a_server_already_held_says_so_and_replaces_its_pairing() {
    let server = ServingServer::start("thin-replace").await;
    let phone = Phone::new();
    let first = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(first, DESK.to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));

    let again = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    let read = readable(phone.core.read_invite(again.clone()));
    assert_eq!(
        read.remote_name, DESK,
        "pre-filled with the name it is held by"
    );
    let held = read.held.expect("says it is held already");
    assert!(held.contains(&format!("as {DESK}")), "{held}");
    assert!(held.contains("replaces"), "{held}");

    let paired = phone
        .window
        .confirm_pairing(again, "studio".to_owned(), "iPhone".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: "studio".to_owned()
        }
    );
    let servers = phone.servers().await;
    assert_eq!(
        servers
            .remotes
            .iter()
            .map(|remote| remote.name.as_str())
            .collect::<Vec<_>>(),
        ["studio"],
        "one Remote for each Server"
    );
    assert_eq!(
        phone.landing_origin().await,
        LandingOrigin::Remote {
            name: "studio".to_owned(),
            begins_in: BeginsIn::remote("studio", None),
        }
    );
    assert_eq!(server.peers().await.len(), 1, "updated in place there");

    // Under the name it was held by, too.
    let third = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(third, "studio".to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    assert_eq!(phone.servers().await.remotes.len(), 1);
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_pairing_with_a_server_already_held_keeps_the_pairing_it_had() {
    let server = ServingServer::start("thin-replace-failed").await;
    let phone = Phone::new();
    let first = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(first, DESK.to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    let gate = Gate::held(server.serving_address()).await;
    let unanswered = server.invite(vec![Way::Direct(gate.address())]).await;

    let failed = phone
        .window
        .confirm_pairing(unanswered, "studio".to_owned(), "iPhone".to_owned())
        .await;
    assert!(
        matches!(failed, PairingOutcome::Failed { .. }),
        "{failed:?}"
    );
    let servers = phone.servers().await;
    assert_eq!(servers.remotes.len(), 1);
    assert_eq!(servers.remotes[0].name, DESK);
    assert_eq!(
        servers.remotes[0].ways[0].address,
        server.serving_address().to_string()
    );
    phone.shutdown();
    server.shutdown().await;
}

fn encode_raw_v2_invite(
    parsed: &shaman_pairing::invite_v2::InviteV2,
    raw_way_records: &[Vec<u8>],
) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut payload = Vec::new();
    payload.extend_from_slice(parsed.serving_pin.as_bytes());
    payload.extend_from_slice(parsed.token.as_bytes());
    payload.push(u8::try_from(parsed.hostname.len()).expect("hostname fits u8"));
    payload.extend_from_slice(parsed.hostname.as_bytes());
    for record in raw_way_records {
        payload.extend_from_slice(record);
    }
    let mut encoded = String::from(shaman_pairing::invite_v2::INVITE_V2_PREFIX);
    let mut buffer = 0_u16;
    let mut bits = 0_u8;
    for byte in payload {
        buffer = (buffer << 8) | u16::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            encoded.push(ALPHABET[usize::from((buffer >> bits) & 0x1f)] as char);
        }
    }
    if bits > 0 {
        encoded.push(ALPHABET[usize::from((buffer << (5 - bits)) & 0x1f)] as char);
    }
    encoded
}

fn raw_ipv4_way_record(ip: std::net::Ipv4Addr, port: u16) -> Vec<u8> {
    let mut record = Vec::with_capacity(8);
    record.push(shaman_pairing::invite_v2::WAY_TYPE_IPV4);
    record.push(6);
    record.extend_from_slice(&ip.octets());
    record.extend_from_slice(&port.to_be_bytes());
    record
}

fn raw_ipv6_way_record(ip: Ipv6Addr, port: u16) -> Vec<u8> {
    let mut record = Vec::with_capacity(20);
    record.push(shaman_pairing::invite_v2::WAY_TYPE_IPV6);
    record.push(18);
    record.extend_from_slice(&ip.octets());
    record.extend_from_slice(&port.to_be_bytes());
    record
}

#[tokio::test(flavor = "multi_thread")]
async fn ineligible_direct_ways_are_skipped_without_discarding_surviving_ways() {
    let server = ServingServer::start("thin-link-local").await;
    let direct_addr = server.serving_address();
    let direct = Way::Direct(direct_addr);
    let port = direct_addr.port();
    let base_invite = server.invite(vec![direct.clone()]).await;
    let parsed = shaman_pairing::invite_v2::parse_invite_v2(&base_invite).expect("a v2 Invite");

    // Craft a legacy-style v2 invite carrying both link-local ranges,
    // unspecified, multicast, broadcast, and a mapped-IPv4 form of the
    // surviving direct address.
    let SocketAddr::V4(v4) = direct_addr else {
        panic!("test server binds IPv4 loopback");
    };
    let invite = encode_raw_v2_invite(
        &parsed,
        &[
            raw_ipv6_way_record(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1), port),
            raw_ipv4_way_record(std::net::Ipv4Addr::new(169, 254, 1, 2), port),
            raw_ipv4_way_record(std::net::Ipv4Addr::UNSPECIFIED, port),
            raw_ipv4_way_record(std::net::Ipv4Addr::new(224, 0, 0, 1), port),
            raw_ipv4_way_record(std::net::Ipv4Addr::BROADCAST, port),
            raw_ipv6_way_record(v4.ip().to_ipv6_mapped(), port),
        ],
    );
    let phone = Phone::new();

    let read = readable(phone.core.read_invite(invite.clone()));
    assert_eq!(
        read.ways
            .iter()
            .map(|way| way.address.as_str())
            .collect::<Vec<_>>(),
        vec![direct.to_string()],
        "ineligible direct ways are skipped and mapped IPv4 is normalized"
    );
    assert_eq!(read.ways[0].note, None);

    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, DESK.to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    let servers = phone.servers().await;
    assert_eq!(
        servers.remotes[0]
            .ways
            .iter()
            .map(|way| way.address.clone())
            .collect::<Vec<_>>(),
        [direct.to_string()],
        "the Remote keeps only normalized eligible ways"
    );
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invite_offering_only_ineligible_link_local_ways_offers_to_scan_again() {
    let server = ServingServer::start("thin-only-link-local").await;
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    // Craft a legacy invite offering only IPv6 and IPv4 link-local ways.
    let parsed = shaman_pairing::invite_v2::parse_invite_v2(&invite).expect("a v2 Invite");
    let invite = encode_raw_v2_invite(
        &parsed,
        &[
            raw_ipv6_way_record(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1), 7000),
            raw_ipv4_way_record(std::net::Ipv4Addr::new(169, 254, 4, 5), 7000),
        ],
    );
    let phone = Phone::new();
    let read = readable(phone.core.read_invite(invite.clone()));
    assert!(
        read.ways.is_empty(),
        "ineligible link-local ways are skipped: {:?}",
        read.ways
    );

    let failed = phone
        .window
        .confirm_pairing(invite, DESK.to_owned(), "iPhone".to_owned())
        .await;
    assert_eq!(
        failed,
        PairingOutcome::Failed {
            message: "This invite offers no way a phone can dial.".to_owned(),
            again: TryInstead::ScanAgain,
        }
    );
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_way_that_does_not_answer_reads_as_not_answering() {
    let server = ServingServer::start("thin-ways").await;
    let gate = Gate::held(server.serving_address()).await;
    let invite = server
        .invite(vec![
            Way::Direct(server.serving_address()),
            Way::Direct(gate.address()),
        ])
        .await;
    let phone = Phone::new();
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, DESK.to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    let initial = phone.servers().await;
    phone
        .core
        .check_connectivity(initial.remotes[0].remote.clone())
        .await
        .expect("check ways connectivity");
    let servers = phone
        .servers_until(|servers| {
            servers.remotes[0]
                .ways
                .iter()
                .all(|way| !matches!(way.state, WayState::NotChecked | WayState::Checking))
        })
        .await;
    let ways = &servers.remotes[0].ways;
    assert_eq!(
        ways.iter()
            .map(|way| (way.state, way.words.as_str()))
            .collect::<Vec<_>>(),
        [
            (WayState::Answering, "answering"),
            (WayState::NotAnswering, "not answering")
        ]
    );
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_way_answering_late_leaves_the_landing_at_the_remote_chosen_since() {
    let first = ServingServer::start("thin-landing-first").await;
    let second = ServingServer::start("thin-landing-second").await;
    // Asking the way that holds its connection takes this phone a second.
    let mut timings = support::timings();
    timings.redeemer.handshake_timeout = Duration::from_secs(1);
    let phone = Phone::with(timings);
    let slow = Gate::held(first.serving_address()).await;
    let invite = first
        .invite(vec![
            Way::Direct(first.serving_address()),
            Way::Direct(slow.address()),
        ])
        .await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, "first".to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    // Start a slow Check connectivity on `first` before choosing `second`;
    // when the slow way settles, the Landing stays on `second`.
    let first_key = phone.servers().await.remotes[0].remote.clone();
    let check_core = phone.core.clone();
    let check_first = tokio::spawn(async move { check_core.check_connectivity(first_key).await });
    let invite = second
        .invite(vec![Way::Direct(second.serving_address())])
        .await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, "second".to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));

    phone.choose_remote("second").await.expect("chosen");

    // The first Remote's slow way is heard from after the second is chosen.
    check_first
        .await
        .expect("check task completed")
        .expect("check succeeded");
    phone
        .servers_until(|servers| {
            servers.remotes.iter().any(|remote| {
                remote.name == "first" && remote.ways[1].state == WayState::NotAnswering
            })
        })
        .await;
    assert_eq!(
        phone.landing_origin().await,
        LandingOrigin::Remote {
            name: "second".to_owned(),
            begins_in: BeginsIn::remote("second", None),
        },
        "the Landing stays where it was last chosen"
    );
    let phone = phone.relaunched();
    assert!(
        matches!(phone.landing_origin().await, LandingOrigin::Remote { name, .. } if name == "second")
    );
    phone.shutdown();
    first.shutdown().await;
    second.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_made_whose_record_cannot_be_kept_is_shown_paired_and_kept_by_the_next_change() {
    let server = ServingServer::start("thin-unkept").await;
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    let phone = Phone::new();
    // Ensure the phone's identity already exists before blocking writes to
    // `thin-client.json` so pairing proceeds to the record-write step.
    let _ = phone.fingerprint();
    // The thin Client's own file cannot be replaced: a directory stands in
    // its place.
    let record = phone.directory().join("thin-client.json");
    if record.exists() {
        std::fs::remove_file(&record).unwrap();
    }
    std::fs::create_dir(&record).unwrap();
    std::fs::write(record.join("in the way"), b"").unwrap();

    let paired = phone
        .window
        .confirm_pairing(invite, DESK.to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        },
        "a Pairing made is never shown as failed"
    );
    assert_eq!(
        phone.landing_origin().await,
        LandingOrigin::Remote {
            name: DESK.to_owned(),
            begins_in: BeginsIn::remote(DESK, None),
        }
    );
    assert_eq!(phone.device().await.name, "Pocket");
    assert_eq!(phone.servers().await.remotes[0].name, DESK);
    assert_eq!(server.peers().await.len(), 1);

    std::fs::remove_dir_all(&record).unwrap();
    phone
        .core
        .dismiss_pair_again()
        .await
        .expect("the next change is kept");
    let phone = phone.relaunched();
    assert!(
        matches!(phone.landing_origin().await, LandingOrigin::Remote { name, .. } if name == DESK)
    );
    assert_eq!(phone.device().await.name, "Pocket");
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_whose_commit_never_landed_is_dropped_as_the_core_opens() {
    let server = ServingServer::start("thin-uncommitted").await;
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    let phone = Phone::new();
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, DESK.to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    // As the app ended mid-commit leaves it: the Remote marked uncommitted,
    // with nothing of the core left running to write over that.
    let phone = phone.relaunched_after(|directory| {
        let path = directory.join("remotes.json");
        let mut remotes: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        remotes[0]["uncommitted"] = true.into();
        std::fs::write(&path, serde_json::to_vec(&remotes).unwrap()).unwrap();
    });
    assert!(phone.servers().await.remotes.is_empty());
    assert_eq!(phone.landing_origin().await, LandingOrigin::Nowhere);
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_replaced_pairings_slow_way_says_is_not_shown_of_the_pairing_in_its_place() {
    let server = ServingServer::start("thin-stale-ways").await;
    // Asking the way that holds its connection takes this phone a moment.
    let mut timings = support::timings();
    timings.redeemer.handshake_timeout = Duration::from_millis(500);
    let phone = Phone::with(timings);
    let before = Gate::open(server.serving_address()).await;
    let slow = Gate::held(server.serving_address()).await;
    let invite = server
        .invite(vec![
            Way::Direct(before.address()),
            Way::Direct(slow.address()),
        ])
        .await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, DESK.to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    // Paired again at once, under the same name, by a way of its own, while
    // the first Pairing's slow Check connectivity is still running.
    let first_key = phone.servers().await.remotes[0].remote.clone();
    let check_core = phone.core.clone();
    let _slow_check = tokio::spawn(async move { check_core.check_connectivity(first_key).await });
    let after = Gate::open(server.serving_address()).await;
    let invite = server.invite(vec![Way::Direct(after.address())]).await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, DESK.to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    let new_key = phone.servers().await.remotes[0].remote.clone();
    phone
        .core
        .check_connectivity(new_key)
        .await
        .expect("check replacement pairing");
    let answering = |servers: &shaman_thin_client::Servers| {
        servers.remotes.len() == 1
            && servers.remotes[0].ways.len() == 1
            && servers.remotes[0].ways[0].state == WayState::Answering
    };
    phone.servers_until(answering).await;

    // Past when the first Pairing's slow way is given up on.
    tokio::time::sleep(Duration::from_millis(800)).await;
    let servers = phone.servers().await;
    assert!(answering(&servers), "{servers:?}");
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_under_way_is_not_shown_and_one_whose_commit_fails_leaves_what_was_shown() {
    let server = ServingServer::start("thin-under-way").await;
    // The commit hears nothing for a while before it is given up on.
    let mut timings = support::timings();
    timings.redeemer.handshake_timeout = Duration::from_secs(1);
    timings.pairing_keeps_dialling = Duration::from_millis(100);
    let phone = Phone::with(timings);
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, DESK.to_owned(), "iPhone".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    let once = Gate::once(server.serving_address()).await;
    let invite = server.invite(vec![Way::Direct(once.address())]).await;
    let window = phone.window.clone();
    let pairing = tokio::spawn(async move {
        window
            .confirm_pairing(invite, "studio".to_owned(), "iPhone".to_owned())
            .await
    });

    let records = phone.directory().join("remotes.json");
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        while !String::from_utf8_lossy(&std::fs::read(&records).unwrap()).contains("uncommitted") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the Remote is stored ahead of its commit");
    // Anything shown meanwhile shows the Remotes as they stood.
    phone
        .core
        .rename_device("Pocket".to_owned())
        .await
        .expect("renamed");
    let names = |servers: shaman_thin_client::Servers| {
        servers
            .remotes
            .into_iter()
            .map(|remote| remote.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names(phone.servers().await), [DESK]);
    assert!(
        matches!(
            phone.landing_origin().await,
            LandingOrigin::Remote { name, .. } if name == DESK
        ),
        "the Landing stays"
    );

    let failed = pairing.await.unwrap();
    assert!(
        matches!(failed, PairingOutcome::Failed { .. }),
        "{failed:?}"
    );
    assert_eq!(names(phone.servers().await), [DESK]);
    assert!(
        !String::from_utf8_lossy(&std::fs::read(&records).unwrap()).contains("uncommitted"),
        "nothing kept of it"
    );
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invite_from_a_newer_shaman_says_to_update_the_app_read_or_confirmed() {
    const UNKNOWN_ONLY_V2: &str = "shaman-v2-GMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZUIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRALMZ2XI5LSMUWW63TMPEIAGAICAPEAO4LVNFRS25RS";
    let server = ServingServer::start("thin-newer-invite").await;
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    let encoded = invite.strip_prefix("shaman-v2-").expect("a v2 Invite");
    let phone = Phone::new();
    let words = "That invite is from a newer Shaman than this app can pair with; update the app";

    for newer in [format!("shaman-v3-{encoded}"), UNKNOWN_ONLY_V2.to_owned()] {
        let InviteReading::Unreadable { message } = phone.core.read_invite(newer.clone()) else {
            panic!("an Invite from a newer Shaman was read");
        };
        assert_eq!(message, words);
        let failed = phone
            .window
            .confirm_pairing(newer, DESK.to_owned(), "iPhone".to_owned())
            .await;
        assert_eq!(
            failed,
            PairingOutcome::Failed {
                message: words.to_owned(),
                again: TryInstead::ScanAgain,
            }
        );
    }

    phone.shutdown();
    server.shutdown().await;
}

/// Active v2 scan/paste/preview through `ThinClient::read_invite` and
/// `ThinClient::pairing_prompt`: recognizes all three synthetic fixtures,
/// reads full 64-hex pins and ways, distinguishes v1 ("update the other
/// machine") from future/unknown-only-ways ("update the app") and malformed,
/// and removes stale `--qr` scanner hints.
#[test]
fn v2_scan_and_paste_read_synthetic_fixtures_and_distinguish_v1_from_future() {
    const LAN_RELAY: &str = "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGASN5TGM2LDMUWXO33SNNZXIYLUNFXW4AIGYCUACFA6MEBRC4TFNRQXSLTFPBQW24DMMUXGG33N";
    const LAN_ONLY: &str = "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGAEMRSXG2YBA3AKQAIUDZQQ";
    const MULTI: &str = "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGASN5TGM2LDMUWXO33SNNZXIYLUNFXW4AIGYCUACFA6MEAQMZDFMZTR4YIBAYFAAAAIDZQQEEX5PIIVZIPAAAAAAAAAAAJDIVTYDZQQGELSMVWGC6JOMV4GC3LQNRSS4Y3PNU";
    const UNKNOWN_ONLY_V2: &str = "shaman-v2-GMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZUIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRALMZ2XI5LSMUWW63TMPEIAGAICAPEAO4LVNFRS25RS";

    let phone = Phone::new();

    // Prompt drops `--qr` while naming `/serve` and `shaman serve invite`.
    let prompt = phone.core.pairing_prompt();
    assert!(prompt.contains("/serve"), "{prompt}");
    assert!(prompt.contains("shaman serve invite"), "{prompt}");
    assert!(!prompt.contains("--qr"), "{prompt}");

    // All three synthetic fixtures are recognized by `is_invite` and decoded by `read_invite`.
    let expected_pin = shaman_pairing::invite_v2::parse_invite_v2(LAN_RELAY)
        .unwrap()
        .serving_pin
        .to_hex();
    assert_eq!(expected_pin.len(), 64);

    for (fixture, expected_host, expected_way_count) in [
        (LAN_RELAY, "office-workstation", 2),
        (LAN_ONLY, "desk", 1),
        (MULTI, "office-workstation", 5),
    ] {
        assert!(phone.core.is_invite(fixture.to_owned()), "{fixture}");
        let read = readable(phone.core.read_invite(format!("  {fixture}\n")));
        assert_eq!(read.hostname, expected_host);
        assert_eq!(read.remote_name, expected_host);
        assert_eq!(read.fingerprint, expected_pin);
        assert_eq!(read.ways.len(), expected_way_count);
    }

    // v1 invites stop the scanner and instruct updating the other machine.
    assert!(phone.core.is_invite("shaman-v1-eyJ3IjpbXX0".to_owned()));
    assert_eq!(
        phone.core.read_invite("shaman-v1-eyJ3IjpbXX0".to_owned()),
        InviteReading::Unreadable {
            message: "Update Shaman on the other machine and create a new invite.".to_owned(),
        }
    );

    // Future prefixes and unknown-only-ways v2 invites instruct updating this app.
    let update_app =
        "That invite is from a newer Shaman than this app can pair with; update the app";
    for future in ["shaman-v3-AAAA", UNKNOWN_ONLY_V2] {
        assert!(phone.core.is_invite(future.to_owned()), "{future}");
        assert_eq!(
            phone.core.read_invite(future.to_owned()),
            InviteReading::Unreadable {
                message: update_app.to_owned(),
            }
        );
    }

    // Malformed and oversize invites are never rewritten as update messages.
    for (bad, expected) in [
        ("shaman-v2-INVALID!", "Invite payload is malformed"),
        (
            "hello",
            "Invite must start with `shaman-`; was all of it copied?",
        ),
    ] {
        assert_eq!(
            phone.core.read_invite(bad.to_owned()),
            InviteReading::Unreadable {
                message: expected.to_owned(),
            }
        );
    }
    let InviteReading::Unreadable { message } = phone
        .core
        .read_invite(format!("shaman-v2-{}", "A".repeat(40_000)))
    else {
        panic!("oversize invite must fail");
    };
    assert!(message.contains("32 KiB"), "{message}");

    phone.shutdown();
}

/// Injecting a lost reply immediately after atomic Commit spend on a new
/// pairing observes exactly one Commit across all ways, zero automatic redials
/// from `keep_dialling`, zero `/health` inference, an explicit uncertain result
/// requiring a new invite (`TryInstead::ScanAgain`), and nothing kept across
/// relaunch.
#[tokio::test(flavor = "multi_thread")]
async fn lost_commit_reply_after_spend_does_not_retry_requires_new_invite_and_keeps_nothing() {
    let server = shaman_pairing::EnrollmentStandIn::start("thin-lost-reply").await;
    let ways = vec![
        Way::Direct(server.primary_addr()),
        Way::Direct(server.backup_addr()),
    ];
    let (parsed, encoded) = server.issue_invite(ways.clone());
    server.set_drop_reply_after_spend(true);

    let phone = Phone::new();
    let outcome = phone
        .window
        .confirm_pairing(encoded.clone(), DESK.to_owned(), "Pocket".to_owned())
        .await;
    let PairingOutcome::Failed { message, again } = outcome else {
        panic!("lost Commit reply must fail explicitly: {outcome:?}");
    };
    assert_eq!(
        again,
        TryInstead::ScanAgain,
        "uncertain Commit must require a new invite, not TryAgain"
    );
    assert!(
        message.contains("new invite"),
        "uncertain Commit message should guide to a new invite: {message}"
    );
    assert_eq!(
        server.connections(),
        2,
        "fresh Prepare + fresh Commit connections"
    );
    assert_eq!(
        server.prepares(),
        1,
        "no keep_dialling redial after uncertain Commit"
    );
    assert_eq!(server.commits(), 1, "exactly one Commit across all ways");
    assert_eq!(
        server.health_checks(),
        0,
        "no /health probe inferring success"
    );
    assert!(server.is_token_spent(&parsed.token));
    assert!(
        phone.servers().await.remotes.is_empty(),
        "nothing provisional kept"
    );
    assert_eq!(phone.landing_origin().await, LandingOrigin::Nowhere);

    // Relaunching keeps nothing provisional either.
    let phone = phone.relaunched();
    assert!(phone.servers().await.remotes.is_empty());
    assert_eq!(phone.landing_origin().await, LandingOrigin::Nowhere);

    // Retrying the same spent invite is refused and still requires a new invite.
    server.set_drop_reply_after_spend(false);
    let spent = phone
        .window
        .confirm_pairing(encoded, DESK.to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        spent,
        PairingOutcome::Failed {
            message: "Invite has already been spent".to_owned(),
            again: TryInstead::ScanAgain,
        }
    );

    // A fresh invite succeeds cleanly.
    let (_, fresh_invite) = server.issue_invite(ways);
    let paired = phone
        .window
        .confirm_pairing(fresh_invite, DESK.to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        }
    );
    phone.shutdown();
}

/// Injecting a lost reply immediately after Commit spend during a replacement
/// pairing submits exactly one Commit across all ways, performs zero `/health`
/// probes, requires a new invite, and preserves the existing pairing across
/// relaunch.
#[tokio::test(flavor = "multi_thread")]
async fn lost_commit_reply_during_replacement_preserves_previous_pairing_across_relaunch() {
    let server = shaman_pairing::EnrollmentStandIn::start("thin-lost-replace").await;
    let ways = vec![
        Way::Direct(server.primary_addr()),
        Way::Direct(server.backup_addr()),
    ];
    let (_, initial_invite) = server.issue_invite(ways.clone());

    let phone = Phone::new();
    assert_eq!(
        phone
            .window
            .confirm_pairing(initial_invite, DESK.to_owned(), "Pocket".to_owned())
            .await,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        }
    );
    // No background way probe runs after pairing; counters are immediately quiet.
    assert_eq!(
        phone.servers().await.remotes[0].ways[0].state,
        WayState::NotChecked
    );

    // Wait for the initial paired Remote's ordinary connection health check
    // (required on fresh ordinary connections since #1187) before resetting
    // counters for the replacement Commit attempt.
    let settle_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while server.health_checks() == 0 && tokio::time::Instant::now() < settle_deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    server.reset_counters();
    server.set_drop_reply_after_spend(true);
    let (replace_parsed, replace_invite) = server.issue_invite(ways.clone());
    let outcome = phone
        .window
        .confirm_pairing(replace_invite, "studio".to_owned(), "Pocket".to_owned())
        .await;
    let PairingOutcome::Failed { again, .. } = outcome else {
        panic!("lost replacement Commit reply must fail explicitly: {outcome:?}");
    };
    assert_eq!(again, TryInstead::ScanAgain);
    assert_eq!(server.prepares(), 1);
    assert_eq!(
        server.commits(),
        1,
        "exactly one replacement Commit across all ways"
    );
    assert_eq!(
        server.health_checks(),
        0,
        "no /health probe after lost Commit"
    );
    assert!(server.is_token_spent(&replace_parsed.token));

    // Existing pairing `"desk"` is preserved intact before and after relaunch.
    let servers = phone.servers().await;
    assert_eq!(
        servers
            .remotes
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        [DESK]
    );
    assert_eq!(
        phone.landing_origin().await,
        LandingOrigin::Remote {
            name: DESK.to_owned(),
            begins_in: BeginsIn::remote(DESK, None),
        }
    );

    let phone = phone.relaunched();
    assert_eq!(
        phone
            .servers()
            .await
            .remotes
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        [DESK],
        "previous pairing survives relaunch after failed replacement"
    );

    // A fresh invite completes the replacement cleanly.
    server.set_drop_reply_after_spend(false);
    let (_, fresh_invite) = server.issue_invite(ways);
    assert_eq!(
        phone
            .window
            .confirm_pairing(fresh_invite, "studio".to_owned(), "Pocket".to_owned())
            .await,
        PairingOutcome::Paired {
            name: "studio".to_owned()
        }
    );
    phone.shutdown();
}

/// Concurrent double redemption and stale (superseded / expired) invites fail
/// cleanly with `TryInstead::ScanAgain` on real ServingServer + thin client
/// without corrupting an existing pairing.
#[tokio::test(flavor = "multi_thread")]
async fn double_redemption_and_stale_tokens_require_new_invite_and_preserve_pairing() {
    let server = ServingServer::start("thin-double-stale").await;
    let ways = vec![Way::Direct(server.serving_address())];

    let phone_a = Phone::new();
    let phone_b = Phone::new();

    // Concurrent double redemption of one invite across two phones:
    // exactly one succeeds, the other gets InviteSpent + ScanAgain.
    let race_invite = server.invite(ways.clone()).await;
    let (res_a, res_b) = tokio::join!(
        phone_a
            .window
            .confirm_pairing(race_invite.clone(), DESK.to_owned(), "Phone-A".to_owned()),
        phone_b
            .window
            .confirm_pairing(race_invite, DESK.to_owned(), "Phone-B".to_owned()),
    );
    let winner = match (&res_a, &res_b) {
        (PairingOutcome::Paired { .. }, PairingOutcome::Failed { again, message }) => {
            assert_eq!(*again, TryInstead::ScanAgain);
            assert!(message.contains("spent"), "{message}");
            &phone_a
        }
        (PairingOutcome::Failed { again, message }, PairingOutcome::Paired { .. }) => {
            assert_eq!(*again, TryInstead::ScanAgain);
            assert!(message.contains("spent"), "{message}");
            &phone_b
        }
        other => panic!("expected exactly one winner on double redemption: {other:?}"),
    };
    assert_eq!(server.peers().await.len(), 1);

    // Superseded invite on replacement preserves the winner's existing pairing.
    let superseded = server.invite(ways.clone()).await;
    let _newer = server.invite(ways).await;
    let failed = winner
        .window
        .confirm_pairing(superseded, "studio".to_owned(), "Winner".to_owned())
        .await;
    assert!(
        matches!(
            failed,
            PairingOutcome::Failed {
                again: TryInstead::ScanAgain,
                ..
            }
        ),
        "superseded invite must require a new invite: {failed:?}"
    );
    assert_eq!(
        winner
            .servers()
            .await
            .remotes
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        [DESK],
        "previous pairing preserved after superseded replacement"
    );

    // Expired invite fails cleanly with ScanAgain.
    let short_lived =
        ServingServer::start_with_invites_living("thin-expired", Duration::from_millis(50)).await;
    let expiring = short_lived
        .invite(vec![Way::Direct(short_lived.serving_address())])
        .await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let expired = phone_a
        .window
        .confirm_pairing(expiring, "expired-host".to_owned(), "Phone-A".to_owned())
        .await;
    assert_eq!(
        expired,
        PairingOutcome::Failed {
            message: "Invite has expired".to_owned(),
            again: TryInstead::ScanAgain,
        }
    );

    phone_a.shutdown();
    phone_b.shutdown();
    short_lived.shutdown().await;
    server.shutdown().await;
}

/// Redeeming through the phone's un-prepared `confirm_pairing` or
/// `confirm_pairing_reviewed` path (without first running `prepare_pairing`)
/// must NEVER gain `network:read` or activate network sharing; running
/// `prepare_pairing` first and then `confirm_pairing_reviewed` activates both
/// (#1292).
#[tokio::test(flavor = "multi_thread")]
async fn unprepared_phone_confirm_stays_private_and_prepared_review_activates_sharing() {
    use shaman_protocol::PeerCapability;
    use shaman_thin_client::PreparePairingOutcome;

    let server = ServingServer::start("thin-review-guard").await;
    let ways = vec![Way::Direct(server.serving_address())];

    // 1. Un-prepared `confirm_pairing_reviewed(..., true)` without `prepare_pairing`
    //    must NOT signal `network_sharing_reviewed: true`, must NOT gain `network:read`,
    //    and must keep sharing private.
    let invite_unprepared = server.invite_reviewed(ways.clone()).await;
    let phone_unprepared = Phone::new();
    let outcome = phone_unprepared
        .window
        .confirm_pairing_reviewed(
            invite_unprepared,
            DESK.to_owned(),
            "Unprepared-Phone".to_owned(),
            true,
        )
        .await;
    assert_eq!(
        outcome,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        }
    );
    let peers = server.peers().await;
    let unprepared_peer = peers
        .iter()
        .find(|p| p.name == "Unprepared-Phone")
        .expect("unprepared phone enrolled");
    assert!(
        !unprepared_peer
            .grant
            .grant()
            .expect("peer grant")
            .capabilities()
            .contains(&PeerCapability::NetworkRead),
        "un-prepared confirm_pairing_reviewed must never gain network:read: {:?}",
        unprepared_peer.grant
    );
    assert!(
        !unprepared_peer.network_sharing.local_share,
        "server must keep sharing private when phone did not run prepare_pairing"
    );
    assert!(
        !unprepared_peer.network_sharing.is_confirmed_shared(false),
        "un-prepared pairing must not mutually confirm sharing"
    );
    phone_unprepared.shutdown();

    // 2. Running `prepare_pairing` first, then `confirm_pairing_reviewed(..., true)`,
    //    activates `network:read` and confirms mutual sharing.
    let invite_prepared = server.invite_reviewed(ways.clone()).await;
    let phone_prepared = Phone::new();
    let PreparePairingOutcome::Prepared { prepared } = phone_prepared
        .window
        .prepare_pairing(invite_prepared.clone())
        .await
    else {
        panic!("expected Prepared outcome from prepare_pairing");
    };
    assert!(prepared.supports_review);
    assert!(prepared.initial_local_share);
    assert_eq!(prepared.proposed_read_access, "Network read: allowed");

    let outcome = phone_prepared
        .window
        .confirm_pairing_reviewed(
            invite_prepared,
            DESK.to_owned(),
            "Prepared-Phone".to_owned(),
            true,
        )
        .await;
    assert_eq!(
        outcome,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        }
    );
    let peers = server.peers().await;
    let prepared_peer = peers
        .iter()
        .find(|p| p.name == "Prepared-Phone")
        .expect("prepared phone enrolled");
    assert!(
        prepared_peer
            .grant
            .grant()
            .expect("peer grant")
            .capabilities()
            .contains(&PeerCapability::NetworkRead),
        "prepared & reviewed phone must gain network:read: {:?}",
        prepared_peer.grant
    );
    assert!(
        prepared_peer.network_sharing.is_confirmed_shared(false),
        "prepared & reviewed phone must mutually confirm sharing: {:?}",
        prepared_peer.network_sharing
    );

    // 3. Re-pairing the already-shared phone with an explicit `share = false`
    //    even WITHOUT calling `prepare_pairing` first MUST still honour the
    //    withdrawal and leave the pairing private on both sides (#1292).
    let invite_withdraw = server.invite_reviewed(ways).await;
    let withdraw_outcome = phone_prepared
        .window
        .confirm_pairing_reviewed(
            invite_withdraw,
            DESK.to_owned(),
            "Prepared-Phone".to_owned(),
            false,
        )
        .await;
    assert_eq!(
        withdraw_outcome,
        PairingOutcome::Paired {
            name: DESK.to_owned()
        }
    );
    let phone_servers = phone_prepared.servers().await;
    assert!(
        !phone_servers.remotes[0].network_sharing.local_share,
        "explicit off toggle without prepare must withdraw local sharing on phone"
    );
    let peers = server.peers().await;
    let withdrawn_peer = peers
        .iter()
        .find(|p| p.name == "Prepared-Phone")
        .expect("re-paired phone enrolled");
    assert!(
        !withdrawn_peer.network_sharing.is_confirmed_shared(false),
        "explicit off toggle without prepare must leave pairing private on server too: {:?}",
        withdrawn_peer.network_sharing
    );

    phone_prepared.shutdown();
    server.shutdown().await;
}
