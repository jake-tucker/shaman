//! Synthetic accounts and a loopback-only WebSocket router, separate from the live relay.
use super::common::loopback_v4;
use shaman_identity::{CanonicalIdentity, IdentitySigner};
use shaman_pairing::relay::{PacketDialer, PacketWait, v2::PqDialer};
use shaman_relay::{Admission, AdmissionRule, RelayConfig, RunningRelay, ScriptedProvider};
use std::{io, sync::Arc};

pub struct PacketFixture {
    pub udp: Option<std::net::SocketAddr>,
    pub _dir: tempfile::TempDir,
    pub saved: std::net::TcpListener,
    pub address: String,
    pub relay: RunningRelay,
    pub ended: tokio::sync::mpsc::Receiver<()>,
    pub listener: tokio::task::JoinHandle<()>,
}

/// Waits at `relay` as `server`, and returns once a join would find it there.
pub async fn wait_at(
    relay: &RunningRelay,
    packets: &PacketDialer<'_>,
    server: &IdentitySigner,
) -> PacketWait {
    let wait = packets.wait(server).await.unwrap();
    relay.until_packet_waiting(server.identity()).await;
    wait
}

impl PacketFixture {
    pub async fn start(server: &CanonicalIdentity, peer: &CanonicalIdentity) -> Self {
        Self::build(server, peer, None, None).await
    }
    pub async fn secure(server: &CanonicalIdentity, peer: &CanonicalIdentity) -> (Self, PqDialer) {
        Self::secure_udp(server, peer, None).await
    }

    pub async fn secure_udp(
        server: &CanonicalIdentity,
        peer: &CanonicalIdentity,
        hostname_bind: Option<std::net::SocketAddr>,
    ) -> (Self, PqDialer) {
        let (config, dialer) = tls();
        (
            Self::build(server, peer, Some(config), hostname_bind).await,
            dialer,
        )
    }

    async fn build(
        server: &CanonicalIdentity,
        peer: &CanonicalIdentity,
        tls: Option<Arc<rustls::ServerConfig>>,
        udp_bind: Option<std::net::SocketAddr>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind(loopback_v4()).await.unwrap();
        let saved = listener.into_std().unwrap();
        let listener = tokio::net::TcpListener::from_std(saved.try_clone().unwrap()).unwrap();
        let scheme = if tls.is_some() { "https" } else { "http" };
        let address = format!("{scheme}://{}", listener.local_addr().unwrap());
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
        let (listener, udp) = if let Some(tls) = tls {
            let socket = tokio::net::UdpSocket::bind(udp_bind.unwrap_or_else(loopback_v4))
                .await
                .unwrap();
            let addr = socket.local_addr().unwrap();
            (
                relay.serve_udp_fixture(listener, tls, app, socket, udp_bind.is_some()),
                Some(addr),
            )
        } else {
            (
                tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
                None,
            )
        };

        Self {
            udp,
            _dir: dir,
            saved,
            address,
            relay,
            listener,
            ended,
        }
    }
}
fn tls() -> (Arc<rustls::ServerConfig>, PqDialer) {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Fixture root");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let root = params.self_signed(&key).unwrap();
    let issuer = rcgen::Issuer::from_params(&params, &key);
    let leaf = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])
        .unwrap()
        .signed_by(&leaf, &issuer)
        .unwrap();
    let mut config =
        rustls::ServerConfig::builder_with_provider(shaman_tls::pq_relay_https_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.serialize_der()).into(),
            )
            .unwrap();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    (
        Arc::new(config),
        PqDialer::new().with_extra_roots(vec![root.der().clone()]),
    )
}
