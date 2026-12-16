//! Public-seam integration tests for `shaman-interactive/1` (#1143, #1126,
//! #1130, ADR-0118):
//! - Independent deterministic test vectors (`fixtures/interactive_v1_vectors.json`)
//! - Live PQ mTLS 1.3 RFC 9266 exporter agreement & freshness across all 4 strategies
//! - Channel isolation (wrong ALPN, token-in-leaf, legacy SPAKE2, ordinary routes, self)
//! - Pre-allocation oversized Frame 4 rejection and Debug secret redaction

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use serde::Deserialize;
use shaman_identity::{Fingerprint, IdentityKind, IdentitySigner, testing::deterministic_signer};
use shaman_pairing::{
    MULTIPLEXED, SERVING_IDENTITY_NAME,
    invite_v2::{InviteToken, InviteV2, encode_invite_v2},
    pq::{
        ClientEligibility, certified_client_leaf,
        interactive::{
            COMMITMENT_LEN, CanonicalRelayAddress, ChannelBinding, DesktopAttemptSpec,
            DesktopCloseReason, DesktopConnectionOutcome, DesktopInteractiveCoordinator,
            DesktopRejectReason, DesktopUiState, FRAME_INVITE, InteractiveAuthFailure,
            InteractiveClientChannel, InteractiveRole, InteractiveServerChannel,
            InteractiveTimings, InviteLiveness, LaptopInteractiveSpec, LaptopStartError,
            LaptopUiState, MAX_INVITE_FRAME_PAYLOAD, OsInteractiveRng, SALT_LEN, SHARE_LEN,
            TranscriptInputs, UiOwnerId, VERIFICATION_ALPHABET, VerificationCode,
            VerificationCodeError, WipedString, WireError, build_commitment_preimage,
            build_transcript_m, compute_commitment, decode_commitment_frame, decode_invite_frame,
            decode_opening_frame, decode_response_frame, derive_directional_codes,
            encode_commitment_frame, encode_invite_frame, encode_opening_frame,
            encode_response_frame, interactive_client_config,
            interactive_client_config_with_resolver, interactive_server_config,
            prepare_laptop_attempt, read_invite_frame, verify_commitment,
        },
        pq_client_config, pq_server_config,
    },
};
use shaman_protocol::Way;
use tokio::{io::AsyncWriteExt as _, sync::watch, time::Instant};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const VECTORS_JSON: &str = include_str!("fixtures/interactive_v1_vectors.json");

#[derive(Deserialize)]
struct VectorFixtureFile {
    alphabet: String,
    code_boundary_vectors: Vec<CodeBoundaryVector>,
    exchange_vectors: Vec<ExchangeVector>,
}

#[derive(Deserialize)]
struct CodeBoundaryVector {
    five_bytes_hex: String,
    grouped: String,
}

#[derive(Deserialize)]
struct ExchangeVector {
    name: String,
    binding_hex: String,
    desktop_pin_hex: String,
    laptop_pin_hex: String,
    relay: String,
    x_hex: String,
    y_hex: String,
    salt_hex: String,
    invite_text: String,
    m_hex: String,
    commit_preimage_hex: String,
    commitment_hex: String,
    xor_hex: String,
    d_to_l_code: String,
    l_to_d_code: String,
    frame1_hex: String,
    frame2_hex: String,
    frame3_hex: String,
    frame4_hex: String,
}

fn decode_hex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2));
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn decode_hex_array<const N: usize>(s: &str) -> [u8; N] {
    decode_hex(s)
        .try_into()
        .unwrap_or_else(|v: Vec<u8>| panic!("expected {N} bytes, got {}", v.len()))
}

fn relay(addr: &str) -> CanonicalRelayAddress {
    CanonicalRelayAddress::parse(addr).expect("canonical relay")
}

fn make_invite(
    serving_pin: Fingerprint,
    relays: &[&str],
    token_byte: u8,
) -> (InviteV2, WipedString) {
    let invite = InviteV2 {
        serving_pin,
        token: InviteToken::from_bytes([token_byte; 32]),
        hostname: "desktop-workstation".to_owned(),
        ways: relays.iter().map(|r| Way::Relay((*r).to_owned())).collect(),
    };
    let text = encode_invite_v2(&invite).expect("encode invite v2");
    (invite, WipedString::new((*text).to_owned()))
}

#[derive(Debug)]
struct FakeLiveness {
    state: StdMutex<Option<(InviteToken, Instant)>>,
    tx: watch::Sender<u64>,
}

impl FakeLiveness {
    fn live(token: InviteToken, expires_at: Instant) -> Arc<Self> {
        Arc::new(Self {
            state: StdMutex::new(Some((token, expires_at))),
            tx: watch::channel(0).0,
        })
    }
}

impl InviteLiveness for FakeLiveness {
    fn outstanding_expiry(&self, token: &InviteToken, now: Instant) -> Option<Instant> {
        let guard = self.state.lock().unwrap();
        let (live_token, expires_at) = guard.as_ref()?;
        (live_token == token && now < *expires_at).then_some(*expires_at)
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        self.tx.subscribe()
    }
}

#[test]
fn independent_deterministic_vectors_match_every_field_commitment_codes_and_frames() {
    let fixture: VectorFixtureFile =
        serde_json::from_str(VECTORS_JSON).expect("parse interactive_v1_vectors.json");
    assert_eq!(fixture.alphabet.as_bytes(), VERIFICATION_ALPHABET);

    for boundary in &fixture.code_boundary_vectors {
        let five: [u8; 5] = decode_hex_array(&boundary.five_bytes_hex);
        let code = VerificationCode::from_five_bytes(&five);
        assert_eq!(
            code.grouped().as_str(),
            boundary.grouped,
            "boundary vector {}",
            boundary.five_bytes_hex
        );
        let parsed = VerificationCode::parse(&boundary.grouped.to_ascii_lowercase())
            .expect("parse grouped lowercase");
        assert!(code.ct_eq(&parsed));
        let compact = boundary.grouped.replace('-', "");
        assert!(
            code.ct_eq(
                &VerificationCode::parse(&format!("  {compact} \n")).expect("parse compact")
            )
        );
    }

    for vec in &fixture.exchange_vectors {
        let binding = ChannelBinding::from_bytes(decode_hex_array(&vec.binding_hex));
        let d_pin = Fingerprint::from_bytes(decode_hex_array(&vec.desktop_pin_hex));
        let l_pin = Fingerprint::from_bytes(decode_hex_array(&vec.laptop_pin_hex));
        let r = CanonicalRelayAddress::parse(&vec.relay).expect("canonical relay in vector");
        let x: [u8; SHARE_LEN] = decode_hex_array(&vec.x_hex);
        let y: [u8; SHARE_LEN] = decode_hex_array(&vec.y_hex);
        let salt: [u8; SALT_LEN] = decode_hex_array(&vec.salt_hex);

        let m = build_transcript_m(&TranscriptInputs {
            binding: &binding,
            desktop_pin: &d_pin,
            laptop_pin: &l_pin,
            relay: &r,
        });
        assert_eq!(
            m.as_slice(),
            decode_hex(&vec.m_hex),
            "M mismatch in {}",
            vec.name
        );

        let preimage = build_commitment_preimage(m.as_slice(), &x, &salt);
        assert_eq!(
            preimage.as_slice(),
            decode_hex(&vec.commit_preimage_hex),
            "commitment preimage mismatch in {}",
            vec.name
        );

        let c = compute_commitment(m.as_slice(), &x, &salt);
        let expected_c: [u8; COMMITMENT_LEN] = decode_hex_array(&vec.commitment_hex);
        assert_eq!(c, expected_c, "C mismatch in {}", vec.name);
        assert!(verify_commitment(&expected_c, m.as_slice(), &x, &salt));

        let mut xor_actual = [0_u8; SHARE_LEN];
        for i in 0..SHARE_LEN {
            xor_actual[i] = x[i] ^ y[i];
        }
        assert_eq!(
            xor_actual.as_slice(),
            decode_hex(&vec.xor_hex),
            "XOR mismatch in {}",
            vec.name
        );

        let codes = derive_directional_codes(&x, &y);
        assert_eq!(codes.d_to_l.grouped().as_str(), vec.d_to_l_code);
        assert_eq!(codes.l_to_d.grouped().as_str(), vec.l_to_d_code);

        let f1 = encode_commitment_frame(&c);
        assert_eq!(f1.as_slice(), decode_hex(&vec.frame1_hex));
        assert_eq!(decode_commitment_frame(&f1).unwrap(), c);

        let f2 = encode_response_frame(&y);
        assert_eq!(f2.as_bytes().as_slice(), decode_hex(&vec.frame2_hex));
        assert_eq!(decode_response_frame(f2.as_bytes()).unwrap().as_bytes(), &y);

        let f3 = encode_opening_frame(&x, &salt);
        assert_eq!(f3.as_bytes().as_slice(), decode_hex(&vec.frame3_hex));
        let (dx, dsalt) = decode_opening_frame(f3.as_bytes()).unwrap();
        assert_eq!(dx.as_bytes(), &x);
        assert_eq!(dsalt.as_bytes(), &salt);

        let f4 = encode_invite_frame(&vec.invite_text).expect("encode Frame 4");
        assert_eq!(f4.as_slice(), decode_hex(&vec.frame4_hex));
        assert_eq!(
            decode_invite_frame(f4.as_slice()).unwrap().as_str(),
            vec.invite_text
        );
    }
}

#[test]
fn commitment_is_sensitive_to_every_transcript_field_and_role_swap() {
    let fixture: VectorFixtureFile = serde_json::from_str(VECTORS_JSON).unwrap();
    let v = &fixture.exchange_vectors[0];
    let b_bytes: [u8; 32] = decode_hex_array(&v.binding_hex);
    let d_bytes: [u8; 32] = decode_hex_array(&v.desktop_pin_hex);
    let l_bytes: [u8; 32] = decode_hex_array(&v.laptop_pin_hex);
    let r = relay(&v.relay);
    let x: [u8; SHARE_LEN] = decode_hex_array(&v.x_hex);
    let salt: [u8; SALT_LEN] = decode_hex_array(&v.salt_hex);
    let base_c: [u8; COMMITMENT_LEN] = decode_hex_array(&v.commitment_hex);

    let mut b2 = b_bytes;
    b2[0] ^= 1;
    let m_b = build_transcript_m(&TranscriptInputs {
        binding: &ChannelBinding::from_bytes(b2),
        desktop_pin: &Fingerprint::from_bytes(d_bytes),
        laptop_pin: &Fingerprint::from_bytes(l_bytes),
        relay: &r,
    });
    assert!(!verify_commitment(&base_c, m_b.as_slice(), &x, &salt));

    let mut d2 = d_bytes;
    d2[31] ^= 1;
    let m_d = build_transcript_m(&TranscriptInputs {
        binding: &ChannelBinding::from_bytes(b_bytes),
        desktop_pin: &Fingerprint::from_bytes(d2),
        laptop_pin: &Fingerprint::from_bytes(l_bytes),
        relay: &r,
    });
    assert!(!verify_commitment(&base_c, m_d.as_slice(), &x, &salt));

    let mut l2 = l_bytes;
    l2[15] ^= 0x80;
    let m_l = build_transcript_m(&TranscriptInputs {
        binding: &ChannelBinding::from_bytes(b_bytes),
        desktop_pin: &Fingerprint::from_bytes(d_bytes),
        laptop_pin: &Fingerprint::from_bytes(l2),
        relay: &r,
    });
    assert!(!verify_commitment(&base_c, m_l.as_slice(), &x, &salt));

    // Role swap (`D_pin` <-> `L_pin`).
    let m_swap = build_transcript_m(&TranscriptInputs {
        binding: &ChannelBinding::from_bytes(b_bytes),
        desktop_pin: &Fingerprint::from_bytes(l_bytes),
        laptop_pin: &Fingerprint::from_bytes(d_bytes),
        relay: &r,
    });
    assert!(!verify_commitment(&base_c, m_swap.as_slice(), &x, &salt));

    for other_relay in [
        "https://relay.example.com:8443",
        "https://relay.example.com/other",
        "https://other.example.com",
        "http://127.0.0.1:8080",
    ] {
        let m_r = build_transcript_m(&TranscriptInputs {
            binding: &ChannelBinding::from_bytes(b_bytes),
            desktop_pin: &Fingerprint::from_bytes(d_bytes),
            laptop_pin: &Fingerprint::from_bytes(l_bytes),
            relay: &relay(other_relay),
        });
        assert!(!verify_commitment(&base_c, m_r.as_slice(), &x, &salt));
    }

    let m_orig = build_transcript_m(&TranscriptInputs {
        binding: &ChannelBinding::from_bytes(b_bytes),
        desktop_pin: &Fingerprint::from_bytes(d_bytes),
        laptop_pin: &Fingerprint::from_bytes(l_bytes),
        relay: &r,
    });
    let mut x2 = x;
    x2[9] ^= 1;
    assert!(!verify_commitment(&base_c, m_orig.as_slice(), &x2, &salt));
    let mut salt2 = salt;
    salt2[0] ^= 1;
    assert!(!verify_commitment(&base_c, m_orig.as_slice(), &x, &salt2));

    for bad in [
        "https://relay.example.com:443",
        "https://relay.example.com/",
        "https://RELAY.EXAMPLE.COM",
        "http://relay.example.com",
        "https://user:pass@relay.example.com",
        "https://relay.example.com?q=1",
        "https://relay.example.com#frag",
    ] {
        assert!(CanonicalRelayAddress::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn verification_code_parser_rejects_malformed_inputs_without_echoing() {
    for (bad, expected) in [
        ("", VerificationCodeError::WrongLength),
        ("2345-678", VerificationCodeError::WrongLength),
        ("2345-6789A", VerificationCodeError::WrongLength),
        ("2345-6780", VerificationCodeError::LookAlike),
        ("2345-678O", VerificationCodeError::LookAlike),
        ("2345-6781", VerificationCodeError::LookAlike),
        ("2345-678I", VerificationCodeError::LookAlike),
        ("2345-678i", VerificationCodeError::LookAlike),
        ("2345_6789", VerificationCodeError::NotInAlphabet),
        ("2345-678!", VerificationCodeError::NotInAlphabet),
        ("2345-678é", VerificationCodeError::NotInAlphabet),
    ] {
        let err = VerificationCode::parse(bad).unwrap_err();
        assert_eq!(err, expected, "input: {bad:?}");
        if !bad.is_empty() {
            assert!(!err.to_string().contains(bad));
        }
    }
}

#[tokio::test]
async fn oversized_and_zero_frame4_rejected_before_allocation() {
    for declared in [0_u32, (MAX_INVITE_FRAME_PAYLOAD as u32) + 1, u32::MAX] {
        let mut header = Vec::with_capacity(5);
        header.push(FRAME_INVITE);
        header.extend_from_slice(&declared.to_be_bytes());
        let mut cursor = std::io::Cursor::new(header);
        let err = read_invite_frame(&mut cursor).await.unwrap_err();
        assert!(
            matches!(err, WireError::InvalidInviteLength { actual, .. } if actual == declared),
            "expected InvalidInviteLength({declared}), got {err:?}"
        );
    }
}

async fn live_interactive_handshake(
    d_signer: &IdentitySigner,
    l_signer: &IdentitySigner,
    coordinator: &DesktopInteractiveCoordinator,
    relay_addr: &CanonicalRelayAddress,
) -> (InteractiveServerChannel, InteractiveClientChannel) {
    let server_tls =
        interactive_server_config(d_signer, coordinator.pre_proof_policy(relay_addr.clone()))
            .expect("server tls");
    let client_tls =
        interactive_client_config(d_signer.fingerprint(), l_signer).expect("client tls");

    let acceptor = TlsAcceptor::from(server_tls.config);
    let connector = TlsConnector::from(client_tls.config);
    let (s_io, c_io) = tokio::io::duplex(64 * 1024);

    let server_name =
        rustls::pki_types::ServerName::try_from(SERVING_IDENTITY_NAME).expect("valid dns");
    let (s_res, c_res) = tokio::join!(acceptor.accept(s_io), connector.connect(server_name, c_io));
    let s_tls = s_res.expect("server handshake");
    let c_tls = c_res.expect("client handshake");

    let s_chan =
        InteractiveServerChannel::from_server_connection(s_tls.get_ref().1, d_signer.fingerprint())
            .expect("server channel");
    let c_chan = InteractiveClientChannel::from_client_connection(
        c_tls.get_ref().1,
        d_signer.fingerprint(),
        l_signer.fingerprint(),
    )
    .expect("client channel");
    (s_chan, c_chan)
}

#[tokio::test]
async fn live_exporter_agrees_across_all_four_pq_strategies_and_is_fresh_per_connection() {
    let signers = [
        deterministic_signer(IdentityKind::HardwareMlDsa87, [0x01; 32]),
        deterministic_signer(IdentityKind::HardwareMlDsa65, [0x02; 32]),
        deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x03; 32]),
        deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x04; 32]),
    ];
    let relay_addr = relay("https://relay.example.com");

    for i in 0..signers.len() {
        let d_signer = &signers[i];
        let l_signer = &signers[(i + 1) % signers.len()];
        let (invite, invite_text) =
            make_invite(d_signer.fingerprint(), &[relay_addr.as_str()], i as u8 + 1);
        let (_g_tx, g_rx) = watch::channel(true);
        let liveness = FakeLiveness::live(invite.token, Instant::now() + Duration::from_secs(600));
        let coordinator =
            DesktopInteractiveCoordinator::new(d_signer.fingerprint(), g_rx, liveness);
        let mut offered = BTreeSet::new();
        offered.insert(relay_addr.clone());
        let _handle = coordinator
            .open_attempt(DesktopAttemptSpec {
                owner: UiOwnerId::fresh(),
                invite_text,
                offered_relays: offered,
            })
            .expect("open attempt");

        let (s1, c1) =
            live_interactive_handshake(d_signer, l_signer, &coordinator, &relay_addr).await;
        assert_eq!(
            s1.binding(),
            c1.binding(),
            "live RFC 9266 exporter must agree"
        );
        assert_eq!(s1.desktop_pin(), c1.desktop_pin());
        assert_eq!(s1.laptop_pin(), c1.laptop_pin());

        let (s2, c2) =
            live_interactive_handshake(d_signer, l_signer, &coordinator, &relay_addr).await;
        assert_eq!(s2.binding(), c2.binding());
        assert_ne!(
            s1.binding(),
            s2.binding(),
            "fresh TLS 1.3 handshakes must produce distinct RFC 9266 exporters"
        );
    }
}

#[tokio::test]
async fn channel_isolation_rejects_wrong_alpn_token_in_leaf_legacy_self_and_ordinary_routes_without_spending()
 {
    let d_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x41; 32]);
    let l_signer = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x42; 32]);
    let relay_addr = relay("https://relay.example.com");
    let (invite, invite_text) = make_invite(d_signer.fingerprint(), &[relay_addr.as_str()], 0x33);

    let (_d_gate_tx, d_gate_rx) = watch::channel(true);
    let (_l_gate_tx, l_gate_rx) = watch::channel(true);
    let liveness = FakeLiveness::live(
        invite.token.clone(),
        Instant::now() + Duration::from_secs(600),
    );
    let coordinator =
        DesktopInteractiveCoordinator::new(d_signer.fingerprint(), d_gate_rx, liveness);
    let mut offered = BTreeSet::new();
    offered.insert(relay_addr.clone());
    let d_handle = coordinator
        .open_attempt(DesktopAttemptSpec {
            owner: UiOwnerId::fresh(),
            invite_text: invite_text.clone(),
            offered_relays: offered,
        })
        .expect("open attempt");

    // 1. Legacy SPAKE2 preamble rejected without spending attempt.
    {
        let (s_io, mut c_io) = tokio::io::duplex(4096);
        let d_task = tokio::spawn({
            let coordinator = coordinator.clone();
            let d_signer = d_signer.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coordinator
                    .accept_tls_stream(&d_signer, relay_addr, s_io)
                    .await
            }
        });
        let _ = c_io.write_all(b"shaman-short-invite\x01malformed").await;
        let _ = c_io.shutdown().await;
        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::RejectedWithoutSpending(DesktopRejectReason::HandshakeFailed)
        );
        assert!(matches!(
            d_handle.state(),
            DesktopUiState::AwaitingPeer { .. }
        ));
    }

    // 2. Wrong ALPN (`h2`) rejected without spending attempt.
    {
        let (s_io, c_io) = tokio::io::duplex(64 * 1024);
        let d_task = tokio::spawn({
            let coordinator = coordinator.clone();
            let d_signer = d_signer.clone();
            let relay_addr = relay_addr.clone();
            async move {
                coordinator
                    .accept_tls_stream(&d_signer, relay_addr, s_io)
                    .await
            }
        });
        let bad_client = pq_client_config(
            d_signer.fingerprint(),
            &l_signer,
            None,
            vec![MULTIPLEXED.to_vec()],
        )
        .unwrap();
        let connector = TlsConnector::from(bad_client.config);
        let server_name = rustls::pki_types::ServerName::try_from(SERVING_IDENTITY_NAME).unwrap();
        assert!(connector.connect(server_name, c_io).await.is_err());
        assert_eq!(
            d_task.await.unwrap(),
            DesktopConnectionOutcome::RejectedWithoutSpending(DesktopRejectReason::HandshakeFailed)
        );
        assert!(matches!(
            d_handle.state(),
            DesktopUiState::AwaitingPeer { .. }
        ));
    }

    // 3. Client leaf carrying an enrolment token rejected BEFORE PQ signature verification!
    {
        let server_tls =
            interactive_server_config(&d_signer, coordinator.pre_proof_policy(relay_addr.clone()))
                .unwrap();
        let token_resolver = Arc::new(rustls::sign::SingleCertAndKey::from(certified_client_leaf(
            &l_signer,
            Some(&invite.token),
        )));
        let token_client =
            interactive_client_config_with_resolver(d_signer.fingerprint(), token_resolver)
                .unwrap();
        let (s_io, c_io) = tokio::io::duplex(64 * 1024);
        let acceptor = TlsAcceptor::from(server_tls.config);
        let connector = TlsConnector::from(token_client.config);
        let server_name = rustls::pki_types::ServerName::try_from(SERVING_IDENTITY_NAME).unwrap();
        let (s_res, c_res) =
            tokio::join!(acceptor.accept(s_io), connector.connect(server_name, c_io));
        assert!(s_res.is_err() || c_res.is_err());
        assert_eq!(
            server_tls.verifier.last_failure(),
            Some(InteractiveAuthFailure::EnrollmentTokenNotAllowed)
        );
        assert_eq!(server_tls.verifier.signature_verifications(), 0);
        assert!(matches!(
            d_handle.state(),
            DesktopUiState::AwaitingPeer { .. }
        ));
    }

    // 4. Ordinary PQ serving server (`h2` only) rejects `shaman-interactive/1` ALPN!
    {
        #[derive(Debug)]
        struct AllowAll;
        impl ClientEligibility for AllowAll {
            fn is_eligible(
                &self,
                _: &shaman_identity::CanonicalIdentity,
                _: Option<&InviteToken>,
            ) -> bool {
                true
            }
        }
        let app_server = pq_server_config(
            &d_signer,
            Arc::new(AllowAll),
            vec![MULTIPLEXED.to_vec()],
            true,
        )
        .unwrap();
        let interactive_client =
            interactive_client_config(d_signer.fingerprint(), &l_signer).unwrap();
        let (s_io, c_io) = tokio::io::duplex(64 * 1024);
        let acceptor = TlsAcceptor::from(app_server.config);
        let connector = TlsConnector::from(interactive_client.config);
        let server_name = rustls::pki_types::ServerName::try_from(SERVING_IDENTITY_NAME).unwrap();
        let (s_res, c_res) =
            tokio::join!(acceptor.accept(s_io), connector.connect(server_name, c_io));
        assert!(s_res.is_err() && c_res.is_err());
    }

    // 5. Self-pairing rejected on D BEFORE PQ signature verify AND on L BEFORE dialing!
    {
        let server_tls =
            interactive_server_config(&d_signer, coordinator.pre_proof_policy(relay_addr.clone()))
                .unwrap();
        let self_resolver = Arc::new(rustls::sign::SingleCertAndKey::from(certified_client_leaf(
            &d_signer, None,
        )));
        let self_client =
            interactive_client_config_with_resolver(d_signer.fingerprint(), self_resolver).unwrap();
        let (s_io, c_io) = tokio::io::duplex(64 * 1024);
        let acceptor = TlsAcceptor::from(server_tls.config);
        let connector = TlsConnector::from(self_client.config);
        let server_name = rustls::pki_types::ServerName::try_from(SERVING_IDENTITY_NAME).unwrap();
        let (s_res, _c_res) =
            tokio::join!(acceptor.accept(s_io), connector.connect(server_name, c_io));
        assert!(s_res.is_err());
        assert_eq!(
            server_tls.verifier.last_failure(),
            Some(InteractiveAuthFailure::SelfPairingNotAllowed)
        );
        assert_eq!(server_tls.verifier.signature_verifications(), 0);
        assert!(matches!(
            d_handle.state(),
            DesktopUiState::AwaitingPeer { .. }
        ));
    }
    assert_eq!(
        prepare_laptop_attempt(
            d_signer.fingerprint(),
            LaptopInteractiveSpec {
                owner: UiOwnerId::fresh(),
                expected_serving_pin: d_signer.fingerprint(),
                selected_relay: relay_addr.clone(),
                gate: l_gate_rx.clone(),
                timings: InteractiveTimings::default(),
                rng: Arc::new(OsInteractiveRng::default()),
                reaches_here: false,
            }
        )
        .unwrap_err(),
        LaptopStartError::SelfPairingNotAllowed
    );

    // 6. Original attempt was NEVER spent; honest L completes live PQ mTLS 1.3 exchange!
    let (l_handle, l_runner) = prepare_laptop_attempt(
        l_signer.fingerprint(),
        LaptopInteractiveSpec {
            owner: UiOwnerId::fresh(),
            expected_serving_pin: d_signer.fingerprint(),
            selected_relay: relay_addr.clone(),
            gate: l_gate_rx,
            timings: InteractiveTimings::default(),
            rng: Arc::new(OsInteractiveRng::default()),
            reaches_here: false,
        },
    )
    .unwrap();
    let mut d_state = d_handle.subscribe_state();
    let mut l_state = l_handle.subscribe_state();
    let (s_io, c_io) = tokio::io::duplex(64 * 1024);
    let d_task = tokio::spawn({
        let coordinator = coordinator.clone();
        let d_signer = d_signer.clone();
        let relay_addr = relay_addr.clone();
        async move {
            coordinator
                .accept_tls_stream(&d_signer, relay_addr, s_io)
                .await
        }
    });
    let l_task = tokio::spawn(async move { l_runner.run_over_stream(&l_signer, c_io).await });

    let d_to_l = match &*d_state
        .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
        .await
        .unwrap()
    {
        DesktopUiState::ShowingFirstCode { d_to_l_code, .. } => d_to_l_code.as_str().to_owned(),
        _ => unreachable!(),
    };
    l_state
        .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
        .await
        .unwrap();
    l_handle.submit_code(&d_to_l).await.unwrap();
    let l_to_d = match &*l_state
        .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
        .await
        .unwrap()
    {
        LaptopUiState::ShowingSecondCode { l_to_d_code, .. } => l_to_d_code.as_str().to_owned(),
        _ => unreachable!(),
    };
    d_handle.submit_code(&l_to_d).await.unwrap();
    assert_eq!(
        d_task.await.unwrap(),
        DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::Delivered)
    );
    assert_eq!(
        l_task.await.unwrap().unwrap().raw_text.as_str(),
        invite_text.as_str()
    );
}

#[test]
fn debug_formatting_redacts_all_codes_bindings_shares_and_invite_tokens() {
    let d_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x51; 32]);
    let relay_addr = relay("https://relay.example.com");
    let (_, invite_text) = make_invite(d_signer.fingerprint(), &[relay_addr.as_str()], 0xef);
    let binding = ChannelBinding::from_bytes([0xde; 32]);
    let codes = derive_directional_codes(&[0x12; SHARE_LEN], &[0x34; SHARE_LEN]);
    let d_code_str = codes.d_to_l.grouped().as_str().to_owned();
    let l_code_str = codes.l_to_d.grouped().as_str().to_owned();

    let d_ui = DesktopUiState::ShowingFirstCode {
        role: InteractiveRole::DesktopServer,
        selected_relay: relay_addr.clone(),
        d_to_l_code: codes.d_to_l.grouped(),
        deadline: Instant::now() + Duration::from_secs(60),
    };
    let l_ui = LaptopUiState::ShowingSecondCode {
        role: InteractiveRole::LaptopClient,
        selected_relay: relay_addr.clone(),
        l_to_d_code: codes.l_to_d.grouped(),
        deadline: Instant::now() + Duration::from_secs(60),
    };
    let spec = DesktopAttemptSpec {
        owner: UiOwnerId::fresh(),
        invite_text: invite_text.clone(),
        offered_relays: BTreeSet::from([relay_addr]),
    };

    let all_debug = format!("{binding:?} {codes:?} {d_ui:?} {l_ui:?} {spec:?}");
    for secret in [
        d_code_str.as_str(),
        &d_code_str.replace('-', ""),
        l_code_str.as_str(),
        &l_code_str.replace('-', ""),
        invite_text.as_str(),
        "shaman-v2-",
        "dededede",
    ] {
        assert!(
            !all_debug.contains(secret),
            "Debug output leaked secret {secret:?}: {all_debug}"
        );
    }
}

#[tokio::test]
async fn staged_v2_invite_delivers_identical_bytes_across_copy_paste_and_interactive_v1() {
    use std::num::NonZeroU16;

    use shaman_pairing::{
        DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts, HostnameProvenance,
        IpProvenance, StagedDirectWay, StagedWay,
        invite_v2::{
            StagedInviteV2, encode_staged_invite_v2, parse_staged_invite_v2,
            parse_staged_user_invite_v2, preview_staged_invite_v2,
        },
    };

    let d_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x71; 32]);
    let l_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x72; 32]);
    let relay_addr = relay("https://relay.example.com");

    let token = InviteToken::from_bytes([0x5A; 32]);
    let invite = StagedInviteV2 {
        serving_pin: d_signer.fingerprint(),
        token: token.clone(),
        hostname: "office-workstation".to_owned(),
        ways: vec![
            // TCP forms 1, 2, 6, 7, 8, 9
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: "192.0.2.10".parse().unwrap(),
                ports: DirectPorts::tcp_only(NonZeroU16::new(7777).unwrap()),
                provenance: IpProvenance::Automatic,
            })),
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: "2001:db8::42".parse().unwrap(),
                ports: DirectPorts::tcp_only(NonZeroU16::new(7777).unwrap()),
                provenance: IpProvenance::Automatic,
            })),
            StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                host: DirectHostname::parse_exact("Büro.Example").unwrap(),
                ports: DirectPorts::tcp_only(NonZeroU16::new(7777).unwrap()),
                provenance: HostnameProvenance::Persistent,
                follows_listener: false,
            })),
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: "192.0.2.10".parse().unwrap(),
                ports: DirectPorts::tcp_only(NonZeroU16::new(7777).unwrap()),
                provenance: IpProvenance::Manual,
            })),
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: "fd7a:115c::1".parse().unwrap(),
                ports: DirectPorts::tcp_only(NonZeroU16::new(8443).unwrap()),
                provenance: IpProvenance::Manual,
            })),
            StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                host: DirectHostname::parse_exact("Workstation.Local.").unwrap(),
                ports: DirectPorts::tcp_only(NonZeroU16::new(8443).unwrap()),
                provenance: HostnameProvenance::InviteOnly,
                follows_listener: false,
            })),
            // Dual-port forms 10..=15
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: "198.51.100.10".parse().unwrap(),
                ports: DirectPorts::dual(
                    NonZeroU16::new(7777).unwrap(),
                    NonZeroU16::new(7777).unwrap(),
                ),
                provenance: IpProvenance::Automatic,
            })),
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: "2001:db8::99".parse().unwrap(),
                ports: DirectPorts::dual(
                    NonZeroU16::new(7777).unwrap(),
                    NonZeroU16::new(8443).unwrap(),
                ),
                provenance: IpProvenance::Automatic,
            })),
            StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                host: DirectHostname::parse_exact("Dual.Example").unwrap(),
                ports: DirectPorts::dual(
                    NonZeroU16::new(443).unwrap(),
                    NonZeroU16::new(443).unwrap(),
                ),
                provenance: HostnameProvenance::Persistent,
                follows_listener: false,
            })),
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: "198.51.100.20".parse().unwrap(),
                ports: DirectPorts::dual(
                    NonZeroU16::new(443).unwrap(),
                    NonZeroU16::new(8443).unwrap(),
                ),
                provenance: IpProvenance::Manual,
            })),
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: "fd7a:115c::2".parse().unwrap(),
                ports: DirectPorts::dual(
                    NonZeroU16::new(9443).unwrap(),
                    NonZeroU16::new(9443).unwrap(),
                ),
                provenance: IpProvenance::Manual,
            })),
            StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                host: DirectHostname::parse_exact("日本語.example.").unwrap(),
                ports: DirectPorts::dual(
                    NonZeroU16::new(443).unwrap(),
                    NonZeroU16::new(4433).unwrap(),
                ),
                provenance: HostnameProvenance::InviteOnly,
                follows_listener: false,
            })),
            // Retained relay & WSL
            StagedWay::Relay(relay_addr.as_str().to_owned()),
            StagedWay::Wsl { port: 4096 },
        ],
    };

    // Copy path: single canonical shaman-v2- string.
    let copied = encode_staged_invite_v2(&invite).expect("encode staged v2 invite");

    // Paste & preview path: whitespace-tolerant parse decodes the exact invite
    // and re-encodes to byte-for-byte identical bytes.
    let pasted_input = format!("  {}\r\n", copied.0);
    let pasted = parse_staged_user_invite_v2(&pasted_input).expect("paste decode");
    assert_eq!(pasted, invite);
    assert_eq!(encode_staged_invite_v2(&pasted).unwrap().0, copied.0);
    let preview = preview_staged_invite_v2(&pasted_input).expect("preview staged invite");
    assert_eq!(preview.server_pin, d_signer.fingerprint());
    assert_eq!(preview.suggested_name, "office-workstation");
    assert_eq!(preview.ways.len(), invite.ways.len());

    // Isolated shaman-interactive/1 delivery over fresh PQ mTLS 1.3 carries the
    // EXACT byte-for-byte identical string in Frame 4.
    let (_d_gate_tx, d_gate_rx) = watch::channel(true);
    let (_l_gate_tx, l_gate_rx) = watch::channel(true);
    let liveness = FakeLiveness::live(token, Instant::now() + Duration::from_secs(60));
    let coordinator = Arc::new(DesktopInteractiveCoordinator::new(
        d_signer.fingerprint(),
        d_gate_rx,
        liveness,
    ));
    let d_handle = coordinator
        .open_attempt(DesktopAttemptSpec {
            owner: UiOwnerId::fresh(),
            invite_text: WipedString::new(copied.0.clone()),
            offered_relays: BTreeSet::from([relay_addr.clone()]),
        })
        .expect("open desktop attempt with staged v2 invite");
    let (l_handle, l_runner) = prepare_laptop_attempt(
        l_signer.fingerprint(),
        LaptopInteractiveSpec {
            owner: UiOwnerId::fresh(),
            expected_serving_pin: d_signer.fingerprint(),
            selected_relay: relay_addr.clone(),
            gate: l_gate_rx,
            timings: InteractiveTimings::default(),
            rng: Arc::new(OsInteractiveRng::default()),
            reaches_here: false,
        },
    )
    .expect("prepare laptop attempt");

    let mut d_state = d_handle.subscribe_state();
    let mut l_state = l_handle.subscribe_state();
    let (s_io, c_io) = tokio::io::duplex(64 * 1024);
    let d_task = tokio::spawn({
        let coordinator = coordinator.clone();
        let d_signer = d_signer.clone();
        let relay_addr = relay_addr.clone();
        async move {
            coordinator
                .accept_tls_stream(&d_signer, relay_addr, s_io)
                .await
        }
    });
    let l_task = tokio::spawn(async move { l_runner.run_over_stream(&l_signer, c_io).await });

    let d_to_l = match &*d_state
        .wait_for(|s| matches!(s, DesktopUiState::ShowingFirstCode { .. }))
        .await
        .unwrap()
    {
        DesktopUiState::ShowingFirstCode { d_to_l_code, .. } => d_to_l_code.as_str().to_owned(),
        _ => unreachable!(),
    };
    l_state
        .wait_for(|s| matches!(s, LaptopUiState::AwaitingFirstCode { .. }))
        .await
        .unwrap();
    l_handle.submit_code(&d_to_l).await.unwrap();
    let l_to_d = match &*l_state
        .wait_for(|s| matches!(s, LaptopUiState::ShowingSecondCode { .. }))
        .await
        .unwrap()
    {
        LaptopUiState::ShowingSecondCode { l_to_d_code, .. } => l_to_d_code.as_str().to_owned(),
        _ => unreachable!(),
    };
    d_handle.submit_code(&l_to_d).await.unwrap();

    assert_eq!(
        d_task.await.unwrap(),
        DesktopConnectionOutcome::AttemptConcluded(DesktopCloseReason::Delivered)
    );
    let delivered = l_task.await.unwrap().expect("laptop received invite");
    assert_eq!(
        delivered.raw_text.as_str(),
        copied.0.as_str(),
        "isolated interactive delivery must transmit exact identical shaman-v2- bytes"
    );
    assert_eq!(
        parse_staged_invite_v2(delivered.raw_text.as_str()).unwrap(),
        invite,
        "staged decoder must recover every record from interactive delivery verbatim"
    );
}
