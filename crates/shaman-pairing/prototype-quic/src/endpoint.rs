use super::*;
use stack::{
    ClientConfig, Endpoint, ServerConfig, TransportConfig,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
fn endpoints(c: &PqClientTls, s: &PqServerTls) -> (Endpoint, Endpoint) {
    policy(c, s);
    let mut t = TransportConfig::default();
    t.initial_mtu(1200)
        .min_mtu(1200)
        .mtu_discovery_config(None)
        .enable_segmentation_offload(false)
        .initial_rtt(ms(60));
    let t = Arc::new(t);
    let mut cc = ClientConfig::new(Arc::new(
        QuicClientConfig::with_initial(c.config.clone(), initial()).unwrap(),
    ));
    cc.transport_config(t.clone());
    let mut sc = ServerConfig::with_crypto(Arc::new(
        QuicServerConfig::with_initial(s.config.clone(), initial()).unwrap(),
    ));
    sc.transport_config(t);
    #[allow(unused_mut)]
    let mut cli = Endpoint::client(LOCAL.parse().unwrap()).unwrap();
    cli.set_default_client_config(cc);
    (cli, Endpoint::server(sc, LOCAL.parse().unwrap()).unwrap())
}
pub async fn attempt(
    c: &IdentitySigner,
    s: &IdentitySigner,
    case: &str,
    spent: &mut bool,
) -> Option<[u8; 32]> {
    if matches!(case, "race" | "separate") {
        race(c, s, case == "separate").await;
        return None;
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let ci = instrument(c.clone(), case == "bad-client", calls.clone());
    let si = instrument(s.clone(), case == "bad-server", Arc::default());
    let token = matches!(
        case,
        "prepare" | "commit" | "pin" | "bad-client" | "bad-server" | "finished"
    )
    .then(|| InviteToken::from_bytes([42; 32]));
    let ct = pq_client_config(
        if case == "pin" {
            c.fingerprint()
        } else {
            s.fingerprint()
        },
        &ci,
        token.as_ref(),
        vec![b"h3".to_vec()],
    )
    .unwrap();
    let eligible = if case == "withdrawn" { s } else { c };
    let st = pq_server_config(
        &si,
        Arc::new(Expected(eligible.identity().clone(), token.clone())),
        vec![b"h3".to_vec()],
        false,
    )
    .unwrap();
    let (client, server) = endpoints(&ct, &st);
    let sock = UdpSocket::bind(LOCAL).await.unwrap();
    let addr = sock.local_addr().unwrap();
    let admission = ServingHandshakeAdmission::new(Default::default());
    let start = Instant::now();
    let proxy = tokio::spawn(pump(
        sock,
        server.local_addr().unwrap(),
        start,
        case.to_string(),
    ));
    let dial = client.connect(addr, "test.invalid").unwrap();
    if case == "blocked" {
        tokio::select! {
          r=dial=>panic!("unexpected UDP outcome {:?}",r.err()),
          _=async {sleep(ms(30)).await;tcp(c,s,&admission).await;}=>{}
        }
        assert_eq!(calls.load(SeqCst), 0);
        println!(
            "fallback us={} free={}",
            start.elapsed().as_micros(),
            admission.available_slots()
        );
        proxy.abort();
        return None;
    }
    let listen = async {
        let mut incoming = server.accept().await.unwrap();
        assert!(!incoming.remote_address_validated());
        if case == "retry" {
            incoming.retry().unwrap();
            incoming = server.accept().await.unwrap();
            assert!(incoming.remote_address_validated());
        }
        let slot = admission.try_acquire_slot(ArrivalKind::Quic, None).unwrap();
        let result = timeout(slot.remaining(), incoming.accept().unwrap())
            .await
            .unwrap();
        if result.is_ok() {
            let _guard = slot.into_established();
            println!("accepted {}", start.elapsed().as_micros());
        }
        result
    };
    let (left, right) = tokio::join!(
        async {
            let r = dial.await;
            if r.is_ok() {
                println!("client-ready {}", start.elapsed().as_micros());
            }
            r
        },
        listen
    );
    println!("handshake-end");
    assert_eq!(admission.available_slots(), 64);
    let signs = calls.load(SeqCst);
    println!(
        "proofs client-signs={signs} server-verified={} client-checked={} client-proof-checks={}",
        ct.verifier.sig_verified_count(),
        st.verifier.eligibility_checks(),
        st.verifier.signature_verifications()
    );
    if matches!(case, "pin" | "bad-server" | "finished") {
        assert!(left.is_err() && right.is_err());
        assert_eq!(signs, 0);
        assert_eq!(st.verifier.eligibility_checks(), 0);
        match case {
            "pin" => assert_eq!(ct.verifier.wrong_pin_rejections(), 1),
            "bad-server" => assert!(matches!(
                ct.verifier.last_failure(),
                Some(PeerAuthFailure::FailedProof(_))
            )),
            _ => assert_eq!(ct.verifier.sig_verified_count(), 1),
        }
        proxy.abort();
        println!("rejected before client leaf {:?}", left.err());
        return None;
    }
    if matches!(case, "bad-client" | "withdrawn") {
        assert!(right.is_err());
        if case == "bad-client" {
            assert!(matches!(
                st.verifier.last_failure(),
                Some(PeerAuthFailure::FailedProof(_))
            ));
        } else {
            assert_eq!(
                st.verifier.last_failure(),
                Some(PeerAuthFailure::NotEligible)
            );
        }
        proxy.abort();
        println!(
            "rejected client client-ready={} {:?}",
            left.is_ok(),
            right.err()
        );
        return None;
    }
    let (a, b) = (left.unwrap(), right.unwrap());
    assert_eq!(signs, 1);
    assert_eq!(ct.verifier.sig_verified_count(), 1);
    assert_eq!(st.verifier.signature_verifications(), 1);
    checked_leaf(a.peer_identity().unwrap(), LeafRole::Server, s, None);
    checked_leaf(
        b.peer_identity().unwrap(),
        LeafRole::Client,
        c,
        token.as_ref(),
    );
    let mut x = [0; 32];
    let mut y = [0; 32];
    a.export_keying_material(&mut x, b"EXPORTER-prototype", b"")
        .unwrap();
    b.export_keying_material(&mut y, b"EXPORTER-prototype", b"")
        .unwrap();
    assert_eq!(x, y);
    println!("fresh mutual proof token={}", token.is_some());
    // Transport probe only. Carry a tokenless request and a model status on a raw stream.
    if matches!(case, "prepare" | "commit" | "revoked") {
        use shaman_pairing::EnrollmentPhase::{Commit, Prepare};
        let request = if case == "revoked" {
            b"health".to_vec()
        } else {
            serde_json::to_vec(&EnrollmentRequestV2 {
                protocol_version: shaman_protocol::PROTOCOL_VERSION,
                phase: if case == "prepare" { Prepare } else { Commit },
                hostname: None,
                offer: None,
            })
            .unwrap()
        };
        let (mut send, mut recv) = a.open_bi().await.unwrap();
        send.write_all(&request).await.unwrap();
        send.finish().unwrap();
        let (mut answer, mut input) = b.accept_bi().await.unwrap();
        let body = input.read_to_end(512).await.unwrap();
        let status = if case == "revoked" {
            assert_eq!(body, b"health");
            b"401"
        } else {
            let phase = serde_json::from_slice::<EnrollmentRequestV2>(&body)
                .unwrap()
                .phase;
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body)
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .len(),
                2
            );
            assert!(!*spent && token.is_some());
            if phase == Commit {
                *spent = true;
            }
            b"200"
        };
        answer.write_all(status).await.unwrap();
        answer.finish().unwrap();
        assert_eq!(recv.read_to_end(3).await.unwrap(), status);
        println!(
            "model status={} spent={spent}",
            std::str::from_utf8(status).unwrap()
        );
        if case == "revoked" {
            b.close(0u32.into(), b"removed");
            assert!(matches!(
                a.closed().await,
                stack::ConnectionError::ApplicationClosed(_)
            ));
            println!("revoked connection closed");
        }
    }
    proxy.abort();
    let _ = proxy.await;
    Some(x)
}

async fn race(c: &IdentitySigner, s: &IdentitySigner, separate: bool) {
    check_limits();
    let pool = ServingHandshakeAdmission::new(Default::default());
    let (ct, st) = pair(c, s, b"h3");
    let (client, server) = endpoints(&ct, &st);
    let addr = server.local_addr().unwrap();
    let dial = client.connect(addr, "test.invalid").unwrap();
    let slot = pool.try_acquire_slot(ArrivalKind::Quic, None).unwrap();
    let (a, b) = tokio::join!(dial, async {
        server.accept().await.unwrap().accept().unwrap().await
    });
    let (a, b) = (a.unwrap(), b.unwrap());
    let _established = slot.into_established();
    let (mut stream, _) = a.open_bi().await.unwrap();
    stream.write_all(b"1").await.unwrap();
    let (_, mut input) = b.accept_bi().await.unwrap();
    let mut byte = [0];
    input.read_exact(&mut byte).await.unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let key = s.clone();
    let signer = IdentitySigner::new(
        ScheduledSigner::spawn_hardware(
            move || Ok((key.identity().clone(), Slow(key, rx))),
            Default::default(),
        )
        .unwrap(),
    );
    let metrics = || signer.signing_metrics().unwrap();
    let held = (0..62)
        .map(|i| {
            pool.try_acquire_slot(
                [
                    ArrivalKind::Direct,
                    ArrivalKind::Wsl,
                    ArrivalKind::Relay,
                    ArrivalKind::Quic,
                ][i % 4],
                None,
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let alt;
    let listener = if separate {
        alt = endpoints(&ct, &st).1;
        &alt
    } else {
        &server
    };
    let dial = client
        .connect(listener.local_addr().unwrap(), "test.invalid")
        .unwrap();
    let inc = listener.accept().await.unwrap();
    sleep(ms(5)).await; // allow both Initials to queue before accept

    let quic = pool.try_acquire_slot(ArrivalKind::Quic, None).unwrap();
    // Bind the actual slot to this connection's synchronous rustls callback.
    let ctx = quic.sign_context();
    let scheduled = signer.clone();
    let wrapped = IdentitySigner::new(CallbackSigner::new(signer.identity().clone(), move |msg| {
        scheduled.sign_with_context(msg, &ctx)
    }));
    let (_, cfg) = pair(c, &wrapped, b"h3");
    let sc = ServerConfig::with_crypto(Arc::new(
        QuicServerConfig::with_initial(cfg.config, initial()).unwrap(),
    ));
    let cancellation = quic.cancel_token();
    let q = tokio::spawn(async move {
        let pending = tokio::task::spawn_blocking(move || inc.accept_with(Arc::new(sc)))
            .await
            .unwrap()?;
        pending.await
    });
    while metrics().active_jobs == 0 {
        sleep(ms(1)).await;
    }
    let args = (c.clone(), signer.clone(), pool.clone());
    let t = tokio::spawn(async move { tcp(&args.0, &args.1, &args.2).await });
    while metrics().waiting_inbound == 0 {
        sleep(ms(1)).await;
    }
    assert_eq!(pool.available_slots(), 0);
    for kind in [ArrivalKind::Quic, ArrivalKind::Direct] {
        assert!(matches!(
            pool.try_acquire_slot(kind, None),
            Err(AdmissionShed::CapacityFull)
        ));
    }
    let mut jobs = Vec::new();
    for _ in 0..15 {
        jobs.push(
            signer
                .submit_with_context(vec![3], &SignContext::inbound())
                .unwrap(),
        );
    }
    assert!(
        signer
            .submit_with_context(vec![4], &SignContext::inbound())
            .is_err()
    );
    let local = signer
        .submit_with_context(vec![5], &SignContext::local())
        .unwrap();
    assert!(local.effective_deadline() <= Instant::now() + DEFAULT_SIGN_TIMEOUT);
    assert_eq!(metrics().waiting_total(), 16);
    assert_eq!(metrics().inbound.evicted_for_local, 1);
    drop(jobs);
    assert_eq!(metrics().waiting_total(), 2);
    let watch = cancellation.clone();
    let start = Instant::now();
    let (stop, watchdog) = std::sync::mpsc::channel::<()>();
    // Independent of the async reactor and the endpoint lock.
    let timer = std::thread::spawn(move || {
        if watchdog.recv_timeout(ms(100)).is_err() {
            watch.cancel();
        }
    });
    stream.write_all(b"2").await.unwrap();
    input.read_exact(&mut byte).await.unwrap();
    assert_eq!(byte, [b'2']);
    let progressed = !cancellation.is_cancelled();
    println!(
        "separate={separate} stream-before-cancel={progressed} stream-us={} saturated=64",
        start.elapsed().as_micros()
    );
    let _ = stop.send(());
    timer.join().unwrap();
    if separate {
        assert!(progressed);
    }
    drop(quic);
    assert_eq!(pool.available_slots(), 1);
    assert!(q.await.unwrap().is_err());
    drop(dial);
    assert_eq!(metrics().active_jobs, 1);
    tx.send(()).unwrap(); // Discard late QUIC signature.
    tx.send(()).unwrap(); // Local.
    tx.send(()).unwrap(); // TCP.
    local.await.unwrap();
    t.await.unwrap();
    drop(held);
    let m = metrics();
    assert_eq!(m.spawned_workers, 1);
    assert_eq!(m.late_results_discarded, 1);
    assert_eq!(m.local.succeeded, 1);
    assert_eq!(m.inbound.succeeded, 1);
    assert_eq!(pool.available_slots(), 64);
    assert_eq!(s.fingerprint(), signer.fingerprint());
    println!(
        "race peak={} shed={} free={} peak-waiting={} cancelled={} late={} workers={} local={} tcp={} queue-us={}",
        pool.metrics_snapshot().peak_active_handshakes,
        pool.metrics_snapshot().total_shed(),
        pool.available_slots(),
        m.peak_waiting,
        m.inbound.cancelled,
        m.late_results_discarded,
        m.spawned_workers,
        m.local.succeeded,
        m.inbound.succeeded,
        m.queue_delay_max().as_micros()
    );
}
