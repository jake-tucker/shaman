// A fresh byte join with two proven WebSockets. TLS and HTTP/2 see byte pipes.
use super::*;
pub async fn fallback(
    ids: &[IdentitySigner; 2],
    v: Arc<View>,
    pool: &ServingHandshakeAdmission,
    net: Net,
) {
    let [c, s] = ids;
    assert!(net.lock().await.reserve());
    let start = Instant::now();
    let mut l = leg::Link::prove(c).await;
    let mut r = leg::Link::prove(s).await;
    let (a, mut left) = tokio::io::duplex(16384);
    let (b, mut right) = tokio::io::duplex(16384);
    let bytes = Arc::new(AtomicUsize::new(0));
    let counted = bytes.clone();
    let pump = tokio::spawn(async move {
        let (mut x, mut y) = ([0; 4096], [0; 4096]);
        loop {
            let (to, data) = tokio::select! {
                n=left.read(&mut x)=>(&mut right,r.pass(false,&l.pass(true,&x[..n.unwrap()]).await).await),
                n=right.read(&mut y)=>(&mut left,l.pass(false,&r.pass(true,&y[..n.unwrap()]).await).await)
            };
            if data.is_empty() {
                break;
            }
            counted.fetch_add(data.len(), SeqCst);
            if to.write_all(&data).await.is_err() {
                break;
            }
        }
    });
    let (client, server) = pair(c, s, b"h2");
    let slot = pool.try_acquire_slot(ArrivalKind::Relay, None).unwrap();
    let connect = tokio_rustls::TlsConnector::from(client.config);
    let accept = tokio_rustls::TlsAcceptor::from(server.config);
    let (a, b) = tokio::join!(
        pq_tls_connect_with_context(
            &connect,
            "test.invalid".try_into().unwrap(),
            a,
            SignContext::local()
        ),
        pq_tls_accept_with_context(&accept, b, slot.sign_context())
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    AuthenticatedServerConnection::from_client_connection(a.get_ref().1, &s.fingerprint()).unwrap();
    assert_eq!(
        AuthenticatedPeerConnection::from_server_connection(b.get_ref().1, false)
            .unwrap()
            .fingerprint(),
        c.fingerprint()
    );
    assert_eq!(a.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
    let _est = slot.into_established();
    let state = v.clone();
    let serve = tokio::spawn(async move {
        let mut server = h2::server::handshake(b).await.unwrap();
        while let Some(Ok((req, mut tx))) = server.accept().await {
            let mut out = tx.send_response(Response::new(()), false).unwrap();
            match req.uri().path() {
                "/health" => out.send_data(health(), true).unwrap(),
                "/session" => {
                    let snapshot = state.revision.load(SeqCst);
                    out.send_data(Bytes::from(snapshot.to_string()), false)
                        .unwrap();
                    out.send_data(Bytes::from((snapshot + 1).to_string()), true)
                        .unwrap();
                }
                _ => panic!("replay"),
            }
        }
    });
    let (mut sender, conn) = h2::client::handshake(a).await.unwrap();
    let driver = tokio::spawn(conn);
    for path in ["health", "session"] {
        sender = sender.ready().await.unwrap();
        let response = sender
            .send_request(request(path), true)
            .unwrap()
            .0
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let mut body = response.into_body();
        let data = body.data().await.unwrap().unwrap();
        if path == "health" {
            verify_health(&data);
            assert_eq!(v.owner.swap(2, SeqCst), 0);
        } else {
            assert_eq!(v.owner.load(SeqCst), 2);
            let rev = v.revision.load(SeqCst);
            assert_eq!(data, rev.to_string());
            assert_eq!(body.data().await.unwrap().unwrap(), (rev + 1).to_string());
            println!(
                "snapshot conn=B h2 stream={} rev={rev} next={} fresh_us={} byte_join_payload={} actions={}",
                body.stream_id().as_u32(),
                rev + 1,
                start.elapsed().as_micros(),
                bytes.load(SeqCst),
                v.actions.load(SeqCst)
            );
            assert_eq!(v.actions.load(SeqCst), 1);
            v.owner.store(0, SeqCst);
        }
    }
    pump.abort();
    serve.abort();
    driver.abort();
    net.lock().await.used = false;
}
