//! Integration tests for staged `unstable-2` Relay protocol, full-pin routing,
//! PQ-only built-in HTTPS, bounded post-upgrade verification, and idempotent
//! legacy login cleanup (Issue #1139, Spec #1130, ADRs 0115-0117).

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    sync::Arc,
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, PublicKeyData};
use rustls::pki_types::{CertificateDer, ServerName};
use shaman_identity::{
    IdentityKind, IdentitySigner,
    testing::{all_deterministic_signers, all_fresh_signers, fresh_signer, reused_ml_dsa_87_pair},
};
use shaman_relay::{
    Admission, AdmissionRule, Identity, OperatorCommand, Outcome, RelayConfig, ScriptedProvider,
    TlsFiles, operate, start,
};
use shaman_relay_protocol::{
    self as protocol, Bytes, ENDPOINT_PATH, MAX_MESSAGE_LEN, NONCE_LEN, Refusal,
    SERVER_FINGERPRINT_HEADER, Side, Version,
    v2::{self, RelayMessage, ServerMessage},
};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{
        Message, client::IntoClientRequest, http::HeaderValue, protocol::WebSocketConfig,
    },
};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn loopback() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

fn octo() -> Identity {
    Identity {
        subject: "42".to_owned(),
        username: "octocat".to_owned(),
    }
}

fn hubot() -> Identity {
    Identity {
        subject: "99".to_owned(),
        username: "hubot".to_owned(),
    }
}

fn scripted_github() -> Arc<ScriptedProvider> {
    Arc::new(ScriptedProvider::new().standing_in_for("github"))
}

fn admit_provider(provider: &Arc<ScriptedProvider>) -> Admission {
    Admission::by([provider.clone() as Arc<dyn AdmissionRule>])
}

fn fast_config(
    db: &std::path::Path,
    public_address: &str,
    provider: &Arc<ScriptedProvider>,
) -> RelayConfig {
    RelayConfig::new(loopback(), db, public_address)
        .with_unstable_2()
        .with_connection_log(std::io::sink())
        .with_admission(admit_provider(provider))
        .with_greeting_timeout(Duration::from_secs(5))
        .with_send_timeout(Duration::from_secs(5))
        .with_join_timeout(Duration::from_secs(5))
        .with_keepalive(Duration::from_secs(60))
        .with_removal_interval(Duration::from_millis(20))
}

async fn connect_ws(addr: SocketAddr, header_fp: Option<&str>) -> WsStream {
    let url = format!("ws://{addr}{ENDPOINT_PATH}");
    let mut req = url.into_client_request().unwrap();
    if let Some(fp) = header_fp {
        req.headers_mut().insert(
            SERVER_FINGERPRINT_HEADER,
            HeaderValue::from_str(fp).unwrap(),
        );
    }
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_LEN))
        .max_frame_size(Some(MAX_MESSAGE_LEN));
    let (ws, _) = tokio_tungstenite::connect_async_with_config(req, Some(limits), false)
        .await
        .expect("connect websocket");
    ws
}

async fn send_v2(ws: &mut WsStream, msg: &ServerMessage) {
    let text = serde_json::to_string(msg).unwrap();
    ws.send(Message::Text(text.into())).await.unwrap();
}

async fn recv_v2(ws: &mut WsStream) -> RelayMessage {
    loop {
        match ws.next().await.expect("frame").expect("ok frame") {
            Message::Text(text) => {
                return serde_json::from_str(text.as_str()).expect("valid v2 RelayMessage");
            }
            Message::Ping(payload) => {
                ws.send(Message::Pong(payload)).await.unwrap();
            }
            Message::Pong(_) => {}
            other => panic!("unexpected frame: {other:?}"),
        }
    }
}

async fn prove_v2(
    addr: SocketAddr,
    public_address: &str,
    signer: &IdentitySigner,
) -> (WsStream, Option<protocol::Account>, [u8; NONCE_LEN]) {
    let mut ws = connect_ws(addr, Some(&signer.fingerprint().to_hex())).await;
    send_v2(
        &mut ws,
        &ServerMessage::Hello {
            versions: v2::SPOKEN.to_vec(),
            identity: Bytes(signer.identity().as_bytes().to_vec()),
        },
    )
    .await;
    let RelayMessage::Challenge {
        version,
        nonce,
        relay,
    } = recv_v2(&mut ws).await
    else {
        panic!("expected Challenge");
    };
    assert_eq!(version, v2::VERSION);
    assert_eq!(relay, public_address);
    let nonce_arr: [u8; NONCE_LEN] = nonce.0.try_into().expect("32-byte nonce");
    let sig = v2::sign_proof(signer, version, &relay, &nonce_arr).expect("sign proof");
    send_v2(
        &mut ws,
        &ServerMessage::Proof {
            signature: Bytes(sig),
        },
    )
    .await;
    let RelayMessage::Proven { login } = recv_v2(&mut ws).await else {
        panic!("expected Proven");
    };
    (ws, login, nonce_arr)
}

async fn log_in_v2(
    addr: SocketAddr,
    public_address: &str,
    provider: &ScriptedProvider,
    user: Identity,
    signer: &IdentitySigner,
    hostname: &str,
) -> (WsStream, protocol::Account) {
    let (mut ws, login, _) = prove_v2(addr, public_address, signer).await;
    assert!(login.is_none(), "first login starts unproven of an Account");
    send_v2(
        &mut ws,
        &ServerMessage::BeginLogin {
            hostname: hostname.to_owned(),
        },
    )
    .await;
    let RelayMessage::LoginStarted { user_code, .. } = recv_v2(&mut ws).await else {
        panic!("expected LoginStarted");
    };
    assert!(provider.approve(&user_code, user));
    let RelayMessage::LoginDone { account } = recv_v2(&mut ws).await else {
        panic!("expected LoginDone");
    };
    (ws, account)
}

#[tokio::test]
async fn all_four_strategies_complete_first_login_listing_join_and_forget() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("relay.db");
    let public_address = "https://relay.example.com";
    let provider = scripted_github();

    let relay = start(
        fast_config(&db, public_address, &provider),
        provider.clone(),
    )
    .await
    .unwrap();
    let addr = relay.address();

    let signers = all_fresh_signers();
    for (idx, signer) in signers.iter().enumerate() {
        let (mut ws, account) = log_in_v2(
            addr,
            public_address,
            &provider,
            octo(),
            signer,
            &format!("box-{idx}"),
        )
        .await;
        assert_eq!(account.username, "octocat");
        let _ = ws.close(None).await;
    }

    // Wait with strategy 0 (Hardware ML-DSA-87), list and join from strategy 2 (Hybrid) by full pin.
    let serving_signer = &signers[0];
    let joining_signer = &signers[2];

    let (mut waiting_ws, login, _) = prove_v2(addr, public_address, serving_signer).await;
    assert_eq!(login.as_ref().map(|a| a.username.as_str()), Some("octocat"));
    send_v2(&mut waiting_ws, &ServerMessage::Wait).await;
    assert_eq!(recv_v2(&mut waiting_ws).await, RelayMessage::Waiting);

    // List logins from joining_signer: sees all 3 other machines with full pins, waiting=true for box-0.
    let (mut list_ws, _, _) = prove_v2(addr, public_address, joining_signer).await;
    send_v2(&mut list_ws, &ServerMessage::ListLogins).await;
    let RelayMessage::Logins { logins, cut_short } = recv_v2(&mut list_ws).await else {
        panic!("expected Logins");
    };
    assert!(!cut_short);
    assert_eq!(logins.len(), 3);
    assert_eq!(logins[0].fingerprint, serving_signer.fingerprint());
    assert!(logins[0].waiting);
    let _ = list_ws.close(None).await;

    // Join by full 32-byte fingerprint pin.
    let (mut joining_ws, _, _) = prove_v2(addr, public_address, joining_signer).await;
    send_v2(
        &mut joining_ws,
        &ServerMessage::Join {
            server: serving_signer.fingerprint(),
        },
    )
    .await;

    let RelayMessage::Reach { join } = recv_v2(&mut waiting_ws).await else {
        panic!("expected Reach");
    };
    let (mut accept_ws, _, _) = prove_v2(addr, public_address, serving_signer).await;
    send_v2(&mut accept_ws, &ServerMessage::Accept { join }).await;

    assert_eq!(recv_v2(&mut accept_ws).await, RelayMessage::Joined);
    assert_eq!(recv_v2(&mut joining_ws).await, RelayMessage::Joined);

    // Binary frames flow both ways.
    joining_ws
        .send(Message::Binary(b"hello pq relay".to_vec().into()))
        .await
        .unwrap();
    let frame = accept_ws.next().await.unwrap().unwrap();
    assert_eq!(frame, Message::Binary(b"hello pq relay".to_vec().into()));
    accept_ws
        .send(Message::Binary(b"back to joiner".to_vec().into()))
        .await
        .unwrap();
    let frame = joining_ws.next().await.unwrap().unwrap();
    assert_eq!(frame, Message::Binary(b"back to joiner".to_vec().into()));

    let _ = joining_ws.close(None).await;
    let _ = accept_ws.close(None).await;
    let _ = waiting_ws.close(None).await;

    // Forget removes login by full fingerprint.
    let (mut forget_ws, _, _) = prove_v2(addr, public_address, serving_signer).await;
    send_v2(&mut forget_ws, &ServerMessage::Forget).await;
    assert_eq!(recv_v2(&mut forget_ws).await, RelayMessage::Forgotten);
    let _ = forget_ws.close(None).await;

    // Reconnecting now shows no standing login.
    let (mut check_ws, login, _) = prove_v2(addr, public_address, serving_signer).await;
    assert!(login.is_none());
    let _ = check_ws.close(None).await;

    relay.shutdown().await.unwrap();
}

#[tokio::test]
async fn altered_hints_changed_declaration_mutated_fields_replay_legacy_and_protocol_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("relay.db");
    let public_address = "https://relay.example.com";
    let provider = scripted_github();

    let relay = start(fast_config(&db, public_address, &provider), provider)
        .await
        .unwrap();
    let addr = relay.address();

    let (hw87, sw87) = reused_ml_dsa_87_pair([0x33; 32]);
    let other = fresh_signer(IdentityKind::HardwareMlDsa65);

    // 1. Altered / missing / malformed routing hint refused BEFORE challenge.
    for bad_header in [
        None,
        Some(""),
        Some("not-hex"),
        Some(&hw87.fingerprint().to_hex()[..32]),
        Some(&hw87.fingerprint().to_hex().to_uppercase()),
        Some(&other.fingerprint().to_hex()),
    ] {
        let mut ws = connect_ws(addr, bad_header).await;
        send_v2(
            &mut ws,
            &ServerMessage::Hello {
                versions: v2::SPOKEN.to_vec(),
                identity: Bytes(hw87.identity().as_bytes().to_vec()),
            },
        )
        .await;
        let reply = recv_v2(&mut ws).await;
        assert!(
            matches!(
                reply,
                RelayMessage::Refused {
                    refusal: Refusal::Unexpected,
                    ..
                }
            ),
            "bad header {bad_header:?} got {reply:?}"
        );
    }

    // 2. Changed declaration (hardware -> software on same ML-DSA-87 key) with
    //    matching software header, reusing hardware proof over the same challenge:
    //    MUST fail even on first use with no prior login/pin!
    {
        let mut ws = connect_ws(addr, Some(&sw87.fingerprint().to_hex())).await;
        send_v2(
            &mut ws,
            &ServerMessage::Hello {
                versions: v2::SPOKEN.to_vec(),
                identity: Bytes(sw87.identity().as_bytes().to_vec()),
            },
        )
        .await;
        let RelayMessage::Challenge {
            version,
            nonce,
            relay: challenged_relay,
        } = recv_v2(&mut ws).await
        else {
            panic!("expected Challenge");
        };
        let hw_sig = v2::sign_proof(&hw87, version, &challenged_relay, &nonce.0).unwrap();
        send_v2(
            &mut ws,
            &ServerMessage::Proof {
                signature: Bytes(hw_sig),
            },
        )
        .await;
        assert!(matches!(
            recv_v2(&mut ws).await,
            RelayMessage::Refused {
                refusal: Refusal::WrongProof,
                ..
            }
        ));
    }

    // 3. Each changed signed field (wrong relay address, mutated version field, corrupted hybrid halves) fails.
    {
        let mut ws = connect_ws(addr, Some(&hw87.fingerprint().to_hex())).await;
        send_v2(
            &mut ws,
            &ServerMessage::Hello {
                versions: v2::SPOKEN.to_vec(),
                identity: Bytes(hw87.identity().as_bytes().to_vec()),
            },
        )
        .await;
        let RelayMessage::Challenge { version, nonce, .. } = recv_v2(&mut ws).await else {
            panic!("expected Challenge");
        };
        // Signed for a different relay address
        let wrong_relay_sig =
            v2::sign_proof(&hw87, version, "https://other.example.com", &nonce.0).unwrap();
        send_v2(
            &mut ws,
            &ServerMessage::Proof {
                signature: Bytes(wrong_relay_sig),
            },
        )
        .await;
        assert!(matches!(
            recv_v2(&mut ws).await,
            RelayMessage::Refused {
                refusal: Refusal::WrongProof,
                ..
            }
        ));

        // Signed over a transcript with mutated protocol version ("unstable-1")
        let mut ws = connect_ws(addr, Some(&hw87.fingerprint().to_hex())).await;
        send_v2(
            &mut ws,
            &ServerMessage::Hello {
                versions: v2::SPOKEN.to_vec(),
                identity: Bytes(hw87.identity().as_bytes().to_vec()),
            },
        )
        .await;
        let RelayMessage::Challenge {
            nonce,
            relay: challenged_relay,
            ..
        } = recv_v2(&mut ws).await
        else {
            panic!("expected Challenge");
        };
        let mut bad_ver_transcript = Vec::new();
        bad_ver_transcript.extend_from_slice(v2::PROOF_CONTEXT);
        for part in [
            b"unstable-1".as_slice(),
            challenged_relay.as_bytes(),
            nonce.0.as_slice(),
            hw87.identity().as_bytes(),
        ] {
            bad_ver_transcript.extend_from_slice(&u32::try_from(part.len()).unwrap().to_be_bytes());
            bad_ver_transcript.extend_from_slice(part);
        }
        let bad_ver_sig = hw87.sign(&bad_ver_transcript).unwrap();
        send_v2(
            &mut ws,
            &ServerMessage::Proof {
                signature: Bytes(bad_ver_sig),
            },
        )
        .await;
        assert!(matches!(
            recv_v2(&mut ws).await,
            RelayMessage::Refused {
                refusal: Refusal::WrongProof,
                ..
            }
        ));

        // Corrupting either half (ML-DSA-65 or P-256) of a hybrid proof fails on the live relay.
        let hybrid = fresh_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512);
        for corrupt_p256 in [false, true] {
            let mut ws = connect_ws(addr, Some(&hybrid.fingerprint().to_hex())).await;
            send_v2(
                &mut ws,
                &ServerMessage::Hello {
                    versions: v2::SPOKEN.to_vec(),
                    identity: Bytes(hybrid.identity().as_bytes().to_vec()),
                },
            )
            .await;
            let RelayMessage::Challenge {
                version,
                nonce,
                relay: challenged_relay,
            } = recv_v2(&mut ws).await
            else {
                panic!("expected Challenge");
            };
            let mut sig = v2::sign_proof(&hybrid, version, &challenged_relay, &nonce.0).unwrap();
            if corrupt_p256 {
                let last = sig.len() - 1;
                sig[last] ^= 0x01;
            } else {
                sig[0] ^= 0x01;
            }
            send_v2(
                &mut ws,
                &ServerMessage::Proof {
                    signature: Bytes(sig),
                },
            )
            .await;
            assert!(matches!(
                recv_v2(&mut ws).await,
                RelayMessage::Refused {
                    refusal: Refusal::WrongProof,
                    ..
                }
            ));
        }
    }

    // 4. Replay across connections fails because every connection issues a fresh 32-byte nonce.
    {
        let mut ws1 = connect_ws(addr, Some(&hw87.fingerprint().to_hex())).await;
        send_v2(
            &mut ws1,
            &ServerMessage::Hello {
                versions: v2::SPOKEN.to_vec(),
                identity: Bytes(hw87.identity().as_bytes().to_vec()),
            },
        )
        .await;
        let RelayMessage::Challenge {
            version,
            nonce: nonce1,
            relay: relay1,
        } = recv_v2(&mut ws1).await
        else {
            panic!("expected Challenge");
        };
        let sig1 = v2::sign_proof(&hw87, version, &relay1, &nonce1.0).unwrap();
        send_v2(
            &mut ws1,
            &ServerMessage::Proof {
                signature: Bytes(sig1.clone()),
            },
        )
        .await;
        assert!(matches!(
            recv_v2(&mut ws1).await,
            RelayMessage::Proven { .. }
        ));
        let _ = ws1.close(None).await;

        let mut ws2 = connect_ws(addr, Some(&hw87.fingerprint().to_hex())).await;
        send_v2(
            &mut ws2,
            &ServerMessage::Hello {
                versions: v2::SPOKEN.to_vec(),
                identity: Bytes(hw87.identity().as_bytes().to_vec()),
            },
        )
        .await;
        let RelayMessage::Challenge { nonce: nonce2, .. } = recv_v2(&mut ws2).await else {
            panic!("expected Challenge");
        };
        assert_ne!(nonce1.0, nonce2.0, "fresh 32-byte connection nonce");
        send_v2(
            &mut ws2,
            &ServerMessage::Proof {
                signature: Bytes(sig1),
            },
        )
        .await;
        assert!(matches!(
            recv_v2(&mut ws2).await,
            RelayMessage::Refused {
                refusal: Refusal::WrongProof,
                ..
            }
        ));
    }

    // 5. Legacy algorithms (standalone P-256, P-384, Ed25519) refused BEFORE challenge.
    for alg in [
        &rcgen::PKCS_ECDSA_P256_SHA256,
        &rcgen::PKCS_ECDSA_P384_SHA384,
        &rcgen::PKCS_ED25519,
    ] {
        let spki = KeyPair::generate_for(alg)
            .unwrap()
            .subject_public_key_info();
        let fp = protocol::fingerprint(&spki);
        let mut ws = connect_ws(addr, Some(&fp)).await;
        send_v2(
            &mut ws,
            &ServerMessage::Hello {
                versions: v2::SPOKEN.to_vec(),
                identity: Bytes(spki),
            },
        )
        .await;
        assert!(matches!(
            recv_v2(&mut ws).await,
            RelayMessage::Refused {
                refusal: Refusal::UnsupportedKey,
                ..
            }
        ));
    }

    // 6. Protocol refusal: unstable-1 client -> Side::Server behind; unstable-3 -> Side::Relay behind.
    {
        let mut ws = connect_ws(addr, Some(&hw87.fingerprint().to_hex())).await;
        let v1_hello = serde_json::to_string(&protocol::ServerMessage::Hello {
            versions: vec![Version::Unstable(1)],
            key: Bytes(vec![0x30, 0x59]),
        })
        .unwrap();
        ws.send(Message::Text(v1_hello.into())).await.unwrap();
        assert!(matches!(
            recv_v2(&mut ws).await,
            RelayMessage::Refused {
                refusal: Refusal::VersionNotSupported {
                    behind: Side::Server,
                    ..
                },
                ..
            }
        ));

        let mut ws = connect_ws(addr, Some(&hw87.fingerprint().to_hex())).await;
        send_v2(
            &mut ws,
            &ServerMessage::Hello {
                versions: vec![Version::Unstable(3)],
                identity: Bytes(hw87.identity().as_bytes().to_vec()),
            },
        )
        .await;
        assert!(matches!(
            recv_v2(&mut ws).await,
            RelayMessage::Refused {
                refusal: Refusal::VersionNotSupported {
                    behind: Side::Relay,
                    ..
                },
                ..
            }
        ));
    }

    relay.shutdown().await.unwrap();
}

#[tokio::test]
async fn sixty_four_ml_dsa_87_logins_fit_within_64_kib_listing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("relay.db");
    let public_address = "https://relay.example.com";
    let provider = scripted_github();

    // Cap at 65 so 1 caller sees all 64 other ML-DSA-87 logins listed at once.
    let relay = start(
        fast_config(&db, public_address, &provider)
            .with_logins_per_account(NonZeroU32::new(65).unwrap()),
        provider.clone(),
    )
    .await
    .unwrap();
    let addr = relay.address();

    let caller = fresh_signer(IdentityKind::SoftwareMlDsa87);
    let (mut caller_ws, _) =
        log_in_v2(addr, public_address, &provider, octo(), &caller, "caller").await;

    let mut expected_pins = Vec::with_capacity(64);
    for idx in 0..64u8 {
        let mut seed = [0u8; 32];
        seed[0] = idx;
        seed[1] = 0x99;
        let signer =
            shaman_identity::testing::deterministic_signer(IdentityKind::SoftwareMlDsa87, seed);
        expected_pins.push(signer.fingerprint());
        let hostname = format!("ml-dsa-87-host-{idx:02}-{}", "🦀".repeat(40));
        let (mut ws, _) =
            log_in_v2(addr, public_address, &provider, octo(), &signer, &hostname).await;
        let _ = ws.close(None).await;
    }

    send_v2(&mut caller_ws, &ServerMessage::ListLogins).await;
    let raw_text = loop {
        match caller_ws.next().await.unwrap().unwrap() {
            Message::Text(text) => break text,
            Message::Ping(p) => caller_ws.send(Message::Pong(p)).await.unwrap(),
            Message::Pong(_) => {}
            other => panic!("unexpected: {other:?}"),
        }
    };
    assert!(
        raw_text.len() <= MAX_MESSAGE_LEN,
        "64-login wire message {} bytes > {MAX_MESSAGE_LEN}",
        raw_text.len()
    );
    // Verify raw JSON supplies no trusted strategy/algorithm fields.
    assert!(!raw_text.contains("strategy"));
    assert!(!raw_text.contains("algorithm"));

    let RelayMessage::Logins { logins, cut_short } =
        serde_json::from_str(raw_text.as_str()).unwrap()
    else {
        panic!("expected Logins");
    };
    assert!(!cut_short);
    assert_eq!(logins.len(), 64);
    for pin in &expected_pins {
        assert!(logins.iter().any(|l| l.fingerprint == *pin));
    }

    let _ = caller_ws.close(None).await;
    relay.shutdown().await.unwrap();
}

#[tokio::test]
async fn built_in_https_listener_requires_tls13_x25519mlkem768_and_normal_webpki() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("relay.db");

    // Mint a local test CA and a server cert signed by it for "relay.test".
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_issuer = Issuer::from_params(&ca_params, &ca_key);

    let leaf_key = KeyPair::generate().unwrap();
    let leaf_params = CertificateParams::new(vec!["relay.test".to_owned()]).unwrap();
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_issuer).unwrap();

    let to_pem = |label: &str, der: &[u8]| {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(der);
        let mut out = format!("-----BEGIN {label}-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            out.push_str(std::str::from_utf8(chunk).unwrap());
            out.push('\n');
        }
        out.push_str(&format!("-----END {label}-----\n"));
        out
    };
    let chain_path = dir.path().join("fullchain.pem");
    let key_path = dir.path().join("privkey.pem");
    std::fs::write(
        &chain_path,
        format!(
            "{}{}",
            to_pem("CERTIFICATE", leaf_cert.der()),
            to_pem("CERTIFICATE", ca_cert.der())
        ),
    )
    .unwrap();
    std::fs::write(&key_path, to_pem("PRIVATE KEY", &leaf_key.serialize_der())).unwrap();

    let provider = scripted_github();
    let public_address = "https://relay.test";

    let relay = start(
        fast_config(&db, public_address, &provider).with_tls(TlsFiles::new(&chain_path, &key_path)),
        provider,
    )
    .await
    .unwrap();
    let addr = relay.address();

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(ca_cert.der().to_vec()))
        .unwrap();

    // 1. PQ TLS 1.3 client (X25519MLKEM768) trusting CA succeeds and completes unstable-2 proof.
    {
        let mut client_cfg =
            rustls::ClientConfig::builder_with_provider(shaman_tls::pq_relay_https_provider())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_root_certificates(roots.clone())
                .with_no_client_auth();
        client_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let connector = TlsConnector::from(Arc::new(client_cfg));
        let tcp = TcpStream::connect(addr).await.unwrap();
        let tls = connector
            .connect(ServerName::try_from("relay.test").unwrap(), tcp)
            .await
            .expect("PQ TLS 1.3 handshake succeeds");
        assert_eq!(
            tls.get_ref()
                .1
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            rustls::NamedGroup::X25519MLKEM768
        );
        let signer = fresh_signer(IdentityKind::SoftwareMlDsa87);
        let mut req = format!("wss://relay.test{ENDPOINT_PATH}")
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            SERVER_FINGERPRINT_HEADER,
            HeaderValue::from_str(&signer.fingerprint().to_hex()).unwrap(),
        );
        let (mut ws, _) =
            tokio_tungstenite::client_async_with_config(req, tls, Some(WebSocketConfig::default()))
                .await
                .expect("websocket upgrade over PQ HTTPS");
        ws.send(Message::Text(
            serde_json::to_string(&ServerMessage::Hello {
                versions: v2::SPOKEN.to_vec(),
                identity: Bytes(signer.identity().as_bytes().to_vec()),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
        let Message::Text(text) = ws.next().await.unwrap().unwrap() else {
            panic!("expected challenge text");
        };
        let RelayMessage::Challenge { version, .. } = serde_json::from_str(&text).unwrap() else {
            panic!("expected Challenge");
        };
        assert_eq!(version, v2::VERSION);
        let _ = ws.close(None).await;
    }

    // 2. Classical-only TLS 1.3 client (no X25519MLKEM768) is refused with no fallback.
    {
        let mut client_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            shaman_tls::testing::ring_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots.clone())
        .with_no_client_auth();
        client_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let connector = TlsConnector::from(Arc::new(client_cfg));
        let tcp = TcpStream::connect(addr).await.unwrap();
        let res = connector
            .connect(ServerName::try_from("relay.test").unwrap(), tcp)
            .await;
        assert!(res.is_err(), "classical TLS 1.3 must be rejected");
    }

    // 3. TLS 1.2 client is refused.
    {
        let mut client_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            shaman_tls::testing::ring_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        client_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let connector = TlsConnector::from(Arc::new(client_cfg));
        let tcp = TcpStream::connect(addr).await.unwrap();
        let res = connector
            .connect(ServerName::try_from("relay.test").unwrap(), tcp)
            .await;
        assert!(res.is_err(), "TLS 1.2 must be rejected");
    }

    // 4. Normal WebPKI check: PQ client with empty root store rejects untrusted CA.
    {
        let mut client_cfg =
            rustls::ClientConfig::builder_with_provider(shaman_tls::pq_relay_https_provider())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth();
        client_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let connector = TlsConnector::from(Arc::new(client_cfg));
        let tcp = TcpStream::connect(addr).await.unwrap();
        let err = connector
            .connect(ServerName::try_from("relay.test").unwrap(), tcp)
            .await
            .expect_err("untrusted CA must be rejected");
        assert!(
            err.get_ref()
                .and_then(|e| e.downcast_ref::<rustls::Error>())
                .is_some_and(|e| matches!(e, rustls::Error::InvalidCertificate(_))),
            "expected InvalidCertificate, got {err:?}"
        );
    }

    relay.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_idempotently_purges_legacy_logins_and_preserves_accounts_and_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("relay.db");
    let public_address = "https://relay.example.com";
    let provider = scripted_github();

    // Step 1: Run a pre-cutover unstable-1 relay with cap = 2, fill both slots with legacy P-256 logins,
    // and remove one via operator command while stopped to leave a legacy removal record too.
    let v1_relay = start(
        RelayConfig::new(loopback(), &db, public_address)
            .with_connection_log(std::io::sink())
            .with_admission(admit_provider(&provider))
            .with_logins_per_account(NonZeroU32::new(2).unwrap()),
        provider.clone(),
    )
    .await
    .unwrap();
    let v1_addr = v1_relay.address();
    let legacy_key_1 = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let legacy_key_2 = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    for (key, host) in [(&legacy_key_1, "old-1"), (&legacy_key_2, "old-2")] {
        let spki = key.subject_public_key_info();
        let fp = protocol::fingerprint(&spki);
        let mut ws = connect_ws(v1_addr, Some(&fp)).await;
        let hello = serde_json::to_string(&protocol::ServerMessage::Hello {
            versions: protocol::SPOKEN.to_vec(),
            key: Bytes(spki.clone()),
        })
        .unwrap();
        ws.send(Message::Text(hello.into())).await.unwrap();
        let Message::Text(ch) = ws.next().await.unwrap().unwrap() else {
            panic!("expected challenge");
        };
        let protocol::RelayMessage::Challenge { nonce, relay, .. } =
            serde_json::from_str(&ch).unwrap()
        else {
            panic!("expected v1 Challenge");
        };
        let sig = rcgen::SigningKey::sign(key, &protocol::proof_message(&relay, &nonce.0, &spki))
            .unwrap();
        let proof = serde_json::to_string(&protocol::ServerMessage::Proof {
            signature: Bytes(sig),
        })
        .unwrap();
        ws.send(Message::Text(proof.into())).await.unwrap();
        let _ = ws.next().await.unwrap().unwrap(); // Proven
        let begin = serde_json::to_string(&protocol::ServerMessage::BeginLogin {
            hostname: host.to_owned(),
        })
        .unwrap();
        ws.send(Message::Text(begin.into())).await.unwrap();
        let Message::Text(started) = ws.next().await.unwrap().unwrap() else {
            panic!("expected LoginStarted");
        };
        let protocol::RelayMessage::LoginStarted { user_code, .. } =
            serde_json::from_str(&started).unwrap()
        else {
            panic!("expected v1 LoginStarted");
        };
        assert!(provider.approve(&user_code, octo()));
        let _ = ws.next().await.unwrap().unwrap(); // LoginDone
        let _ = ws.close(None).await;
    }
    let account_id_before = v1_relay.store().accounts().await.unwrap()[0].id;
    assert_eq!(v1_relay.store().logins().await.unwrap().len(), 2);
    v1_relay.shutdown().await.unwrap();

    // Remove one legacy login while stopped so a legacy row exists in `removed_logins` too.
    let fp1 = protocol::fingerprint(&legacy_key_1.subject_public_key_info());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let outcome = operate(
        &db,
        OperatorCommand::Logins(shaman_relay::LoginsCommand::Remove {
            fingerprint: fp1,
            confirmation: Default::default(),
        }),
        &mut out,
        &mut err,
    )
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Done);

    // Step 2: Upgrade to unstable-2 on the same database (cap still 2, absent legacy machine never returns).
    let v2_relay = start(
        fast_config(&db, public_address, &provider)
            .with_logins_per_account(NonZeroU32::new(2).unwrap()),
        provider.clone(),
    )
    .await
    .unwrap();
    // Legacy login and removal record are gone, freeing full capacity while preserving the Account!
    assert!(v2_relay.store().logins().await.unwrap().is_empty());
    let accounts = v2_relay.store().accounts().await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].id, account_id_before);
    assert_eq!(accounts[0].subject, "42");

    // Two fresh PQ machines can now fill the freed cap under the preserved Account.
    let pq1 = fresh_signer(IdentityKind::HardwareMlDsa87);
    let pq2 = fresh_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512);
    for (signer, host) in [(&pq1, "pq-1"), (&pq2, "pq-2")] {
        let (mut ws, account) = log_in_v2(
            v2_relay.address(),
            public_address,
            &provider,
            octo(),
            signer,
            host,
        )
        .await;
        assert_eq!(account.username, "octocat");
        let _ = ws.close(None).await;
    }
    assert_eq!(v2_relay.store().logins().await.unwrap().len(), 2);
    assert_eq!(
        v2_relay.store().accounts().await.unwrap()[0].id,
        account_id_before
    );
    v2_relay.shutdown().await.unwrap();

    // Step 3: Restarting unstable-2 again is idempotent — both PQ logins survive untouched.
    let v2_restarted = start(
        fast_config(&db, public_address, &provider)
            .with_logins_per_account(NonZeroU32::new(2).unwrap()),
        provider,
    )
    .await
    .unwrap();
    assert_eq!(v2_restarted.store().logins().await.unwrap().len(), 2);
    let (mut ws, login, _) = prove_v2(v2_restarted.address(), public_address, &pq1).await;
    assert_eq!(login.as_ref().map(|a| a.username.as_str()), Some("octocat"));
    let _ = ws.close(None).await;
    v2_restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn operator_removal_by_full_pin_cuts_active_v2_connection_and_join_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("relay.db");
    let public_address = "https://relay.example.com";
    let provider = scripted_github();

    let relay = start(
        fast_config(&db, public_address, &provider),
        provider.clone(),
    )
    .await
    .unwrap();
    let addr = relay.address();

    let octo_srv = fresh_signer(IdentityKind::SoftwareMlDsa87);
    let hubot_srv = fresh_signer(IdentityKind::HardwareMlDsa65);
    let (mut octo_ws, _) = log_in_v2(
        addr,
        public_address,
        &provider,
        octo(),
        &octo_srv,
        "octo-box",
    )
    .await;
    send_v2(&mut octo_ws, &ServerMessage::Wait).await;
    assert_eq!(recv_v2(&mut octo_ws).await, RelayMessage::Waiting);

    let (mut hubot_ws, _) = log_in_v2(
        addr,
        public_address,
        &provider,
        hubot(),
        &hubot_srv,
        "hubot-box",
    )
    .await;
    // Different accounts cannot join even by full pin.
    send_v2(
        &mut hubot_ws,
        &ServerMessage::Join {
            server: octo_srv.fingerprint(),
        },
    )
    .await;
    assert!(matches!(
        recv_v2(&mut hubot_ws).await,
        RelayMessage::Refused {
            refusal: Refusal::DifferentAccounts,
            ..
        }
    ));
    let _ = hubot_ws.close(None).await;

    // Operator removes octo_srv by its full 64-hex pin -> waiting connection is cut cleanly!
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let outcome = operate(
        &db,
        OperatorCommand::Logins(shaman_relay::LoginsCommand::Remove {
            fingerprint: octo_srv.fingerprint().to_hex(),
            confirmation: Default::default(),
        }),
        &mut out,
        &mut err,
    )
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Done);

    assert!(matches!(
        recv_v2(&mut octo_ws).await,
        RelayMessage::Refused {
            refusal: Refusal::LoginNeeded,
            ..
        }
    ));

    relay.shutdown().await.unwrap();
}

#[tokio::test]
async fn bounded_verification_handles_concurrent_valid_and_invalid_proofs_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("relay.db");
    let public_address = "https://relay.example.com";
    let provider = scripted_github();

    let relay = start(
        fast_config(&db, public_address, &provider)
            .with_verifications_at_once(NonZeroU32::new(2).unwrap())
            .with_verification_queue_capacity(2),
        provider,
    )
    .await
    .unwrap();
    let addr = relay.address();

    let signers = all_deterministic_signers([0x5a; 32]);
    let mut handles = Vec::new();
    for i in 0..16usize {
        let signer = signers[i % signers.len()].clone();
        let bad = i % 2 == 1;
        handles.push(tokio::spawn(async move {
            let mut ws = connect_ws(addr, Some(&signer.fingerprint().to_hex())).await;
            send_v2(
                &mut ws,
                &ServerMessage::Hello {
                    versions: v2::SPOKEN.to_vec(),
                    identity: Bytes(signer.identity().as_bytes().to_vec()),
                },
            )
            .await;
            let RelayMessage::Challenge {
                version,
                nonce,
                relay: challenged_relay,
            } = recv_v2(&mut ws).await
            else {
                panic!("expected Challenge");
            };
            let mut sig = v2::sign_proof(&signer, version, &challenged_relay, &nonce.0).unwrap();
            if bad {
                sig[0] ^= 0x01;
            }
            send_v2(
                &mut ws,
                &ServerMessage::Proof {
                    signature: Bytes(sig),
                },
            )
            .await;
            let reply = recv_v2(&mut ws).await;
            let _ = ws.close(None).await;
            (bad, reply)
        }));
    }
    for handle in handles {
        let (bad, reply) = handle.await.unwrap();
        if bad {
            assert!(matches!(
                reply,
                RelayMessage::Refused {
                    refusal: Refusal::WrongProof | Refusal::Unavailable,
                    ..
                }
            ));
        } else {
            assert!(matches!(
                reply,
                RelayMessage::Proven { .. }
                    | RelayMessage::Refused {
                        refusal: Refusal::Unavailable,
                        ..
                    }
            ));
        }
    }

    // After the burst subsides, capacity is 100% recovered: every strategy succeeds cleanly.
    for signer in &signers {
        let (mut ws, _, _) = prove_v2(addr, public_address, signer).await;
        let _ = ws.close(None).await;
    }

    relay.shutdown().await.unwrap();
}
