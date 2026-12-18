use super::*;
use crate::{TlsFiles, tls};
use axum::{Router, extract::WebSocketUpgrade, http::HeaderMap, routing::get};
use shaman_pairing::relay::{PacketDialer, PacketLeg, v2::PqDialer};
use shaman_relay_protocol::{ENDPOINT_PATH, MAX_MESSAGE_LEN};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn packet_join_through_https_only_proxy() {
    timeout(Duration::from_secs(15), exercise()).await.unwrap()
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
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
    let hint = server.account;
    let app = Router::new().route(
        ENDPOINT_PATH,
        get(move |headers: HeaderMap, ws: WebSocketUpgrade| async move {
            let named = crate::connection::named_fingerprint(&headers);
            ws.write_buffer_size(0)
                .max_write_buffer_size(2 * MAX_MESSAGE_LEN)
                .max_frame_size(MAX_MESSAGE_LEN)
                .max_message_size(MAX_MESSAGE_LEN)
                .on_upgrade(move |socket| {
                    pump::converse(
                        socket,
                        relay,
                        hint,
                        Role::Serving,
                        named,
                        Default::default(),
                    )
                })
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dialer = PqDialer::new()
        .with_extra_roots(vec![root.der().clone()])
        .with_proxy(
            reqwest::Proxy::https(format!("http://{}", proxy.local_addr().unwrap())).unwrap(),
        );
    let live = running.address();
    let tunnels = tokio::spawn(async move {
        let mut tasks = tokio::task::JoinSet::new();
        for addr in [target, target, target, live, live, live, target, target] {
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
            tasks.spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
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
