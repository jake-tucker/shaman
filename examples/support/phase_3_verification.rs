//! Phase 3 and 4 release workload. Only temporary stores and loopback listeners.
//! Bootstrap the named-user cache with the scripted provider. The executable
//! rechecks those same records with its ordinary admission rules on startup.
#[path = "bench_metrics.rs"]
mod metrics;

use super::{
    DisposableNode, LoopbackApi, assert_relay_machines_usable, log_in_node_at_relay,
    pick_free_tcp_port,
};
use anyhow::{Context, Result, anyhow, ensure};
use futures_util::future::try_join_all;
use serde_json::{Value, json};
use shaman_identity::{IdentityKind, IdentitySigner, testing::deterministic_signer};
use shaman_pairing::relay::{
    PacketDialer, PacketLeg,
    v2::{PqDialer, Stop},
};
use shaman_pairing::{
    EnrollmentPhase, EnrollmentRequest, PairingProtocol, invite_v2::parse_invite_v2,
    pq::dial_health_carried,
};
use shaman_quic::{
    H3CommitOutcome, H3HealthCheckOutcome, H3PairingClient, H3PairingClientConfig,
    H3PairingDialTarget, H3PrepareOutcome, MultipathConfig, MultipathTimings, packet::PacketRoutes,
};
use shaman_relay::{Admission, RelayConfig, ScriptedProvider};
use shaman_relay_protocol::{
    Refusal, SERVER_FINGERPRINT_HEADER,
    v2::{RelayMessage, ServerMessage},
};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::mpsc,
    time::timeout,
};
use tokio_rustls::TlsAcceptor;

const LIMIT: Duration = Duration::from_secs(15);
const LOCAL: (Ipv4Addr, u16) = (Ipv4Addr::LOCALHOST, 0);
const USER: &str = "cutover-user";
const ACCOUNT: &str = "cutover-acct";

struct Shard {
    child: Child,
    db: PathBuf,
    log: PathBuf,
}

impl Shard {
    async fn start(
        bin: &Path,
        dir: &Path,
        address: &str,
        backend: SocketAddr,
        udp: Option<SocketAddr>,
    ) -> Result<Self> {
        let db = dir.join("relay.db");
        let log = dir.join("lines");
        let mut command = Command::new(bin);
        command
            .env_remove("SHAMAN_RELAY_CONFIG")
            .env("RUST_LOG", "error")
            .arg("--database")
            .arg(&db)
            .args([
                "run",
                "--public-address",
                address,
                "--listen-http",
                &backend.to_string(),
                "--github-client-id",
                "synthetic",
                "--admit-user",
                USER,
            ]);
        if let Some(addr) = udp {
            command.args([
                "--listen-udp",
                &addr.to_string(),
                "--public-udp-address",
                &addr.to_string(),
            ]);
        }
        let child = command
            .stdout(std::fs::File::create(&log)?)
            .kill_on_drop(true)
            .spawn()?;
        let mut shard = Self { child, db, log };
        timeout(LIMIT, async {
            loop {
                ensure!(shard.child.try_wait()?.is_none(), "relay exited at startup");
                if TcpStream::connect(backend).await.is_ok() && shard.status().await.is_ok() {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await??;
        Ok(shard)
    }

    async fn status(&self) -> Result<Value> {
        Ok(serde_json::from_str(
            &shaman_relay::status(&self.db, true).await?,
        )?)
    }

    fn resources(&self) -> Result<Value> {
        let pid = sysinfo::Pid::from_u32(self.child.id().context("relay exited")?);
        let mut sys = sysinfo::System::new()?;
        sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        let p = sys.process(pid).context("relay not running")?;
        Ok(json!({"rss":p.memory(),"cpu_ms":p.accumulated_cpu_time(),"files":p.open_files()}))
    }

    async fn check_log(&self, count: usize) -> Result<()> {
        timeout(LIMIT, async {
            loop {
                let log = std::fs::read_to_string(&self.log)?;
                if log.lines().count() >= count && log.ends_with('\n') {
                    return check_log(&log, count);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?
    }
}

fn check_log(log: &str, count: usize) -> Result<()> {
    let mut packets = 0;
    ensure!(log.lines().count() == count);
    for line in log.lines() {
        let v: Value = serde_json::from_str(line)?;
        let obj = v.as_object().context("expected summary")?;
        ensure!(
            obj.len() == 8
                && [
                    "event",
                    "start",
                    "end",
                    "duration_ms",
                    "kind",
                    "outcome",
                    "joining",
                    "serving"
                ]
                .iter()
                .all(|k| obj.contains_key(*k))
        );
        for key in ["joining", "serving"] {
            let leg = v[key].as_object().context("missing leg")?;
            ensure!(
                leg.len() == 3
                    && leg.contains_key("carrier")
                    && leg["bytes_sent"].is_u64()
                    && leg["carrier_changes"].is_u64()
            );
        }
        match v["kind"].as_str() {
            Some("packet") => packets += 1,
            Some("byte") => {}
            _ => anyhow::bail!("unknown join kind"),
        }
    }
    ensure!(packets == count - 1);
    Ok(())
}

async fn bootstrap(
    dir: &Path,
    devices: &[&IdentitySigner],
    backend: SocketAddr,
    public: &str,
    account: &str,
    endpoint: Option<&LoopbackApi>,
) -> Result<()> {
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
    provider.set_name(USER, Some(account));
    let config = RelayConfig::new(backend, dir.join("relay.db"), public)
        .with_connection_log(std::io::sink())
        .with_admission(Admission::nobody().with_named_users([USER]));
    let relay = shaman_relay::start(config, provider.clone()).await?;
    for device in devices {
        metrics::log_in_v2(
            &PqDialer::new(),
            public,
            &provider,
            account,
            USER,
            device,
            "synthetic",
        )
        .await?;
    }
    if let Some(api) = endpoint {
        log_in_node_at_relay(api, public, &provider, LIMIT).await?;
    }
    relay.shutdown().await
}

// A destination window is smaller than the default verifier pool. Exercise
// queueing separately, without changing the executable's admission limits.
async fn verification_burst() -> Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use shaman_relay_protocol::{ENDPOINT_PATH, v3, v3::Frame};
    use tokio_tungstenite::{
        WebSocketStream,
        tungstenite::{Message, client::IntoClientRequest},
    };

    async fn reply(ws: &mut WebSocketStream<TcpStream>) -> Result<v3::RelayMessage> {
        let frame = ws.next().await.context("proof socket closed")??;
        v3::RelayMessage::decode(frame.to_text()?).map_err(proof)
    }

    let dir = tempfile::tempdir()?;
    let addr = SocketAddr::from((LOCAL.0, pick_free_tcp_port()?));
    let public = format!("http://{addr}");
    let config = RelayConfig::new(addr, dir.path().join("relay.db"), &public)
        .with_connection_log(std::io::sink())
        .with_verifications_at_once(std::num::NonZeroU32::MIN);
    let relay = shaman_relay::start(config, Arc::new(ScriptedProvider::new())).await?;
    let signers: Vec<_> = (0..48)
        .map(|i| deterministic_signer(IdentityKind::SoftwareMlDsa87, [i; 32]))
        .collect();
    // Signing can take longer than verification. Hold every signed proof
    // until all the challenges have been answered, then flush together.
    let ready = timeout(
        LIMIT,
        try_join_all(signers.iter().map(|device| async {
            let mut request = format!("ws://{addr}{ENDPOINT_PATH}").into_client_request()?;
            request.headers_mut().insert(
                SERVER_FINGERPRINT_HEADER,
                device.fingerprint().to_hex().parse()?,
            );
            let (mut ws, _) =
                tokio_tungstenite::client_async(request, TcpStream::connect(addr).await?).await?;
            let (opening, hello) = v3::Opening::start(device, &public, true);
            ws.send(Message::Text(hello.encode().map_err(proof)?.into()))
                .await?;
            let (pending, signed) = opening
                .answer(
                    &reply(&mut ws).await?,
                    &shaman_identity::SignContext::local(),
                )
                .await
                .map_err(proof)?;
            Ok::<_, anyhow::Error>((
                ws,
                pending,
                Message::Text(signed.encode().map_err(proof)?.into()),
            ))
        })),
    )
    .await??;
    timeout(
        LIMIT,
        try_join_all(
            ready
                .into_iter()
                .map(|(mut ws, pending, signed)| async move {
                    ws.send(signed).await?;
                    ensure!(
                        pending
                            .finish(&reply(&mut ws).await?)
                            .map_err(proof)?
                            .packets()
                    );
                    Ok::<_, anyhow::Error>(())
                }),
        ),
    )
    .await??;
    let stats = relay
        .workload_metrics()
        .context("missing workload counters")?
        .verification;
    println!("single verifier {}", serde_json::to_string(&stats)?);
    ensure!(
        stats.succeeded as usize == signers.len()
            && stats.peak_waiting > 0
            && stats.waiting == 0
            && !stats.queue_delay_max.is_zero()
    );
    relay.shutdown().await
}

// The installed client uses ordinary system trust. Keep its synthetic
// login on HTTP loopback and switch only the proxy's upstream process.
async fn endpoint(current: &Path, bin: &Path) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut node = DisposableNode::new("packet", current, None, false)?;
    let direct = SocketAddr::from((LOCAL.0, pick_free_tcp_port()?));
    std::fs::write(
        node.config_dir.join("shaman.jsonc"),
        json!({"serving":{"enabled":true,"listener":true,"bindAddress":LOCAL.0,"port":direct.port()}}).to_string(),
    )?;
    let api = LoopbackApi::new(node.start(LIMIT)?)?;
    let listener = TcpListener::bind(LOCAL).await?;
    let public = format!("http://{}", listener.local_addr()?);
    let backend = SocketAddr::from((LOCAL.0, pick_free_tcp_port()?));
    let proxy = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                if let Ok(mut upstream) = TcpStream::connect(backend).await {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                }
            });
        }
    });
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [5; 32]);
    bootstrap(dir.path(), &[&peer], backend, &public, ACCOUNT, Some(&api)).await?;
    let mut shard = Shard::start(bin, dir.path(), &public, backend, None).await?;
    assert_relay_machines_usable(&api, &public, "after restart").await?;
    let serve = |choice: &str| -> Result<()> {
        ensure!(
            node.base_command()
                .args(["relay", "serve-through", &public, choice])
                .output()?
                .status
                .success(),
            "serve-through failed"
        );
        Ok(())
    };
    serve("on")?;
    let dialer = PqDialer::new();
    let packets = PacketDialer::new(&dialer, &public, LIMIT);
    let (pin, first) = timeout(LIMIT, async {
        loop {
            let list = dialer
                .list_logins(&public, &peer, LIMIT)
                .await
                .map_err(proof)?;
            if let Some(login) = list
                .logins
                .iter()
                .find(|l| l.waiting && l.fingerprint != peer.fingerprint())
            {
                match packets.join(&peer, login.fingerprint).await {
                    Ok(leg) => {
                        break Ok::<_, anyhow::Error>((login.fingerprint, leg));
                    }
                    Err(Refusal::NotWaiting) => {}
                    Err(err) => return Err(proof(err)),
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .context("waiting for both endpoint waits")??;
    let issued = node.cli_json(&[
        "serve",
        "invite",
        "--no-addresses",
        "--relay",
        &public,
        "--json",
    ])?;
    let invite = parse_invite_v2(issued["invite"].as_str().context("missing invite")?)
        .map_err(|_| anyhow!("invalid synthetic invite"))?;
    ensure!(invite.serving_pin == pin);
    let config = MultipathConfig::default().with_timings(
        MultipathTimings::default()
            .with_probe_interval(Duration::from_millis(100))
            .with_poll_tick(Duration::from_millis(10)),
    );
    let (client, routes) = PacketRoutes::websocket(None)?;
    let target = |addr| {
        H3PairingDialTarget::new(&client, pin, &peer, addr)
            .with_config(H3PairingClientConfig::default().with_packet_routes(routes.clone()))
    };
    let open = async || {
        routes
            .install(packets.join(&peer, pin).await.map_err(proof)?)
            .map_err(anyhow::Error::from)
    };
    let mut request = EnrollmentRequest {
        hostname: Some("fixture".into()),
        protocol_version: shaman_protocol::PROTOCOL_VERSION,
        offer: None,
        phase: EnrollmentPhase::Prepare,
        network_sharing: None,
        network_sharing_seq: None,
        acked_serving_share: None,
        offer_network_read: None,
        offer_network_sharing: None,
        network_sharing_reviewed: false,
        retained_identity: false,
    };
    let prepare = routes.install(first)?;
    ensure!(matches!(
        H3PairingClient::prepare_enrolment(
            &target(prepare.route().tuple.remote()),
            invite.token.clone(),
            &request
        )
        .await?,
        H3PrepareOutcome::Prepared { .. }
    ));
    drop(prepare);
    request.phase = EnrollmentPhase::Commit;
    let commit = open().await?;
    ensure!(matches!(
        H3PairingClient::commit_enrolment(
            &target(commit.route().tuple.remote()),
            invite.token,
            &request
        )
        .await?,
        H3CommitOutcome::Committed { .. }
    ));
    drop(commit);
    let packet = open().await?;
    let (connection, health) =
        H3PairingClient::connect_authenticated(&target(packet.route().tuple.remote())).await?;
    ensure!(health.protocol_version == super::read_build_info(current)?.protocol_version);
    let (status, byte_health, _) = dial_health_carried(
        &dialer,
        &public,
        pin,
        &peer,
        PairingProtocol::CURRENT,
        LIMIT,
        Default::default(),
    )
    .await
    .map_err(proof)?;
    ensure!(
        status.is_success()
            && byte_health.is_some_and(|h| h.protocol_version == health.protocol_version)
    );
    println!("authenticated health passed over HTTP/3 packets and HTTP/2 bytes");

    // Each independent direct connection needs its own bilaterally validated
    // backup. Wait for real idle probes before promoting the group together.
    let mut group = Vec::new();
    for _ in 0..8 {
        let (endpoint, paths) =
            PacketRoutes::bind(std::net::UdpSocket::bind(LOCAL)?, None, config.clone())?;
        let direct_target = H3PairingDialTarget::new(&endpoint, pin, &peer, direct)
            .with_config(H3PairingClientConfig::default().with_packet_routes(paths.clone()));
        let (conn, _) = timeout(
            LIMIT,
            H3PairingClient::connect_authenticated(&direct_target),
        )
        .await
        .context("direct health")??;
        let backup = paths.install(packets.join(&peer, pin).await.map_err(proof)?)?;
        let (route, path) = timeout(
            LIMIT,
            conn.paths()
                .context("no path coordinator")?
                .validate(&backup),
        )
        .await
        .context("validate standby")??;
        let stats = conn
            .quic_connection()
            .path_stats(path)
            .context("missing backup")?;
        group.push((conn, (endpoint, backup), route, path, stats));
    }
    println!("validated {} backups", group.len());
    let probes = timeout(
        LIMIT,
        try_join_all(group.iter().map(|(conn, _, _, path, before)| async move {
            loop {
                let stats = conn
                    .quic_connection()
                    .path_stats(*path)
                    .context("standby retired")?;
                let count = stats.frame_tx.path_challenge - before.frame_tx.path_challenge;
                if count >= 3 && stats.frame_rx.path_response >= before.frame_rx.path_response + 3 {
                    ensure!(
                        conn.paths()
                            .unwrap()
                            .handle
                            .snapshot()
                            .await?
                            .active_primary
                            != Some(*path)
                    );
                    return Ok::<_, anyhow::Error>(count);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })),
    )
    .await
    .context("observe standby responses")??;
    let started = Instant::now();
    let times = timeout(
        LIMIT,
        try_join_all(group.iter().map(|(conn, _, route, path, _)| async move {
            let id = conn.stable_id();
            let paths = conn.paths().unwrap();
            ensure!(paths.handle.promote_route(*route).await? == *path);
            ensure!(matches!(
                conn.check_health().await?,
                H3HealthCheckOutcome::Compatible(_)
            ));
            ensure!(
                conn.stable_id() == id
                    && paths.handle.snapshot().await?.active_primary == Some(*path)
            );
            Ok::<_, anyhow::Error>(started.elapsed().as_micros())
        })),
    )
    .await
    .context("promote standbys")??;
    println!(
        "validated standby probes {} simultaneous promotion through health {}",
        probes.iter().sum::<u64>(),
        distribution(times)
    );
    serve("off")?;
    timeout(LIMIT, async {
        while shard.status().await?["packet_associations"] != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("stop serving")??;
    drop((group, packet, connection));
    node.stop()?;
    proxy.abort();
    shard.child.kill().await?;
    Ok(())
}

// Terminate TLS before routing. Only the two synthetic pins belonging to
// the first account go to shard zero. Unknown pins reach shard one, where
// the relay must still require a valid login.
fn tls() -> Result<(TlsAcceptor, PqDialer)> {
    let key = rcgen::KeyPair::generate()?;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Fixture root");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let root = params.self_signed(&key)?;
    let leaf = rcgen::KeyPair::generate()?;
    let cert = rcgen::CertificateParams::new(vec![LOCAL.0.to_string()])?
        .signed_by(&leaf, &rcgen::Issuer::from_params(&params, &key))?;
    let cfg = rustls::ServerConfig::builder_with_provider(shaman_tls::pq_relay_https_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.serialize_der()).into(),
        )?;
    Ok((
        TlsAcceptor::from(Arc::new(cfg)),
        PqDialer::new().with_extra_roots(vec![root.der().clone()]),
    ))
}

fn routing_pin(header: &[u8]) -> Result<&str> {
    let mut values = std::str::from_utf8(header)?
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case(SERVER_FINGERPRINT_HEADER))
        .map(|(_, v)| v.trim());
    let pin = values.next().context("missing routing pin")?;
    ensure!(
        values.next().is_none() && pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit())
    );
    Ok(pin)
}

async fn proxy(
    listener: TcpListener,
    tls: TlsAcceptor,
    backends: [SocketAddr; 2],
    pins: [String; 2],
    cuts: [mpsc::Sender<tokio::sync::oneshot::Sender<()>>; 2],
) -> Result<()> {
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        let (stream, _) = tokio::select! {
            Some(done) = tasks.join_next() => { done??; continue; }
            incoming = listener.accept() => incoming?,
        };
        let tls = tls.clone();
        let pins = pins.clone();
        let cuts = cuts.clone();
        tasks.spawn(async move {
            stream.set_nodelay(true)?;
            let (mut client, mut upstream, leg) = timeout(LIMIT, async {
                let mut client = tls.accept(stream).await?;
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    ensure!(head.len() < 8192);
                    head.push(client.read_u8().await?);
                }
                let pin = routing_pin(&head)?;
                let leg = pins.iter().position(|v| v == pin);
                let idx = usize::from(leg.is_none());
                let mut upstream = TcpStream::connect(backends[idx]).await?;
                upstream.set_nodelay(true)?;
                upstream.write_all(&head).await?;
                Ok::<_, anyhow::Error>((client, upstream, leg))
            })
            .await??;
            let (close, lost) = tokio::sync::oneshot::channel();
            if let Some(index) = leg {
                let _ = cuts[index].send(close).await;
            }
            tokio::select! {
                Ok(()) = lost => {}
                _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
            }
            Ok::<_, anyhow::Error>(())
        });
    }
}

fn proof<T: std::fmt::Debug>(err: T) -> anyhow::Error {
    anyhow!("relay request failed: {err:?}")
}

async fn exchange(a: &mut PacketLeg, b: &mut PacketLeg, seq: u32) -> Result<()> {
    let mut payload = [0u8; 1200];
    payload[..4].copy_from_slice(&seq.to_be_bytes());
    ensure!(a.try_send(&payload));
    ensure!(b.recv().await.as_deref() == Some(payload.as_slice()));
    payload[4] = 1;
    ensure!(b.try_send(&payload));
    ensure!(a.recv().await.as_deref() == Some(payload.as_slice()));
    Ok(())
}

fn distribution(mut times: Vec<u128>) -> Value {
    times.sort_unstable();
    let p = |n: usize| times[(times.len() * n).div_ceil(100) - 1];
    json!({"count":times.len(),"p50_us":p(50),"p95_us":p(95),"p99_us":p(99),"worst_us":p(100)})
}

async fn recover_leg(
    mut lost: PacketLeg,
    survivor: &mut PacketLeg,
    cuts: &mut mpsc::Receiver<tokio::sync::oneshot::Sender<()>>,
    runs: u32,
    side: &str,
) -> Result<PacketLeg> {
    let mut times = Vec::new();
    let stable = survivor.association();
    for seq in 0..runs {
        let old = lost.recovery();
        let cut = timeout(LIMIT, cuts.recv())
            .await?
            .context("proxy stopped")?;
        let start = Instant::now();
        cut.send(()).map_err(|_| anyhow!("lost tunnel"))?;
        timeout(LIMIT, lost.closed()).await?;
        ensure!(!lost.try_send(&[0]));
        lost = timeout(LIMIT, lost.reprove()).await?.map_err(proof)?;
        let new = lost.recovery();
        ensure!(
            new.association == old.association
                && new.leg == old.leg
                && old.generation.checked_add(1) == Some(new.generation)
                && new.credential != old.credential
                && survivor.association() == stable
        );
        timeout(LIMIT, exchange(&mut lost, survivor, seq)).await??;
        times.push(start.elapsed().as_micros());
    }
    println!("{side} reproof_roundtrip {}", distribution(times));
    Ok(lost)
}

// Compare on the same observer connection so a commit from the running
// process is visible even if its rows have already been deleted.
fn data_version(db: &mut diesel::SqliteConnection) -> Result<i32> {
    use diesel::RunQueryDsl;
    #[derive(diesel::QueryableByName)]
    struct Version {
        #[diesel(sql_type = diesel::sql_types::Integer)]
        data_version: i32,
    }
    Ok(diesel::sql_query("PRAGMA data_version")
        .get_result::<Version>(db)?
        .data_version)
}

async fn listener_capacity(shard: &Shard, addr: SocketAddr) -> Result<()> {
    // One proven wait is already held. Fill the other permits and go
    // one over, without waiting out the production greeting deadline.
    let mut sockets = Vec::with_capacity(8192);
    for _ in 0..128 {
        sockets.extend(try_join_all((0..64).map(|_| TcpStream::connect(addr))).await?);
    }
    loop {
        let shed = shard.status().await?["pressure"]["connections_shed"]
            .as_u64()
            .context("missing shed count")?;
        if shed != 0 {
            ensure!(shed == 1);
            println!(
                "listener_cap 8192 shed {shed} resources {}",
                shard.resources()?
            );
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub async fn run(
    current: &Path,
    bin: &Path,
    runs: u32,
    capacity: bool,
    udp: bool,
    previous: Option<(&Path, &Path)>,
) -> Result<()> {
    use diesel::Connection;
    if let Some((old, relay)) = previous {
        ensure!(super::read_build_info(old)?.protocol_version == 153);
        for (peer, server, label) in [
            (old, current, "phase3 to phase4"),
            (current, old, "phase4 to phase3"),
        ] {
            super::exercise_compatible_direction(
                label,
                peer,
                server,
                &super::read_build_info(server)?,
                LIMIT,
            )
            .await?;
            println!("{label} passed");
        }
        endpoint(old, bin)
            .await
            .context("phase 3 server behind phase 4 relay")?;
        endpoint(current, relay)
            .await
            .context("phase 4 server behind phase 3 relay")?;
    }
    endpoint(current, bin)
        .await
        .context("release endpoint login and listing")?;
    if capacity {
        verification_burst().await.context("verification queue")?;
    }
    let listener = TcpListener::bind(LOCAL).await?;
    let address = format!("https://{}", listener.local_addr()?);
    let (tls, dialer) = tls()?;
    let device = |i| deterministic_signer(IdentityKind::SoftwareMlDsa87, [i; 32]);
    let (caller, server, other, unknown) = (device(1), device(2), device(3), device(4));
    let dirs = [tempfile::tempdir()?, tempfile::tempdir()?];
    for (dir, (account, devices)) in dirs.iter().zip([
        (ACCOUNT, vec![&caller, &server]),
        ("second-account", vec![&other]),
    ]) {
        let addr = SocketAddr::from((LOCAL.0, pick_free_tcp_port()?));
        bootstrap(
            dir.path(),
            &devices,
            addr,
            &format!("http://{addr}"),
            account,
            None,
        )
        .await?;
    }
    let backend = SocketAddr::from((LOCAL.0, pick_free_tcp_port()?));
    let destination = if udp {
        Some(std::net::UdpSocket::bind(LOCAL)?.local_addr()?)
    } else {
        None
    };
    let second = SocketAddr::from((LOCAL.0, pick_free_tcp_port()?));
    let mut isolated = Shard::start(bin, dirs[1].path(), &address, second, None).await?;
    let (call, mut caller_cuts) = mpsc::channel(2);
    let (serve, mut serving_cuts) = mpsc::channel(2);
    let task = tokio::spawn(proxy(
        listener,
        tls,
        [backend, second],
        [caller.fingerprint().to_hex(), server.fingerprint().to_hex()],
        [call, serve],
    ));
    let packets = PacketDialer::new(&dialer, &address, LIMIT);
    if let Some((_, old_relay)) = previous {
        let mut old = Shard::start(old_relay, dirs[0].path(), &address, backend, None).await?;
        timeout(LIMIT, mixed::old_relay(&packets, &caller, &server))
            .await
            .context("phase 3 format selection")??;
        old.child.kill().await?;
        // Discard the closed wait and both data tunnel handles.
        caller_cuts.recv().await.context("old caller")?;
        serving_cuts.recv().await.context("old wait")?;
        serving_cuts.recv().await.context("old serving")?;
    }
    let mut shard = Shard::start(bin, dirs[0].path(), &address, backend, destination).await?;
    let mut db = diesel::SqliteConnection::establish(shard.db.to_str().context("database path")?)?;
    let before = data_version(&mut db)?;
    let _other = packets.wait(&other).await.map_err(proof)?;
    ensure!(matches!(
        packets.wait(&unknown).await,
        Err(Refusal::LoginNeeded)
    ));
    let mut wait = packets.wait(&server).await.map_err(proof)?;
    // The first serving tunnel is the independent standing wait. Never
    // close it when interrupting one of the accepted data connections.
    drop(
        timeout(LIMIT, serving_cuts.recv())
            .await?
            .context("missing wait tunnel")?,
    );
    ensure!(matches!(
        packets.join(&other, server.fingerprint()).await,
        Err(Refusal::UnknownServer)
    ));
    let idle = shard.resources()?;
    let (mut a, mut b) = tokio::try_join!(packets.join(&caller, server.fingerprint()), async {
        packets.accept(&server, wait.reach().await?).await
    })
    .map_err(proof)?;
    let mut sockets = shaman_quic::packet::shared::SharedSockets::default();
    let mut socket_owner = None;
    let mut delayed = None;
    let rotation = Arc::new(mixed::Rotation::default());
    if let Some(dest) = destination {
        let socket = std::net::UdpSocket::bind(LOCAL)?;
        delayed = Some(socket.try_clone()?);
        let opened = sockets.open(socket, None, None, move |_, to| to == dest)?;
        timeout(
            LIMIT,
            mixed::combinations(&mut a, &mut b, &opened.2, &shard),
        )
        .await??;
        socket_owner = Some(opened);
    }
    let mut a = recover_leg(a, &mut b, &mut caller_cuts, runs, "caller").await?;
    let b = recover_leg(b, &mut a, &mut serving_cuts, runs, "serving").await?;
    // Save just the two current tunnels before opening the other 255 joins.
    let cuts = if udp {
        Some((
            caller_cuts.recv().await.context("caller tunnel")?,
            serving_cuts.recv().await.context("serving tunnel")?,
        ))
    } else {
        None
    };
    drop((caller_cuts, serving_cuts));
    let (mut bytes, _) = dialer.open(&address, &server, LIMIT).await.map_err(proof)?;
    bytes.say(&ServerMessage::Wait).await.map_err(proof)?;
    ensure!(matches!(
        timeout(LIMIT, bytes.hear()).await?,
        Some(RelayMessage::Waiting)
    ));
    let stop = Arc::new(Stop::default());
    let (mut tx, mut recv) = timeout(LIMIT, async {
        tokio::try_join!(
            async {
                dialer
                    .join(&address, &caller, server.fingerprint(), LIMIT, stop.clone())
                    .await
                    .map_err(proof)
            },
            async {
                let Some(RelayMessage::Reach { join }) = bytes.hear().await else {
                    anyhow::bail!("missing byte reach")
                };
                dialer
                    .accept(&address, &server, join.0, LIMIT, stop.clone())
                    .await
                    .map_err(proof)
            }
        )
    })
    .await??;
    let mut legs = vec![(a, b)];
    let mut opening = vec![];
    while legs.len() < 255 {
        // Issue a full destination window before accepting. Proof completion
        // order is independent on each leg, so match by association only.
        let width = (255 - legs.len()).min(shaman_relay::JOINS_ASKED_PER_SERVER);
        let start = Instant::now();
        let calls = try_join_all((0..width).map(|_| async {
            let leg = packets.join(&caller, server.fingerprint()).await?;
            Ok::<_, Refusal>((leg, start.elapsed().as_micros()))
        }));
        let accepts = async {
            let mut handles = Vec::new();
            for _ in 0..width {
                handles.push(wait.reach().await?);
            }
            try_join_all(handles.into_iter().map(|h| packets.accept(&server, h))).await
        };
        let (calls, mut accepted) = timeout(LIMIT, async { tokio::try_join!(calls, accepts) })
            .await?
            .map_err(proof)?;
        for (leg, elapsed) in calls {
            let index = accepted
                .iter()
                .position(|peer| peer.association().0 == leg.association().0)
                .context("missing serving leg")?;
            legs.push((leg, accepted.swap_remove(index)));
            opening.push(elapsed);
        }
    }
    ensure!(matches!(
        packets.join(&caller, server.fingerprint()).await,
        Err(Refusal::CapReached { limit: 256, .. })
    ));
    if let Some((_, _, port)) = &socket_owner {
        timeout(LIMIT, mixed::activate(&mut legs, port, &rotation))
            .await
            .context("mixed carrier setup")??;
    }
    let active = shard.status().await?;
    ensure!(
        data_version(&mut db)? == before,
        "live joins changed the database"
    );
    let pressure = &active["pressure"];
    ensure!(
        pressure["connections_at_once"] == 8192
            && pressure["joined_connections_per_account"] == 256
            && pressure["active_joins"] == 256
    );
    ensure!(
        active["packet_associations"] == 255
            && active["byte_joins"] == 1
            && active["recoveries"] == 2 * u64::from(runs)
            && active["udp"]["endpoint"].is_null() != udp
    );
    ensure!(isolated.status().await?["packet_associations"] == 0);
    println!("open {}", distribution(opening));
    println!(
        "idle {idle} active {} pressure {pressure}",
        shard.resources()?
    );
    let recovering = cuts.map(|cuts| (legs.remove(0), cuts));
    let start = Instant::now();
    let retries = std::sync::atomic::AtomicUsize::default();
    let transfer = async {
        try_join_all(legs.iter_mut().enumerate().map(|(index, (a, b))| {
            let retries = &retries;
            let rotation = &rotation;
            let delayed = delayed.as_ref();
            async move {
                for seq in 0..runs {
                    if udp {
                        // Stagger senders below the ingress budget before retries.
                        let ms = 100 * u64::from(seq) + index as u64 % 100;
                        tokio::time::sleep_until((start + Duration::from_millis(ms)).into()).await;
                        // The first pair was removed for simultaneous recovery.
                        let rotate = index + 1 == mixed::ROTATING && seq == 0;
                        let started = Instant::now();
                        if rotate {
                            rotation
                                .rotate(a, delayed.context("missing UDP socket")?)
                                .await?;
                        }
                        mixed::round_trip(a, b, index as u8, seq, retries).await?;
                        if rotate {
                            println!("rekey_roundtrip_us {}", started.elapsed().as_micros());
                        }
                    } else {
                        exchange(a, b, seq).await?;
                    }
                }
                Ok::<_, anyhow::Error>(())
            }
        }))
        .await
    };
    let duration = if udp {
        Duration::from_millis(100 * u64::from(runs))
    } else {
        Duration::ZERO
    };
    let (_, _, _, healed) = timeout(LIMIT + duration, async {
        tokio::try_join!(
            transfer,
            async {
                if udp {
                    tokio::time::sleep_until((start + Duration::from_millis(150)).into()).await;
                    let early = shard.status().await?;
                    println!("early ingress {}", early["udp"]["last_data_from"]);
                    for side in ["joining", "serving"] {
                        ensure!(
                            early["udp"]["last_data_from"][side]
                                .as_u64()
                                .is_some_and(|n| n > 0)
                        );
                    }
                }
                Ok::<_, anyhow::Error>(())
            },
            async {
                tx.write_all(b"byte").await?;
                tx.flush().await?;
                let mut buf = [0; 4];
                recv.read_exact(&mut buf).await?;
                ensure!(&buf == b"byte");
                println!("byte_control_us {}", start.elapsed().as_micros());
                Ok::<_, anyhow::Error>(())
            },
            async {
                match recovering {
                    Some((pair, cuts)) => mixed::recover(pair, cuts, runs).await.map(Some),
                    None => Ok(None),
                }
            }
        )
    })
    .await??;
    println!(
        "packet_bytes {} elapsed_us {} after {}",
        255 * 2400 * u64::from(runs),
        start.elapsed().as_micros(),
        shard.resources()?
    );
    if let Some(pair) = healed {
        println!("retransmits {}", retries.into_inner());
        rotation.check()?;
        legs.push(pair);
        let status = shard.status().await?;
        ensure!(status["recoveries"] == 2 * u64::from(runs) + 2);
        println!(
            "mixed ingress {} shed {}",
            status["udp"]["last_data_from"], status["pressure"]["udp_datagrams_shed"]
        );
        // One missed maintenance echo retires a leg. Preserve the actual
        // load observation, including complete retreat to framed delivery.
        // After withdrawal the counters must clear. Require fresh validation
        // of every combination on the recovered pair at full account capacity.
        timeout(LIMIT, mixed::withdraw(&mut legs)).await??;
        let (_, _, port) = socket_owner.as_ref().context("missing UDP socket")?;
        let (left, right) = legs.last_mut().context("missing recovered pair")?;
        timeout(LIMIT, mixed::combinations(left, right, port, &shard)).await??;
        println!(
            "rekey 1 -> 2, delayed marker fenced, fresh bidirectional UDP and withdrawal passed"
        );
    }
    drop((tx, recv, socket_owner));
    timeout(
        LIMIT,
        try_join_all(legs.into_iter().map(|(a, b)| async move {
            a.release().await.map_err(proof)?;
            b.closed().await;
            Ok::<_, anyhow::Error>(())
        })),
    )
    .await??;
    shard.check_log(256).await?;
    let final_status = shard.status().await?;
    ensure!(final_status["pressure"]["active_joins"] == 0 && final_status["packet_pending"] == 0);
    println!("released {}", final_status["traffic"]);
    ensure!(
        data_version(&mut db)? == before,
        "completed joins changed the database"
    );
    if capacity {
        timeout(LIMIT, listener_capacity(&isolated, second))
            .await
            .context("listener burst")??;
    }
    task.abort();
    shard.child.kill().await?;
    isolated.child.kill().await?;
    let store = shaman_relay::Store::open(&shard.db)?;
    ensure!(store.logins().await?.len() == 2 && store.accounts().await?.len() == 1);
    Ok(())
}

#[path = "phase_4_verification.rs"]
mod mixed;
