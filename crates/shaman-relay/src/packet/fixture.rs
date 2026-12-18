//! Isolated router for exercising the staged packet pump with synthetic logins.
use super::*;
use axum::{Router, extract::WebSocketUpgrade, http::HeaderMap, routing::get};
#[cfg(feature = "test-support")]
use shaman_relay_protocol::v2::CanonicalIdentity;
use shaman_relay_protocol::{ENDPOINT_PATH, MAX_MESSAGE_LEN};

#[cfg(feature = "test-support")]
impl crate::RunningRelay {
    pub async fn packet_fixture(
        &self,
        devices: &[&CanonicalIdentity],
    ) -> (Router, mpsc::Receiver<()>) {
        let relay = self.relay.upgrade().unwrap();
        let mut hint = None;
        for identity in devices {
            let account = relay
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
                .unwrap()
                .id;
            hint = Some(account);
        }
        staged(relay, hint.unwrap(), pump::Timings::default().idle)
    }
}

pub(super) fn staged(relay: Arc<Relay>, hint: i64, idle: Duration) -> (Router, mpsc::Receiver<()>) {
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
                        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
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
