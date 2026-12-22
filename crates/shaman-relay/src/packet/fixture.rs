//! Isolated router for exercising the live connection handler with synthetic logins.
use super::*;
use axum::{Router, extract::WebSocketUpgrade, http::HeaderMap, routing::get};
#[cfg(feature = "test-support")]
use shaman_relay_protocol::v2::CanonicalIdentity;
use shaman_relay_protocol::{ENDPOINT_PATH, MAX_MESSAGE_LEN};

#[cfg(feature = "test-support")]
impl crate::RunningRelay {
    pub fn serve_udp_fixture(
        &self,
        listener: tokio::net::TcpListener,
        tls: Arc<rustls::ServerConfig>,
        app: Router,
        socket: tokio::net::UdpSocket,
        use_hostname: bool,
    ) -> tokio::task::JoinHandle<()> {
        let relay = self.relay.upgrade().unwrap();
        let addr = socket.local_addr().unwrap();
        assert!(addr.ip().is_loopback() && listener.local_addr().unwrap().ip().is_loopback());
        let listener =
            crate::tls::TlsListener::new(listener, tls, Duration::from_secs(5), 4).unwrap();
        let mut udp = udp::Listener::new(socket);
        let public = if use_hostname {
            format!("localhost:{}", addr.port())
        } else {
            addr.to_string()
        };
        let gateway = udp.install(
            &relay,
            crate::validate_udp("https://relay.example.com", &public).unwrap(),
        );
        tokio::spawn(async move {
            let _gateway = gateway;
            tokio::select! {
                result = axum::serve(listener, app) => result.unwrap(),
                () = async {
                    loop {
                        udp.receive(&relay).await.unwrap();
                    }
                } => {}
            }
        })
    }

    /// Waits until a join would find `server` waiting. The server hears that it
    /// waits just before the relay counts it as waiting, so a join sent on
    /// hearing it can still be refused.
    pub async fn until_packet_waiting(&self, server: &CanonicalIdentity) {
        let relay = self.relay.upgrade().unwrap();
        let server = server.fingerprint();
        let waiting = || {
            let state = relay.packets.0.lock().unwrap();
            state
                .accounts
                .values()
                .flat_map(|shard| &shard.waits)
                .any(|w| w.acknowledged && w.endpoint.identity == server)
        };
        while !waiting() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    pub async fn packet_fixture(
        &self,
        devices: &[&CanonicalIdentity],
    ) -> (Router, mpsc::Receiver<()>) {
        let relay = self.relay.upgrade().unwrap();
        for identity in devices {
            relay
                .store
                .record_login_v2(
                    "fixture",
                    crate::Identity {
                        subject: "one".into(),
                        username: "one".into(),
                    },
                    identity,
                    "fixture".into(),
                    relay.clock.now(),
                    relay.logins_per_account,
                )
                .await
                .unwrap()
                .unwrap();
        }
        fixture_router(relay, pump::Timings::default().idle)
    }
}

pub(super) fn fixture_router(relay: Arc<Relay>, idle: Duration) -> (Router, mpsc::Receiver<()>) {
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
                    crate::connection_v2::converse(
                        socket,
                        relay,
                        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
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
