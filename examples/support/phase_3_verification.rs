//! Phase 3 release workload. Only temporary stores and loopback listeners.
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
    async fn start(bin: &Path, dir: &Path, address: &str, backend: SocketAddr) -> Result<Self> {
        let db = dir.join("relay.db");
        let log = dir.join("lines");
        let child = Command::new(bin)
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
            ])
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

// The installed client uses ordinary system trust. Keep its synthetic
// login on HTTP loopback and switch only the proxy's upstream process.
async fn endpoint(current: &Path, bin: &Path) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut node = DisposableNode::new("packet", current, None, false)?;
    std::fs::write(
        node.config_dir.join("shaman.jsonc"),
        r#"{"serving":{"enabled":true,"listener":false}}"#,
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
    let mut shard = Shard::start(bin, dir.path(), &public, backend).await?;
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
    let (leg, stream) = timeout(LIMIT, async {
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
                        let stream = dialer
                            .join(
                                &public,
                                &peer,
                                login.fingerprint,
                                LIMIT,
                                Arc::new(Stop::default()),
                            )
                            .await
                            .map_err(proof)?;
                        break Ok::<_, anyhow::Error>((leg, stream));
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
    serve("off")?;
    timeout(LIMIT, leg.closed()).await?;
    drop(stream);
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
    cuts: mpsc::Sender<tokio::sync::oneshot::Sender<()>>,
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
            let (mut client, mut upstream, caller) = timeout(LIMIT, async {
                let mut client = tls.accept(stream).await?;
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    ensure!(head.len() < 8192);
                    head.push(client.read_u8().await?);
                }
                let pin = routing_pin(&head)?;
                let idx = usize::from(!pins.iter().any(|v| v == pin));
                let mut upstream = TcpStream::connect(backends[idx]).await?;
                upstream.set_nodelay(true)?;
                upstream.write_all(&head).await?;
                Ok::<_, anyhow::Error>((client, upstream, pin == pins[0]))
            })
            .await??;
            let (close, lost) = tokio::sync::oneshot::channel();
            if caller {
                let _ = cuts.send(close).await;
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

pub async fn run(current: &Path, bin: &Path, runs: u32, capacity: bool) -> Result<()> {
    use diesel::Connection;
    endpoint(current, bin)
        .await
        .context("release endpoint login and listing")?;
    println!("endpoint listing passed");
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
    let mut shard = Shard::start(bin, dirs[0].path(), &address, backend).await?;
    let second = SocketAddr::from((LOCAL.0, pick_free_tcp_port()?));
    let mut isolated = Shard::start(bin, dirs[1].path(), &address, second).await?;
    let mut db = diesel::SqliteConnection::establish(shard.db.to_str().context("database path")?)?;
    let before = data_version(&mut db)?;
    let (cuts, mut rx) = mpsc::channel(4);
    let task = tokio::spawn(proxy(
        listener,
        tls,
        [backend, second],
        [caller.fingerprint().to_hex(), server.fingerprint().to_hex()],
        cuts,
    ));
    let packets = PacketDialer::new(&dialer, &address, LIMIT);
    let _other = packets.wait(&other).await.map_err(proof)?;
    ensure!(matches!(
        packets.wait(&unknown).await,
        Err(Refusal::LoginNeeded)
    ));
    let mut wait = packets.wait(&server).await.map_err(proof)?;
    ensure!(matches!(
        packets.join(&other, server.fingerprint()).await,
        Err(Refusal::UnknownServer)
    ));
    let mut join = async || {
        tokio::try_join!(packets.join(&caller, server.fingerprint()), async {
            packets.accept(&server, wait.reach().await?).await
        })
        .map_err(proof)
    };
    let idle = shard.resources()?;
    let (mut a, mut b) = join().await?;
    let mut times = Vec::new();
    for seq in 0..runs {
        let old = a.recovery();
        let cut = timeout(LIMIT, rx.recv()).await?.context("proxy stopped")?;
        let start = Instant::now();
        cut.send(()).map_err(|_| anyhow!("lost tunnel"))?;
        timeout(LIMIT, a.closed()).await?;
        ensure!(!a.try_send(&[0]));
        a = timeout(LIMIT, a.reprove()).await?.map_err(proof)?;
        ensure!(
            a.recovery().association == old.association
                && a.recovery().generation > old.generation
                && a.recovery().credential != old.credential
        );
        timeout(LIMIT, exchange(&mut a, &mut b, seq)).await??;
        times.push(start.elapsed().as_micros());
    }
    drop(rx);
    println!("reproof_roundtrip {}", distribution(times));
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
        let start = Instant::now();
        legs.push(join().await?);
        opening.push(start.elapsed().as_micros());
    }
    ensure!(matches!(
        packets.join(&caller, server.fingerprint()).await,
        Err(Refusal::CapReached { limit: 256, .. })
    ));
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
            && active["recoveries"] == runs
            && active["udp"]["endpoint"].is_null()
    );
    ensure!(isolated.status().await?["packet_associations"] == 0);
    println!("open {}", distribution(opening));
    println!(
        "idle {idle} active {} pressure {pressure}",
        shard.resources()?
    );
    let start = Instant::now();
    timeout(LIMIT, async {
        tokio::try_join!(
            async {
                try_join_all(legs.iter_mut().map(|(a, b)| async move {
                    for seq in 0..runs {
                        exchange(a, b, seq).await?;
                    }
                    Ok::<_, anyhow::Error>(())
                }))
                .await?;
                Ok::<_, anyhow::Error>(())
            },
            async {
                tx.write_all(b"byte").await?;
                let mut buf = [0; 4];
                recv.read_exact(&mut buf).await?;
                ensure!(&buf == b"byte");
                Ok::<_, anyhow::Error>(())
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
    drop((tx, recv));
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
