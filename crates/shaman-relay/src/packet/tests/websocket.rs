use super::*;
use crate::{TlsFiles, tls};
use axum::{Router, extract::WebSocketUpgrade, http::HeaderMap, routing::get};
use shaman_pairing::relay::{PacketDialer, PacketLeg, v2::PqDialer};
use shaman_relay_protocol::{
    ENDPOINT_PATH, MAX_MESSAGE_LEN, SERVER_FINGERPRINT_HEADER,
    v3::{CloseReason, Frame},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

const LIMIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn packet_join_through_https_only_proxy() {
    timeout(Duration::from_secs(15), exercise(false))
        .await
        .unwrap()
}

#[tokio::test]
async fn failed_validation_releases_the_replacement_and_its_peer() {
    timeout(LIMIT, exercise(true)).await.unwrap()
}

async fn exercise(reject_path: bool) {
    let dir = tempfile::tempdir().unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    // Distinguish issuer and leaf so Windows does not treat the leaf as self-signed.
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Fixture root");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let root = params.self_signed(&key).unwrap();
    let issuer = rcgen::Issuer::from_params(&params, &key);
    let leaf = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["relay.example".into()])
        .unwrap()
        .signed_by(&leaf, &issuer)
        .unwrap();
    let files = TlsFiles::new(dir.path().join("cert"), dir.path().join("key"));
    use base64::Engine;
    let pem = |name, bytes: &[u8]| {
        format!(
            "-----BEGIN {name}-----\n{}\n-----END {name}-----\n",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    };
    std::fs::write(files.certificate_chain(), pem("CERTIFICATE", cert.der())).unwrap();
    std::fs::write(
        files.private_key(),
        pem("PRIVATE KEY", &leaf.serialize_der()),
    )
    .unwrap();
    let config = tls::server_config_pq(Arc::new(tls::Certificate::load(files.clone()).unwrap()));
    let running = start_with(
        &dir,
        2,
        4,
        Arc::new(ScriptedProvider::new().standing_in_for("fixture")),
        |c| c.with_tls(files),
    )
    .await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    // The staged route has no registration on the real listener.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = listener.local_addr().unwrap();
    let listener = tls::TlsListener::new(listener, config, LIMIT, 4).unwrap();
    let (app, mut ended) = staged(relay, server.account, pump::Timings::default().idle);
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dialer = PqDialer::new()
        .with_extra_roots(vec![root.der().clone()])
        .with_proxy(
            reqwest::Proxy::https(format!("http://{}", proxy.local_addr().unwrap())).unwrap(),
        );
    let live = running.address();
    let (cut, mut tunnel) = mpsc::channel(1);
    let tunnels = tokio::spawn(async move {
        let mut tasks = tokio::task::JoinSet::new();
        for (index, addr) in [
            target, target, target, target, live, live, live, target, target,
        ]
        .into_iter()
        .enumerate()
        {
            let (mut client, _) = proxy.accept().await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                assert!(header.len() < 4096);
                header.push(client.read_u8().await.unwrap());
            }
            assert!(header.starts_with(b"CONNECT relay.example:443 HTTP/1.1\r\n"));
            let mut upstream = TcpStream::connect(addr).await.unwrap();
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let (interrupt, lost) = tokio::sync::oneshot::channel();
            if index == 1 {
                cut.send(interrupt).await.unwrap();
            }
            tasks.spawn(async move {
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
                    Ok(()) = lost => {}
                }
            });
        }
        tasks.join_all().await;
    });
    let packets = PacketDialer::new(&dialer, ADDRESS, LIMIT);
    let mut wait = packets.wait(&server.signer).await.unwrap();
    let (call, take) = tokio::join!(
        packets.join(&caller.signer, server.signer.fingerprint()),
        async {
            packets
                .accept(&server.signer, wait.reach().await.unwrap())
                .await
        }
    );
    let mut left = call.unwrap();
    let mut right = take.unwrap();
    assert_eq!(
        running.workload_metrics().unwrap().verification.succeeded,
        3
    );
    assert!(left.recovery().association == right.recovery().association);
    assert!(!left.try_send(&[]));
    assert!(!left.try_send(&[0; 1201]));
    assert!(left.try_send(&[1; 1200]));
    assert!(left.try_send(&[2]));
    assert!(right.try_send(&[3; 1200]));
    assert_eq!(right.recv().await.unwrap().as_ref(), &[1; 1200]);
    assert_eq!(right.recv().await.unwrap().as_ref(), &[2]);
    assert_eq!(left.recv().await.unwrap().as_ref(), &[3; 1200]);
    let before = left.recovery();
    tunnel.recv().await.unwrap().send(()).unwrap();
    left.closed().await;
    ended.recv().await.unwrap();
    assert!(!left.try_send(&[9]));
    // The alternative must start even before the fourth proof. Only a
    // fresh round trip on this new tunnel may publish the replacement.
    let (started, alternative) = tokio::sync::oneshot::channel();
    let repair = packets.recover(
        &caller.signer,
        left,
        || {
            assert_eq!(
                running.workload_metrics().unwrap().verification.succeeded,
                3
            );
            started.send(()).unwrap();
        },
        async |candidate| {
            assert!(candidate.try_send(&[5]));
            assert_eq!(candidate.recv().await.unwrap().as_ref(), &[6]);
            if reject_path {
                Err(Refusal::Unexpected)
            } else {
                Ok(())
            }
        },
    );
    let probe = async {
        alternative.await.unwrap();
        assert_eq!(right.recv().await.unwrap().as_ref(), &[5]);
        assert!(right.try_send(&[6]));
    };
    let (result, ()) = tokio::join!(repair, probe);
    if reject_path {
        assert_eq!(result.err(), Some(Refusal::Unexpected));
        right.closed().await;
        assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
        assert!(matches!(
            packets
                .recover(
                    &server.signer,
                    right,
                    || panic!("explicit cut"),
                    async |_| panic!("no path")
                )
                .await,
            Err(Refusal::NotWaiting)
        ));
        tunnels.abort();
        task.abort();
        drop(wait);
        running.shutdown().await.unwrap();
        return;
    }
    let left = result.unwrap();
    assert_eq!(
        running.workload_metrics().unwrap().verification.succeeded,
        4
    );
    assert_eq!(left.recovery().generation.get(), 2);
    assert!(left.recovery().association == before.association);
    assert!(left.recovery().credential != before.credential);
    byte_traffic(&dialer, &caller, &server, &left).await;
    left.release().await.unwrap();
    right.closed().await;
    assert!(right.recv().await.is_none());
    assert!(!right.try_send(&[1]));

    // The independent wait survives a release. Shutdown interrupts both
    // replacement legs and the wait without entering loss recovery.
    let (call, take) = tokio::join!(
        packets.join(&caller.signer, server.signer.fingerprint()),
        async {
            packets
                .accept(&server.signer, wait.reach().await.unwrap())
                .await
        }
    );
    let (left, right) = (call.unwrap(), take.unwrap());
    for _ in 0..32 {
        assert!(left.try_send(&[6; 1200]));
    }
    assert!(!left.try_send(&[7]));
    running.stopping.send_replace(true);
    tokio::join!(left.closed(), right.closed());
    assert!(wait.reach().await.is_err());
    drop(wait);
    tunnels.await.unwrap();
    assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
    task.abort();
    running.shutdown().await.unwrap();
}

async fn byte_traffic(dialer: &PqDialer, caller: &Device, server: &Device, leg: &PacketLeg) {
    use axum::http::{Request, Response};
    use shaman_relay_protocol::v2::{RelayMessage, ServerMessage};
    let (mut wait, _) = dialer.open(ADDRESS, &server.signer, LIMIT).await.unwrap();
    wait.say(&ServerMessage::Wait).await.unwrap();
    assert!(matches!(wait.hear().await, Some(RelayMessage::Waiting)));
    let (left, right) = tokio::join!(
        dialer.join(
            ADDRESS,
            &caller.signer,
            server.signer.fingerprint(),
            LIMIT,
            Default::default()
        ),
        async {
            let Some(RelayMessage::Reach { join }) = wait.hear().await else {
                panic!("missing byte reach")
            };
            dialer
                .accept(ADDRESS, &server.signer, join.0, LIMIT, Default::default())
                .await
        }
    );
    let mut sent = 0;
    let load = async {
        loop {
            sent += usize::from(leg.try_send(&[4; 1200]));
            tokio::task::yield_now().await;
        }
    };
    let client = async {
        let (mut client, driver) = h2::client::handshake(left.unwrap()).await.unwrap();
        let (answer, _) = client
            .send_request(
                Request::get("https://fixture.example/").body(()).unwrap(),
                true,
            )
            .unwrap();
        tokio::select! {
            result=driver=>panic!("byte join ended: {result:?}"),
            reply=answer=>assert_eq!(reply.unwrap().status(),200),
        }
    };
    let serving = async {
        let mut conn = h2::server::handshake(right.unwrap()).await.unwrap();
        let (_, mut response) = conn.accept().await.unwrap().unwrap();
        response.send_response(Response::new(()), true).unwrap();
        conn.accept().await;
    };
    tokio::select! {
        _=client=>{},
        _=serving=>panic!("byte stream closed"),
        _=load=>unreachable!(),
    }
    assert!(sent > 0);
}

fn staged(relay: Arc<Relay>, hint: i64, idle: Duration) -> (Router, mpsc::Receiver<()>) {
    // Synchronize assertions with the pump dropping its lease. TCP teardown
    // alone doesn't tell the test when the shard has released capacity.
    let (ended, done) = mpsc::channel(16);
    let app = Router::new().route(
        ENDPOINT_PATH,
        get(move |headers: HeaderMap, ws: WebSocketUpgrade| async move {
            let named = crate::connection::named_fingerprint(&headers);
            ws.write_buffer_size(0)
                .max_write_buffer_size(2 * MAX_MESSAGE_LEN)
                .max_frame_size(MAX_MESSAGE_LEN)
                .max_message_size(MAX_MESSAGE_LEN)
                .on_upgrade(move |socket| async move {
                    pump::converse(
                        socket,
                        relay,
                        hint,
                        Role::Serving,
                        named,
                        pump::Timings {
                            idle,
                            ..Default::default()
                        },
                    )
                    .await;
                    let _ = ended.try_send(());
                })
        }),
    );
    (app, done)
}

type Wire = WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

struct Fixture {
    _dir: tempfile::TempDir,
    running: RunningRelay,
    address: String,
    caller: Device,
    server: Device,
    dialer: PqDialer,
    listener: tokio::task::JoinHandle<()>,
    ended: mpsc::Receiver<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

impl Fixture {
    async fn new(idle: Duration) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
        let running = start_with(&dir, 1, 1, provider, |mut config| {
            config.public_address = address.clone();
            config
        })
        .await;
        let relay = running.relay.upgrade().unwrap();
        let caller = Device::login(&relay, 1, "one").await;
        let server = Device::login(&relay, 2, "one").await;
        let (app, ended) = staged(relay, server.account, idle);
        let listener = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            _dir: dir,
            running,
            address,
            caller,
            server,
            dialer: PqDialer::new(),
            listener,
            ended,
        }
    }

    async fn upgrade(&self, device: &Device) -> Wire {
        let url = format!(
            "{}{ENDPOINT_PATH}",
            self.address.replace("http://", "ws://")
        );
        let mut upgrade = url.into_client_request().unwrap();
        upgrade.headers_mut().insert(
            SERVER_FINGERPRINT_HEADER,
            device.signer.fingerprint().to_hex().parse().unwrap(),
        );
        tokio_tungstenite::connect_async(upgrade).await.unwrap().0
    }

    async fn open(&self, device: &Device, request: S) -> Wire {
        let mut ws = self.upgrade(device).await;
        let (opening, hello) = Opening::start(&device.signer, &self.address, true);
        send(&mut ws, hello).await;
        let context = if matches!(request, S::PacketAccept { .. }) {
            SignContext::inbound()
        } else {
            SignContext::local()
        };
        let (pending, proof) = opening
            .answer(&read(&mut ws).await, &context)
            .await
            .unwrap();
        send(&mut ws, proof).await;
        let mut control = pending.finish(&read(&mut ws).await).unwrap();
        assert_eq!(control.server(&request), Ok(Disposition::Apply));
        send(&mut ws, request).await;
        ws
    }

    async fn wait(&self) -> Wire {
        let mut wait = self.open(&self.server, S::PacketWait).await;
        assert!(matches!(read(&mut wait).await, R::PacketWaiting));
        wait
    }
    async fn accept(&self, wait: &mut Wire) -> Wire {
        let join = take(wait).await;
        let mut peer = self.open(&self.server, S::PacketAccept { join }).await;
        assert!(matches!(read(&mut peer).await, R::PacketJoined { .. }));
        peer
    }

    // A real endpoint on one side, an independently proven wire observer
    // on the other. Keep the wait alive for the lifetime of each test.
    async fn join(&self, wait: &mut Wire, age: Duration) -> (PacketLeg, Wire) {
        let packets = PacketDialer::new(&self.dialer, &self.address, LIMIT).with_max_age(age);
        let (leg, peer) = tokio::join!(
            packets.join(&self.caller.signer, self.server.signer.fingerprint()),
            self.accept(wait)
        );
        (leg.unwrap(), peer)
    }
}

async fn send(ws: &mut Wire, message: S) {
    ws.send(Message::Text(message.encode().unwrap().into()))
        .await
        .unwrap();
}

async fn read(ws: &mut Wire) -> R {
    let Some(Ok(Message::Text(text))) = ws.next().await else {
        panic!("expected control")
    };
    R::decode(&text).unwrap()
}

#[tokio::test]
async fn cut_after_packet_waiting_ends_without_a_second_answer() {
    timeout(LIMIT, async {
        let f = Fixture::new(LIMIT).await;
        let mut wait = f.wait().await;
        f.running
            .relay
            .upgrade()
            .unwrap()
            .packets
            .cut_account(f.server.account);
        assert!(matches!(wait.next().await, Some(Ok(Message::Close(_)))));
    })
    .await
    .unwrap();
}

async fn take(wait: &mut Wire) -> Token<32> {
    let R::PacketReach { join } = read(wait).await else {
        panic!("expected reach")
    };
    join
}

#[tokio::test]
async fn data_before_acceptance_cancels_only_the_offending_socket() {
    timeout(LIMIT, async {
        let mut f = Fixture::new(LIMIT).await;
        let mut wait = f.wait().await;
        let mut pending = f.open(&f.caller, f.server.join()).await;
        let join = take(&mut wait).await;
        pending.send(Message::binary(vec![1])).await.unwrap();
        f.ended.recv().await.unwrap();
        let mut refused = f.open(&f.server, S::PacketAccept { join }).await;
        assert!(matches!(
            read(&mut refused).await,
            R::Refused {
                refusal: Refusal::NotWaiting,
                ..
            }
        ));
        f.ended.recv().await.unwrap();
        wait.send(Message::binary(vec![2])).await.unwrap();
        f.ended.recv().await.unwrap();
        let mut call = f.open(&f.caller, f.server.join()).await;
        assert!(matches!(
            read(&mut call).await,
            R::Refused {
                refusal: Refusal::NotWaiting,
                ..
            }
        ));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn invalid_frames_end_both_legs_without_forwarding_or_recovery() {
    timeout(LIMIT, async {
        let mut f = Fixture::new(LIMIT).await;
        let mut wait = f.wait().await;
        #[derive(Debug)]
        enum Violation {
            Empty,
            Oversize,
            State,
            Capacity,
            Unmasked,
            Utf8,
        }
        use Violation::*;
        for violation in [Empty, Oversize, State, Capacity, Unmasked, Utf8] {
            let mut caller = f.open(&f.caller, f.server.join()).await;
            let mut peer = f.accept(&mut wait).await;
            assert!(matches!(read(&mut caller).await, R::PacketJoined { .. }));
            match violation {
                Empty => caller.send(Message::binary(Vec::new())).await.unwrap(),
                Oversize => caller.send(Message::binary(vec![0; 1201])).await.unwrap(),
                State => send(&mut caller, S::PacketWait).await,
                Capacity => caller
                    .send(Message::binary(vec![0; MAX_MESSAGE_LEN + 1]))
                    .await
                    .unwrap(),
                // A client must mask its payload. The second fixture is a
                // masked text frame containing a single invalid UTF-8 byte.
                Unmasked => caller.get_mut().write_all(&[0x82, 1, 1]).await.unwrap(),
                Utf8 => caller
                    .get_mut()
                    .write_all(&[0x81, 0x81, 0, 0, 0, 0, 0xff])
                    .await
                    .unwrap(),
            }
            f.ended.recv().await.unwrap();
            assert_eq!(
                f.running.workload_metrics().unwrap().active_joins,
                0,
                "{violation:?}"
            );
            assert!(matches!(read(&mut peer).await, R::PacketClosed { .. }));
            f.ended.recv().await.unwrap();
        }
    })
    .await
    .unwrap();
}

async fn answer_keepalive(peer: &mut Wire) {
    let R::Ping { id } = read(peer).await else {
        panic!("expected keepalive")
    };
    send(peer, S::Pong { id }).await;
}

#[tokio::test]
async fn a_slow_consumer_keeps_answering_and_release_preempts_a_full_transmit_queue() {
    timeout(LIMIT, async {
        let f = Fixture::new(Duration::from_millis(100)).await;
        let mut wait = f.wait().await;
        let (mut leg, mut peer) = f.join(&mut wait, LIMIT).await;
        // Let the endpoint's receive queue fill without consuming anything.
        for _ in 0..64 {
            peer.send(Message::binary(vec![7; 1200])).await.unwrap();
        }
        send(&mut peer, S::Ping { id: 42 }).await;
        assert!(matches!(read(&mut peer).await, R::Pong { id: 42 }));
        // Both legs must answer the previous idle ping to see the next.
        for _ in 0..3 {
            answer_keepalive(&mut peer).await;
        }
        for _ in 0..32 {
            assert_eq!(leg.recv().await.unwrap().as_ref(), &[7; 1200]);
        }
        assert!(leg.recv().now_or_never().is_none());
        // No await between saturation and release on this current-thread
        // runtime. The very next frame at the peer must be the close.
        for _ in 0..32 {
            assert!(leg.try_send(&[8; 1200]));
        }
        assert!(!leg.try_send(&[9]));
        leg.release().await.unwrap();
        assert!(matches!(
            read(&mut peer).await,
            R::PacketClosed {
                reason: CloseReason::Released
            }
        ));
        assert_eq!(f.running.workload_metrics().unwrap().active_joins, 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn endpoint_drops_expired_datagrams_in_both_directions_but_keeps_control() {
    timeout(LIMIT, async {
        let f = Fixture::new(Duration::from_millis(100)).await;
        let mut wait = f.wait().await;
        let (mut leg, mut peer) = f.join(&mut wait, Duration::ZERO).await;
        assert!(leg.try_send(&[1]));
        peer.send(Message::binary(vec![2])).await.unwrap();
        answer_keepalive(&mut peer).await;
        assert!(leg.recv().now_or_never().is_none());
        leg.release().await.unwrap();
        assert!(matches!(read(&mut peer).await, R::PacketClosed { .. }));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn abrupt_endpoint_loss_reserves_the_leg_for_fresh_proof() {
    timeout(LIMIT, async {
        let mut f = Fixture::new(LIMIT).await;
        let mut wait = f.wait().await;
        let (leg, mut peer) = f.join(&mut wait, LIMIT).await;
        let recovery = leg.recovery();
        drop(leg);
        f.ended.recv().await.unwrap();
        assert_eq!(f.running.workload_metrics().unwrap().active_joins, 1);
        // Lose the first replacement socket mid-proof. Neither a new
        // challenge nor its late signature owns the retained association.
        let mut interrupted = f.upgrade(&f.caller).await;
        let (opening, hello) = Opening::start(&f.caller.signer, &f.address, true);
        send(&mut interrupted, hello).await;
        let challenge = read(&mut interrupted).await;
        drop(interrupted);
        f.ended.recv().await.unwrap();
        let _late = opening
            .answer(&challenge, &SignContext::local())
            .await
            .unwrap();
        assert_eq!(f.running.workload_metrics().unwrap().active_joins, 1);
        let mut fresh = f.open(&f.caller, S::PacketRecover { recovery }).await;
        let R::PacketRecovered { recovery: new } = read(&mut fresh).await else {
            panic!("expected recovery")
        };
        assert!(new.association == recovery.association && new.credential != recovery.credential);
        assert_eq!(new.generation.get(), 2);
        fresh.send(Message::binary(vec![3])).await.unwrap();
        assert!(
            matches!(peer.next().await, Some(Ok(Message::Binary(bytes))) if bytes.as_ref() == [3])
        );
        send(&mut fresh, S::PacketRelease).await;
        assert!(matches!(read(&mut peer).await, R::PacketClosed { .. }));
        assert_eq!(f.running.workload_metrics().unwrap().active_joins, 0);
    })
    .await
    .unwrap();
}

impl Fixture {
    // A loopback HTTP proxy closes just the caller's WebSocket without
    // sending a relay PacketClosed. Recovery goes straight to the relay.
    async fn proxy_close(&mut self, grace: Duration) -> (PacketLeg, Wire) {
        let mut wait = self.wait().await;
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dialer = PqDialer::new().with_proxy(
            reqwest::Proxy::http(format!("http://{}", proxy.local_addr().unwrap())).unwrap(),
        );
        let packets = PacketDialer::new(&dialer, &self.address, LIMIT).with_recovery_grace(grace);
        let (cut, closing) = tokio::sync::oneshot::channel();
        let tunnel = async {
            let (mut client, _) = proxy.accept().await.unwrap();
            let mut upstream = TcpStream::connect(self.address.strip_prefix("http://").unwrap())
                .await
                .unwrap();
            tokio::select! {
                _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => panic!("proxy tunnel ended early"),
                _ = closing => {}
            }
            // Unmasked FIN + Close with an empty payload.
            client.write_all(&[0x88, 0]).await.unwrap();
            client.flush().await.unwrap();
            drop(upstream);
            let _ = client.read_u8().await;
        };
        let join = async {
            let leg = packets
                .join(&self.caller.signer, self.server.signer.fingerprint())
                .await
                .unwrap();
            cut.send(()).unwrap();
            leg.closed().await;
            leg
        };
        let (leg, peer, ()) = tokio::join!(join, self.accept(&mut wait), tunnel);
        self.ended.recv().await.unwrap();
        (leg, peer)
    }
}

#[tokio::test]
async fn bare_proxy_close_starts_alternatives_and_allows_recovery() {
    timeout(LIMIT, async {
        let mut f = Fixture::new(LIMIT).await;
        let (leg, mut peer) = f.proxy_close(LIMIT).await;
        let mut started = false;
        let packets = PacketDialer::new(&f.dialer, &f.address, LIMIT);
        let recovered = packets.recover(&f.caller.signer,leg, || started = true, async |candidate| {
            assert!(candidate.try_send(&[7]));
            assert!(matches!(peer.next().await, Some(Ok(Message::Binary(bytes))) if bytes.as_ref()==[7]));
            Ok(())
        }).await;
        assert!(started);
        recovered.unwrap().release().await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn recovery_never_presents_the_credential_to_a_different_relay() {
    timeout(LIMIT, async {
        let mut f = Fixture::new(LIMIT).await;
        let other = Fixture::new(LIMIT).await;
        let (leg, _peer) = f.proxy_close(LIMIT).await;
        let packets = PacketDialer::new(&other.dialer, &other.address, LIMIT);
        let result = packets
            .recover(
                &f.caller.signer,
                leg,
                || {},
                async |_| panic!("wrong relay"),
            )
            .await;
        assert_eq!(result.err(), Some(Refusal::Unexpected));
        assert_eq!(
            other
                .running
                .workload_metrics()
                .unwrap()
                .verification
                .succeeded,
            0
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelling_recovery_during_validation_releases_both_legs() {
    timeout(LIMIT, async {
        let mut f = Fixture::new(LIMIT).await;
        let (leg, mut peer) = f.proxy_close(LIMIT).await;
        let packets = PacketDialer::new(&f.dialer, &f.address, LIMIT);
        let (entered, validating) = tokio::sync::oneshot::channel();
        {
            let repair = packets.recover(
                &f.caller.signer,
                leg,
                || {},
                async |_| {
                    entered.send(()).unwrap();
                    std::future::pending().await
                },
            );
            tokio::select! {
                _ = repair => panic!("published before validation"),
                result = validating => result.unwrap(),
            }
        }
        assert!(matches!(
            read(&mut peer).await,
            R::PacketClosed {
                reason: CloseReason::Released
            }
        ));
        assert_eq!(f.running.workload_metrics().unwrap().active_joins, 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn client_recovery_deadline_runs_from_loss_and_excludes_equality() {
    for (grace, elapsed) in [
        (15_000, 14_999),
        (15_000, 15_000),
        (15_000, 15_001),
        (17, 17),
    ] {
        let mut f = Fixture::new(Duration::from_secs(60)).await;
        // Keep time frozen across the network and worker calls. The new
        // dialer has its default grace, so the old leg must carry its own.
        let clock = freeze_time();
        let (leg, _peer) = f.proxy_close(Duration::from_millis(grace)).await;
        tokio::time::advance(Duration::from_millis(elapsed)).await;
        let packets = PacketDialer::new(&f.dialer, &f.address, LIMIT);
        let mut started = false;
        let result = packets
            .recover(&f.caller.signer, leg, || started = true, async |_| Ok(()))
            .await;
        assert!(started);
        let proofs = f.running.workload_metrics().unwrap().verification.succeeded;
        if elapsed < grace {
            assert_eq!(proofs, 4);
            result.unwrap().release().await.unwrap();
        } else {
            assert_eq!(proofs, 3);
            assert_eq!(result.err(), Some(Refusal::NotWaiting));
        }
        clock.abort();
        tokio::time::resume();
    }
}

#[tokio::test]
async fn an_in_progress_recovery_dial_cannot_outlive_the_client_deadline() {
    let mut f = Fixture::new(Duration::from_secs(60)).await;
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dialer = PqDialer::new().with_proxy(
        reqwest::Proxy::http(format!("http://{}", proxy.local_addr().unwrap())).unwrap(),
    );
    let clock = freeze_time();
    let (leg, _peer) = f.proxy_close(Duration::from_secs(15)).await;
    tokio::time::advance(Duration::from_millis(14_999)).await;
    let packets = PacketDialer::new(&dialer, &f.address, LIMIT);
    let mut repair =
        std::pin::pin!(packets.recover(&f.caller.signer, leg, || {}, async |_| panic!("no path")));
    let (_stalled, _) = tokio::select! {
        accepted = proxy.accept() => accepted.unwrap(),
        _ = &mut repair => panic!("recovery should start before the deadline"),
    };
    clock.abort();
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(repair.await.err(), Some(Refusal::NotWaiting));
}
