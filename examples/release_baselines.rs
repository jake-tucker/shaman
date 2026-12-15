//! Reproducible release binary size & relay load baseline measurement,
//! comparison, and public-safety verification CLI (Spec #1168, Issue #1169).
//!
//! Subcommands:
//! - `size-measure`: builds (or inspects with `--skip-build`) like-for-like
//!   release artifacts and records stripped `shaman`, stripped `shaman-relay`,
//!   iOS Rust static archive (`libshaman_thin_client.a`), linked iOS executable
//!   (`Shaman.app/Shaman`), and duplicate-dependency audit separately in an
//!   allowlisted, public-safe JSON snapshot.
//! - `size-compare`: compares two size snapshots like-for-like against
//!   Spec #1168 growth budgets (5 MiB stripped `shaman`, 2 MiB stripped
//!   `shaman-relay`, 5 MiB iOS Rust archive, 3 MiB linked iOS executable).
//! - `relay-load`: exercises an in-process `shaman-relay` (`unstable-2`,
//!   configured at 8,192 connections / 256 joins per account) with synthetic
//!   identities to capture steady-state RSS per active join, sustained
//!   bidirectional byte-join throughput, CPU, handles, and separate relay
//!   verification vs. endpoint signing counts.
//! - `load-compare`: compares two relay load snapshots against Spec #1168
//!   budgets (<= +20% memory per equivalent active join, <= 10% byte throughput
//!   regression).
//! - `check-public-safe`: scans validation reports and JSON snapshots for
//!   personal paths, credentials, and non-synthetic invite strings.

use std::{
    collections::{BTreeSet, HashSet},
    env, fs,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use futures_util::future::join_all;
use rustls::pki_types::ServerName;
use shaman_identity::{
    CanonicalIdentity, Fingerprint, IdentityKind, IdentitySigner, SignContext,
    testing::deterministic_signer,
};
use shaman_pairing::{
    MULTIPLEXED, SERVING_IDENTITY_NAME,
    pq::{
        ClientEligibility, LatencySummary, PqServingMultiplexer, RELAY_TAKE_UPS_AT_ONCE,
        ServingHandshakeAdmission, pq_client_config, pq_server_config, pq_tls_connect_with_context,
    },
    relay::v2::{PqDialer, PqRelayPresence, PqRelayPresenceConfig, Stop},
};
use shaman_pairing_wire::baselines::{
    BASELINE_SCHEMA_VERSION, DuplicateDependencyAudit, MIB, RelayLoadBaselineSnapshot,
    ReleaseArtifactSizes, SizeBaselineSnapshot, compare_relay_load_baselines,
    compare_size_baselines, render_relay_load_comparison_markdown, render_size_comparison_markdown,
    scan_public_safe_text,
};
use shaman_relay::{
    Admission, AdmissionRule, Identity as RelayIdentity, RelayConfig, ScriptedProvider,
};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const DEFAULT_MAX_CONNECTIONS: u32 = 8192;
const DEFAULT_JOINS_PER_ACCOUNT: u32 = 256;
const CHUNK_BYTES: usize = 32 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "release_baselines",
    about = "Measure and compare release binary sizes, relay load baselines, and public-safe reports"
)]
struct Cli {
    #[command(subcommand)]
    command: BaselineCommand,
}

#[derive(Debug, Subcommand)]
enum BaselineCommand {
    /// Measure stripped server & relay (and optional iOS archive & linked executable) sizes.
    SizeMeasure {
        /// Phase label recorded in the snapshot (e.g. `pre-phase-1`, `phase-1`).
        #[arg(long, default_value = "pre-phase-1")]
        phase: String,
        /// Target triple (defaults to rustc host triple).
        #[arg(long)]
        target: Option<String>,
        /// Cargo release profile (defaults to `dist`, which strips + fat-LTOs shipping binaries).
        #[arg(long, default_value = "dist")]
        profile: String,
        /// Also measure iOS Rust archive (`libshaman_thin_client.a`) and linked executable (`Shaman.app/Shaman`) on macOS.
        #[arg(long)]
        include_ios: bool,
        /// Skip building and measure existing build outputs only.
        #[arg(long)]
        skip_build: bool,
        /// Anonymous environment category (e.g. `macOS arm64`, `Linux x86_64`).
        #[arg(long)]
        environment_category: Option<String>,
        /// Optional path to write the JSON snapshot (always prints JSON if omitted).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Compare two release size snapshots like-for-like against Spec #1168 budgets.
    SizeCompare {
        baseline: PathBuf,
        candidate: PathBuf,
        /// Emit JSON instead of Markdown.
        #[arg(long)]
        json: bool,
        /// Exit nonzero if any artifact exceeds its Spec #1168 growth budget.
        #[arg(long)]
        fail_on_budget: bool,
    },
    /// Capture an `unstable-2` relay byte-throughput and active-join memory rehearsal baseline.
    RelayLoad {
        /// Phase label recorded in the snapshot (e.g. `pre-phase-1`).
        #[arg(long, default_value = "pre-phase-1")]
        phase: String,
        /// Number of simultaneous active byte joins to hold open and benchmark.
        #[arg(long, default_value_t = 32)]
        joins: usize,
        /// Total bidirectional MiB transferred across the active joins.
        #[arg(long, default_value_t = 16)]
        payload_mib: usize,
        /// Anonymous environment category.
        #[arg(long)]
        environment_category: Option<String>,
        /// Optional path to write the JSON snapshot.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Compare two relay load snapshots against Spec #1168 memory and throughput budgets.
    LoadCompare {
        baseline: PathBuf,
        candidate: PathBuf,
        /// Emit JSON instead of Markdown.
        #[arg(long)]
        json: bool,
        /// Exit nonzero if memory or byte throughput misses Spec #1168 budgets.
        #[arg(long)]
        fail_on_budget: bool,
    },
    /// Scan one or more Markdown/JSON files for personal paths, secrets, or real invites.
    CheckPublicSafe {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        BaselineCommand::SizeMeasure {
            phase,
            target,
            profile,
            include_ios,
            skip_build,
            environment_category,
            out,
        } => {
            let snapshot = measure_sizes(
                &phase,
                target.as_deref(),
                &profile,
                include_ios,
                skip_build,
                environment_category.as_deref(),
            )?;
            write_public_safe_json(&snapshot, out.as_deref())?;
            Ok(())
        }
        BaselineCommand::SizeCompare {
            baseline,
            candidate,
            json,
            fail_on_budget,
        } => {
            let base: SizeBaselineSnapshot = read_json(&baseline)?;
            let cand: SizeBaselineSnapshot = read_json(&candidate)?;
            let report = compare_size_baselines(&base, &cand).map_err(|e| anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", render_size_comparison_markdown(&report));
            }
            if fail_on_budget && !report.all_within_budget {
                bail!("one or more release artifacts exceeded Spec #1168 growth targets");
            }
            Ok(())
        }
        BaselineCommand::RelayLoad {
            phase,
            joins,
            payload_mib,
            environment_category,
            out,
        } => {
            let snapshot =
                measure_relay_load(&phase, joins, payload_mib, environment_category.as_deref())
                    .await?;
            write_public_safe_json(&snapshot, out.as_deref())?;
            Ok(())
        }
        BaselineCommand::LoadCompare {
            baseline,
            candidate,
            json,
            fail_on_budget,
        } => {
            let base: RelayLoadBaselineSnapshot = read_json(&baseline)?;
            let cand: RelayLoadBaselineSnapshot = read_json(&candidate)?;
            let report = compare_relay_load_baselines(&base, &cand).map_err(|e| anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", render_relay_load_comparison_markdown(&report));
            }
            if fail_on_budget && !report.all_within_budget {
                bail!("relay load comparison missed Spec #1168 memory or throughput targets");
            }
            Ok(())
        }
        BaselineCommand::CheckPublicSafe { files } => {
            let mut total_findings = 0usize;
            for file in &files {
                let text = fs::read_to_string(file)
                    .with_context(|| format!("read {} for public-safety scan", file.display()))?;
                let findings = scan_public_safe_text(&text);
                if !findings.is_empty() {
                    total_findings += findings.len();
                    eprintln!("FAIL {}", file.display());
                    for finding in findings {
                        eprintln!("  {finding}");
                    }
                } else {
                    println!("OK   {}", file.display());
                }
            }
            if total_findings > 0 {
                bail!("public-safety check failed with {total_findings} finding(s)");
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Size measurement
// ---------------------------------------------------------------------------

fn measure_sizes(
    phase: &str,
    target_arg: Option<&str>,
    profile: &str,
    include_ios: bool,
    skip_build: bool,
    environment_category: Option<&str>,
) -> Result<SizeBaselineSnapshot> {
    let target = match target_arg {
        Some(t) => t.to_owned(),
        None => detect_host_triple()?,
    };
    let revision = git_head_revision()?;
    let toolchain = read_pinned_toolchain()?;
    let exe = target_exe_suffix(&target);

    if !skip_build {
        run_checked(
            "cargo",
            &[
                "build",
                "--profile",
                profile,
                "--locked",
                "--target",
                &target,
                "--package",
                "shaman",
                "--bin",
                "shaman",
            ],
            None,
        )?;
        run_checked(
            "cargo",
            &[
                "build",
                "--profile",
                profile,
                "--locked",
                "--target",
                &target,
                "--package",
                "shaman-relay",
            ],
            None,
        )?;
    }

    let profile_dir = if profile == "dev" { "debug" } else { profile };
    let shaman_path = PathBuf::from("target")
        .join(&target)
        .join(profile_dir)
        .join(format!("shaman{exe}"));
    let relay_path = PathBuf::from("target")
        .join(&target)
        .join(profile_dir)
        .join(format!("shaman-relay{exe}"));

    let shaman_stripped_bytes = Some(file_len(&shaman_path)?);
    let shaman_relay_stripped_bytes = Some(file_len(&relay_path)?);

    let (ios_target, ios_core_profile, ios_rust_archive_bytes, ios_linked_executable_bytes) =
        if include_ios {
            if !cfg!(target_os = "macos") {
                bail!("--include-ios is only supported on macOS with Xcode installed");
            }
            if !skip_build {
                run_checked_ios("scripts/build-ios-core.sh", &["device"], None)?;
                run_checked_ios(
                    "xcodebuild",
                    &[
                        "build",
                        "-project",
                        "Shaman.xcodeproj",
                        "-scheme",
                        "Shaman",
                        "-configuration",
                        "Release",
                        "-destination",
                        "generic/platform=iOS",
                        "-derivedDataPath",
                        "build/device",
                        "CODE_SIGNING_ALLOWED=NO",
                        "-quiet",
                    ],
                    Some(Path::new("ios")),
                )?;
            }
            let archive = PathBuf::from("target/aarch64-apple-ios/size/libshaman_thin_client.a");
            let linked =
                PathBuf::from("ios/build/device/Build/Products/Release-iphoneos/Shaman.app/Shaman");
            (
                Some("aarch64-apple-ios".to_owned()),
                Some("size".to_owned()),
                Some(file_len(&archive)?),
                Some(file_len(&linked)?),
            )
        } else {
            (None, None, None, None)
        };

    let duplicate_dependencies = audit_duplicate_dependencies()?;

    Ok(SizeBaselineSnapshot {
        schema_version: BASELINE_SCHEMA_VERSION,
        phase: phase.to_owned(),
        revision,
        toolchain,
        target,
        profile: profile.to_owned(),
        ios_target,
        ios_core_profile,
        environment_category: environment_category
            .map(str::to_owned)
            .unwrap_or_else(default_environment_category),
        recorded_date_utc: utc_date_string(),
        artifacts: ReleaseArtifactSizes {
            shaman_stripped_bytes,
            shaman_relay_stripped_bytes,
            ios_rust_archive_bytes,
            ios_linked_executable_bytes,
        },
        duplicate_dependencies,
    })
}

fn audit_duplicate_dependencies() -> Result<DuplicateDependencyAudit> {
    let output = Command::new("cargo")
        .args(["tree", "--locked", "--duplicates", "--prefix", "none"])
        .output()
        .context("run cargo tree --duplicates")?;
    if !output.status.success() {
        bail!(
            "cargo tree --duplicates failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut families = BTreeSet::new();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut current_root = true;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            current_root = true;
            continue;
        }
        if current_root
            && let Some(crate_name) = trimmed.split_whitespace().next()
            && !crate_name.is_empty()
        {
            families.insert(crate_name.to_owned());
            current_root = false;
        }
    }
    Ok(DuplicateDependencyAudit {
        duplicate_crate_families: families.len(),
        families: families.into_iter().collect(),
    })
}

// ---------------------------------------------------------------------------
// Relay load rehearsal baseline (`unstable-2`, 8192 conns / 256 joins/account)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct EnrolledSet(HashSet<Fingerprint>);

impl ClientEligibility for EnrolledSet {
    fn is_eligible(
        &self,
        identity: &CanonicalIdentity,
        _enrollment_token: Option<&shaman_pairing::invite_v2::InviteToken>,
    ) -> bool {
        self.0.contains(&identity.fingerprint())
    }
}

async fn log_in_v2(
    dialer: &PqDialer,
    relay_addr: &str,
    provider: &ScriptedProvider,
    subject: &str,
    user: &str,
    signer: &IdentitySigner,
    label: &str,
) -> Result<()> {
    let (mut conv, _) = dialer
        .open(relay_addr, signer, Duration::from_secs(10))
        .await
        .map_err(|err| anyhow!("open relay for login ({label}): {err:?}"))?;
    conv.say(&shaman_relay_protocol::v2::ServerMessage::BeginLogin {
        hostname: label.to_owned(),
    })
    .await
    .map_err(|err| anyhow!("BeginLogin ({label}): {err:?}"))?;
    let shaman_relay_protocol::v2::RelayMessage::LoginStarted { user_code, .. } = conv
        .hear()
        .await
        .context("relay closed before LoginStarted")?
    else {
        bail!("expected LoginStarted for {label}");
    };
    if !provider.approve(
        &user_code,
        RelayIdentity {
            subject: subject.to_owned(),
            username: user.to_owned(),
        },
    ) {
        bail!("scripted provider rejected approval for {label}");
    }
    match conv.hear().await {
        Some(shaman_relay_protocol::v2::RelayMessage::LoginDone { .. }) => {}
        other => bail!("expected LoginDone for {label}, got {other:?}"),
    }
    conv.close().await;
    Ok(())
}

async fn measure_relay_load(
    phase: &str,
    joins: usize,
    payload_mib: usize,
    environment_category: Option<&str>,
) -> Result<RelayLoadBaselineSnapshot> {
    if joins == 0 || joins > DEFAULT_JOINS_PER_ACCOUNT as usize {
        bail!("--joins must be in 1..={DEFAULT_JOINS_PER_ACCOUNT}");
    }
    if payload_mib == 0 {
        bail!("--payload-mib must be >= 1");
    }

    let revision = git_head_revision()?;
    let toolchain = read_pinned_toolchain()?;

    let tmp = tempfile::tempdir().context("create temp dir for relay load baseline")?;
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
    let admission = Admission::by([provider.clone() as Arc<dyn AdmissionRule>]);
    let probe = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?;
    let listen_addr = probe.local_addr()?;
    drop(probe);
    let relay_addr = format!("http://{listen_addr}");

    let config = RelayConfig::new(listen_addr, tmp.path().join("relay.db"), relay_addr.clone())
        .with_connection_log(std::io::sink())
        .with_admission(admission)
        .with_greeting_timeout(Duration::from_secs(10))
        .with_join_timeout(Duration::from_secs(10));

    let relay = shaman_relay::start(config, provider.clone())
        .await
        .context("start in-process unstable-2 RunningRelay")?;

    let dialer = PqDialer::new();
    let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, seed_for(0x51, 0));
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, seed_for(0x52, 0));
    let server_pin = server_signer.fingerprint();
    let client_pin = client_signer.fingerprint();

    log_in_v2(
        &dialer,
        &relay_addr,
        &provider,
        "synthetic-acct-1",
        "synthetic-user",
        &server_signer,
        "synthetic-srv",
    )
    .await?;
    log_in_v2(
        &dialer,
        &relay_addr,
        &provider,
        "synthetic-acct-1",
        "synthetic-user",
        &client_signer,
        "synthetic-peer",
    )
    .await?;

    let mut enrolled = HashSet::new();
    enrolled.insert(client_pin);
    let elig = Arc::new(EnrolledSet(enrolled));
    let direct_tls = pq_server_config(
        &server_signer,
        elig.clone(),
        vec![MULTIPLEXED.to_vec()],
        false,
    )?;
    let carried_tls = pq_server_config(&server_signer, elig, vec![MULTIPLEXED.to_vec()], true)?;
    let handshake_admission = ServingHandshakeAdmission::default();
    let mut mux = PqServingMultiplexer::start(
        handshake_admission.clone(),
        TlsAcceptor::from(direct_tls.config),
        TlsAcceptor::from(carried_tls.config),
        DEFAULT_JOINS_PER_ACCOUNT as usize,
    );
    let carried_inbox = mux.carried_inbox();

    let stop = Arc::new(Stop::default());
    let endpoint_sigs = Arc::new(AtomicU64::new(0));
    let mut presence = PqRelayPresence::start(
        dialer.clone(),
        relay_addr.clone(),
        server_signer.clone(),
        carried_inbox,
        Arc::clone(&stop),
        PqRelayPresenceConfig {
            answer_timeout: Duration::from_secs(10),
            handshake_timeout: Duration::from_secs(10),
            retry_initial: Duration::from_millis(15),
            retry_max: Duration::from_millis(120),
            max_take_ups_at_once: RELAY_TAKE_UPS_AT_ONCE,
            jitter_seed: Some(1),
        },
    );
    if !tokio::time::timeout(Duration::from_secs(10), presence.wait_until_waiting())
        .await
        .context("wait for serving relay presence")?
    {
        bail!("serving presence never became waiting at relay");
    }
    // Count server's Wait proof signature + login proofs (2).
    endpoint_sigs.fetch_add(3, Ordering::Relaxed);

    // Server acceptor task: echoes received bytes back over each carried PQ mTLS stream.
    let server_sigs = Arc::clone(&endpoint_sigs);
    let server_task = tokio::spawn(async move {
        let mut echo_tasks = Vec::new();
        while let Some(mut conn) = mux.next_established().await {
            let sigs = Arc::clone(&server_sigs);
            echo_tasks.push(tokio::spawn(async move {
                // 1 relay proof take-up signature + 1 PQ mTLS CertificateVerify signature.
                sigs.fetch_add(2, Ordering::Relaxed);
                let mut buf = vec![0u8; CHUNK_BYTES];
                loop {
                    match conn.stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if conn.stream.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = conn.stream.shutdown().await;
            }));
        }
        mux.shutdown();
        for task in echo_tasks {
            let _ = task.await;
        }
    });

    let rss_before_bytes = capture_current_rss();
    let (cpu_u_before, cpu_s_before, _) = capture_cpu_and_peak_rss();

    // 1. Open `joins` byte joins in waves of 16 (respecting the relay's
    //    per-destination pending-join cap) and hold all `joins` open
    //    simultaneously so RSS and throughput reflect the full active set.
    const WAVE_SIZE: usize = 16;
    let dialer = Arc::new(dialer);
    let mut active_streams = Vec::with_capacity(joins);
    let mut join_latencies = Vec::with_capacity(joins);
    let mut join_failures = 0usize;

    let mut remaining = joins;
    while remaining > 0 {
        let wave = remaining.min(WAVE_SIZE);
        remaining -= wave;
        let mut join_futs = Vec::with_capacity(wave);
        for _ in 0..wave {
            let dialer = Arc::clone(&dialer);
            let relay_addr = relay_addr.clone();
            let client_signer = client_signer.clone();
            let stop = Arc::clone(&stop);
            let sigs = Arc::clone(&endpoint_sigs);
            join_futs.push(async move {
                let t0 = Instant::now();
                let carried = dialer
                    .join(
                        &relay_addr,
                        &client_signer,
                        server_pin,
                        Duration::from_secs(15),
                        stop,
                    )
                    .await
                    .map_err(|err| anyhow!("relay join failed: {err:?}"))?;
                let client_tls =
                    pq_client_config(server_pin, &client_signer, None, vec![MULTIPLEXED.to_vec()])?;
                let connector = TlsConnector::from(client_tls.config);
                let server_name = ServerName::try_from(SERVING_IDENTITY_NAME)?;
                let tls = pq_tls_connect_with_context(
                    &connector,
                    server_name,
                    carried,
                    SignContext::local(),
                )
                .await?;
                // 1 relay join proof signature + 1 PQ mTLS CertificateVerify signature.
                sigs.fetch_add(2, Ordering::Relaxed);
                Ok::<_, anyhow::Error>((tls, t0.elapsed()))
            });
        }
        for res in join_all(join_futs).await {
            match res {
                Ok((stream, dur)) => {
                    active_streams.push(stream);
                    join_latencies.push(dur);
                }
                Err(_) => join_failures += 1,
            }
        }
    }
    if active_streams.is_empty() {
        bail!("all {joins} relay joins failed");
    }

    let rss_active_bytes = capture_current_rss();
    let open_fds_peak = capture_open_fd_count().map(|n| n as u64);

    // 2. Drive sustained bidirectional byte-join traffic across all active joins.
    let total_target_bytes = (payload_mib as u64) * MIB;
    let bytes_per_join = (total_target_bytes / active_streams.len() as u64).max(CHUNK_BYTES as u64);
    let payload_chunk = Arc::new(vec![0x5A_u8; CHUNK_BYTES]);

    let xfer_start = Instant::now();
    let xfer_tasks: Vec<_> = active_streams
        .into_iter()
        .map(|mut stream| {
            let chunk = Arc::clone(&payload_chunk);
            tokio::spawn(async move {
                let mut sent = 0u64;
                let mut recv_buf = vec![0u8; CHUNK_BYTES];
                while sent < bytes_per_join {
                    let to_send = ((bytes_per_join - sent) as usize).min(CHUNK_BYTES);
                    stream.write_all(&chunk[..to_send]).await?;
                    stream.read_exact(&mut recv_buf[..to_send]).await?;
                    sent += to_send as u64;
                }
                let _ = stream.shutdown().await;
                // Count both directions (client -> relay -> server -> relay -> client).
                Ok::<u64, anyhow::Error>(sent * 2)
            })
        })
        .collect();

    let mut payload_bytes_total = 0u64;
    for task in xfer_tasks {
        payload_bytes_total += task.await.context("join transfer task")??;
    }
    let xfer_elapsed = xfer_start.elapsed().max(Duration::from_millis(1));
    let byte_throughput_mib_per_sec =
        round2((payload_bytes_total as f64 / MIB as f64) / xfer_elapsed.as_secs_f64());

    let (cpu_u_after, cpu_s_after, peak_rss_rusage) = capture_cpu_and_peak_rss();
    let relay_metrics = relay
        .workload_metrics()
        .context("relay workload metrics unavailable")?;

    presence.shutdown();
    handshake_admission.shutdown();
    server_task.abort();
    relay.shutdown().await?;

    let latency = LatencySummary::from_samples(&join_latencies);
    let rss_delta_bytes = match (rss_before_bytes, rss_active_bytes) {
        (Some(before), Some(active)) => Some(active as i64 - before as i64),
        _ => None,
    };
    let rss_bytes_per_active_join = rss_delta_bytes
        .filter(|&d| d > 0)
        .map(|d| round2(d as f64 / join_latencies.len() as f64));
    let process_peak_rss_bytes = match (peak_rss_rusage, rss_active_bytes) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };

    Ok(RelayLoadBaselineSnapshot {
        schema_version: BASELINE_SCHEMA_VERSION,
        phase: phase.to_owned(),
        revision,
        toolchain,
        relay_protocol: "unstable-2".to_owned(),
        environment_category: environment_category
            .map(str::to_owned)
            .unwrap_or_else(default_environment_category),
        scope: "loopback-rehearsal".to_owned(),
        recorded_date_utc: utc_date_string(),
        configured_max_connections: DEFAULT_MAX_CONNECTIONS,
        configured_joins_per_account: DEFAULT_JOINS_PER_ACCOUNT,
        active_joins: join_latencies.len(),
        payload_bytes_total,
        byte_throughput_mib_per_sec,
        join_latency_p50_ms: round3(latency.p50.as_secs_f64() * 1000.0),
        join_latency_p95_ms: round3(latency.p95.as_secs_f64() * 1000.0),
        join_latency_p99_ms: round3(latency.p99.as_secs_f64() * 1000.0),
        join_latency_worst_ms: round3(latency.max.as_secs_f64() * 1000.0),
        rss_before_bytes,
        rss_active_bytes,
        rss_delta_bytes,
        rss_bytes_per_active_join,
        process_peak_rss_bytes,
        cpu_user_ms: round2(cpu_u_after.saturating_sub(cpu_u_before).as_secs_f64() * 1000.0),
        cpu_system_ms: round2(cpu_s_after.saturating_sub(cpu_s_before).as_secs_f64() * 1000.0),
        open_fds_peak,
        relay_verifications_succeeded: relay_metrics.verification.succeeded,
        relay_verifications_shed: relay_metrics.verification.shed,
        endpoint_signatures: endpoint_sigs.load(Ordering::Relaxed),
        join_failures,
    })
}

fn seed_for(tag: u8, idx: usize) -> [u8; 32] {
    let mut input = [0u8; 9];
    input[0] = tag;
    input[1..9].copy_from_slice(&(idx as u64).to_le_bytes());
    *blake3::hash(&input).as_bytes()
}

// ---------------------------------------------------------------------------
// Helpers (cross-platform, public-safe)
// ---------------------------------------------------------------------------

fn run_checked(program: &str, args: &[&str], cwd: Option<&Path>) -> Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let status = cmd
        .status()
        .with_context(|| format!("run {program} {args:?}"))?;
    if !status.success() {
        bail!("{program} {args:?} exited with {status}");
    }
    Ok(())
}

/// Runs an iOS build command without inheriting a host macOS `SDKROOT`.
fn run_checked_ios(program: &str, args: &[&str], cwd: Option<&Path>) -> Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(args).env_remove("SDKROOT");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let status = cmd
        .status()
        .with_context(|| format!("run {program} {args:?}"))?;
    if !status.success() {
        bail!("{program} {args:?} exited with {status}");
    }
    Ok(())
}

fn file_len(path: &Path) -> Result<u64> {
    Ok(fs::metadata(path)
        .with_context(|| format!("stat release artifact {}", path.display()))?
        .len())
}

fn read_json<T: for<'de> serde::Deserialize<'de>>(path: &Path) -> Result<T> {
    let raw =
        fs::read_to_string(path).with_context(|| format!("read JSON file {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parse JSON file {}", path.display()))
}

fn write_public_safe_json<T: serde::Serialize>(value: &T, out: Option<&Path>) -> Result<()> {
    let mut rendered = serde_json::to_string_pretty(value)?;
    rendered.push('\n');
    let findings = scan_public_safe_text(&rendered);
    if !findings.is_empty() {
        bail!("refusing to write snapshot containing non-public content: {findings:?}");
    }
    if let Some(path) = out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, &rendered)
            .with_context(|| format!("write baseline snapshot {}", path.display()))?;
    }
    print!("{rendered}");
    Ok(())
}

fn detect_host_triple() -> Result<String> {
    let output = Command::new("rustc")
        .arg("-vV")
        .output()
        .context("run rustc -vV")?;
    if !output.status.success() {
        bail!("rustc -vV failed");
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(host) = line.strip_prefix("host: ") {
            return Ok(host.trim().to_owned());
        }
    }
    bail!("could not parse host triple from rustc -vV")
}

fn git_head_revision() -> Result<String> {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .context("run git rev-parse HEAD")?;
    if !output.status.success() {
        bail!("git rev-parse HEAD failed");
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn read_pinned_toolchain() -> Result<String> {
    let raw = fs::read_to_string("rust-toolchain.toml").context("read rust-toolchain.toml")?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("channel")
            && let Some((_, val)) = rest.split_once('=')
        {
            return Ok(val.trim().trim_matches('"').to_owned());
        }
    }
    bail!("could not parse channel from rust-toolchain.toml")
}

fn target_exe_suffix(target: &str) -> &'static str {
    if target.contains("windows") {
        ".exe"
    } else {
        ""
    }
}

fn default_environment_category() -> String {
    let os = match env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    };
    format!("{os} {}", env::consts::ARCH)
}

fn utc_date_string() -> String {
    let now = OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}",
        now.year(),
        u8::from(now.month()),
        now.day()
    )
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn capture_current_rss() -> Option<u64> {
    let pid = sysinfo::Pid::from_u32(std::process::id());
    let mut system = sysinfo::System::new().ok()?;
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map(sysinfo::Process::memory)
}

#[cfg(unix)]
fn capture_cpu_and_peak_rss() -> (Duration, Duration, Option<u64>) {
    // SAFETY: zero-initialized `libc::rusage` passed to `getrusage(RUSAGE_SELF)`.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return (Duration::ZERO, Duration::ZERO, None);
    }
    let tv_to_dur = |tv: libc::timeval| -> Duration {
        let secs = u64::try_from(tv.tv_sec).unwrap_or(0);
        let micros = u32::try_from(tv.tv_usec).unwrap_or(0);
        Duration::new(secs, micros.saturating_mul(1_000))
    };
    let maxrss_raw = u64::try_from(usage.ru_maxrss).ok();
    #[cfg(target_os = "macos")]
    let peak_bytes = maxrss_raw;
    #[cfg(not(target_os = "macos"))]
    let peak_bytes = maxrss_raw.map(|kib| kib.saturating_mul(1024));
    (
        tv_to_dur(usage.ru_utime),
        tv_to_dur(usage.ru_stime),
        peak_bytes,
    )
}

#[cfg(windows)]
fn capture_cpu_and_peak_rss() -> (Duration, Duration, Option<u64>) {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: valid out pointers to `GetProcessTimes` for the current process.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return (Duration::ZERO, Duration::ZERO, None);
    }
    let ft_to_dur = |ft: FILETIME| -> Duration {
        let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        Duration::from_nanos(ticks.saturating_mul(100))
    };
    (ft_to_dur(user), ft_to_dur(kernel), None)
}

#[cfg(target_os = "linux")]
fn capture_open_fd_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/fd").ok().map(Iterator::count)
}

#[cfg(target_os = "macos")]
fn capture_open_fd_count() -> Option<usize> {
    std::fs::read_dir("/dev/fd").ok().map(Iterator::count)
}

#[cfg(windows)]
fn capture_open_fd_count() -> Option<usize> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count: u32 = 0;
    // SAFETY: valid out pointer for current process handle count.
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    (ok != 0).then_some(count as usize)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn capture_open_fd_count() -> Option<usize> {
    None
}
