//! Synthetic accounts and a loopback-only WebSocket router, separate from the live relay.
use super::common::loopback_v4;
use shaman_identity::CanonicalIdentity;
use shaman_relay::{Admission, AdmissionRule, RelayConfig, RunningRelay, ScriptedProvider};
use std::{io, sync::Arc};

pub struct PacketFixture {
    pub _dir: tempfile::TempDir,
    pub saved: std::net::TcpListener,
    pub address: String,
    pub relay: RunningRelay,
    pub ended: tokio::sync::mpsc::Receiver<()>,
    pub listener: tokio::task::JoinHandle<()>,
}

impl PacketFixture {
    pub async fn start(server: &CanonicalIdentity, peer: &CanonicalIdentity) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind(loopback_v4()).await.unwrap();
        let saved = listener.into_std().unwrap();
        let listener = tokio::net::TcpListener::from_std(saved.try_clone().unwrap()).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
        let relay = shaman_relay::start(
            RelayConfig::new(loopback_v4(), dir.path().join("relay.db"), &address)
                .with_connection_log(io::sink())
                .with_admission(Admission::by([provider.clone() as Arc<dyn AdmissionRule>])),
            provider,
        )
        .await
        .unwrap();
        let (app, ended) = relay.packet_fixture(&[server, peer]).await;
        let listener = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        Self {
            _dir: dir,
            saved,
            address,
            relay,
            listener,
            ended,
        }
    }
}
