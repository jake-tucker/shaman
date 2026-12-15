use super::*;
// Repeat the queued-Initial experiment on the listening endpoint serving HTTP/3.
pub async fn hold(
    live: &mut Live,
    client: &Endpoint,
    server: &Endpoint,
    ids: &[IdentitySigner; 2],
    pool: &ServingHandshakeAdmission,
) {
    let [c, s] = ids;
    let dial = client
        .connect(server.local_addr().unwrap(), "test.invalid")
        .unwrap();
    let inc = server.accept().await.unwrap();
    sleep(ms(10)).await;
    let slots = (0..63)
        .map(|_| pool.try_acquire_slot(ArrivalKind::Direct, None).unwrap())
        .collect::<Vec<_>>();
    let slot = pool.try_acquire_slot(ArrivalKind::Quic, None).unwrap();
    assert!(pool.try_acquire_slot(ArrivalKind::Relay, None).is_err());
    let (tx, rx) = std::sync::mpsc::channel();
    let signer = s.clone();
    let blocked = IdentitySigner::new(shaman_identity::CallbackSigner::new(
        s.identity().clone(),
        move |msg| {
            tx.send(Instant::now()).unwrap();
            std::thread::sleep(ms(100));
            signer.sign(msg)
        },
    ));
    let (_, tls) = pair(c, &blocked, b"h3");
    let sc = ServerConfig::with_crypto(Arc::new(
        QuicServerConfig::with_initial(tls.config, initial()).unwrap(),
    ));
    let accept = tokio::task::spawn_blocking(move || inc.accept_with(Arc::new(sc)).unwrap());
    let at = tokio::task::spawn_blocking(move || rx.recv_timeout(ms(500)).unwrap())
        .await
        .unwrap();
    check(&mut live.s).await;
    println!(
        "gated=100ms shared endpoint health_us={} peak=64 excess=shed",
        at.elapsed().as_micros()
    );
    let other = accept.await.unwrap();
    let (x, y) = tokio::join!(dial, other);
    drop((x.unwrap(), y.unwrap(), slots, slot));
    assert_eq!(pool.available_slots(), 64);
    live.step("signing").await;
}
