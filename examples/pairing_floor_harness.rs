//! Cross-release Pairing floor compatibility, refusal, and trust-preserving
//! healing harness (ADR-0078, Spec #1168, Issue #1169).
//!
//! Exercises REAL compiled `shaman` executables — never faking a protocol floor
//! by mutating headers — in both directions (`old peer -> current server` and
//! `current peer -> old server`) using isolated disposable channels and each
//! binary's own matching local CLI/client:
//!
//! 1. **Compatible floor (`run`)**: enrolment (`shaman-v2-` with PQ mTLS 1.3
//!    `X25519MLKEM768` + RFC 9925 unsigned leaf + Prepare/Commit), unknown
//!    future way-record skipping and unknown-only invite refusal guidance,
//!    remote health probe, live authenticated pairing updates (grant edits via
//!    the server's own local CLI), session & model listing, live session SSE
//!    stream, Approval intervention raised by a deterministic synthetic ACP v1
//!    provider and resolved across the pairing, and follow-up prompt settlement.
//! 2. **Preceding floor refusal & trust-preserving healing (`--preceding-bin`)**:
//!    pairs two preceding-floor binaries, upgrades one side in place on its
//!    existing disposable channel (verifying bidirectional refusal, update
//!    guidance naming the side to update without saying "version" or "floor",
//!    `Peer.behind`, and preserved trust on both sides), then upgrades the
//!    second side in place and verifies healing with original identities and
//!    grants and zero second pairing ceremony.
//! 3. **Reproducible floor builder (`build-floor`)**: checks out the pinned
//!    revision from `crates/shaman-pairing-wire/pairing-floor.json`, verifies
//!    `rust-toolchain.toml` and `Cargo.lock` SHA-256, runs the pinned `--locked`
//!    build command, and verifies `<built> __build-info`.
//!
//! All output is public-safe (zero secrets, invite tokens, bearer tokens, or
//! personal paths in `--json` summaries).

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{BufRead, BufReader},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand, ValueEnum};
use futures_util::StreamExt as _;
use reqwest::StatusCode;
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shaman::wsl_helpers::BuildInfo;
use shaman_pairing::invite_v2::{encode_invite_v2_binary, parse_invite_v2};
use shaman_pairing_wire::{
    FLOOR_MANIFEST_FILE, PairingFloorManifest, PinnedFloorBuild, load_floor_manifest,
    validate_pinned_build_in_slot,
};
use shaman_relay::{
    Admission, Identity as RelayIdentity, RelayConfig, RunningRelay, ScriptedProvider,
};
use tempfile::TempDir;
use uuid::Uuid;

const SYNTHETIC_ACP_ID: &str = "synthetic-acp";
const DEFAULT_TIMEOUT_SECS: u64 = 90;

#[path = "support/phase_3_verification.rs"]
mod phase_3;

#[derive(Debug, Parser)]
#[command(
    name = "pairing_floor_harness",
    about = "Exercise real Pairing floor binaries in both directions and verify refusal/healing"
)]
struct Cli {
    #[command(subcommand)]
    command: HarnessCommand,
}

#[derive(Debug, Subcommand)]
enum HarnessCommand {
    /// Exercise matching release executables with disposable relay shards.
    Phase3 {
        #[arg(long)]
        current_bin: PathBuf,
        #[arg(long)]
        relay_bin: PathBuf,
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..))]
        runs: u32,
        /// Also open enough simultaneous TCP sockets to trip the listener cap.
        #[arg(long)]
        capacity: bool,
    },
    /// Exercise mixed UDP and framed legs, optionally across the phase 3 upgrade.
    Phase4 {
        #[arg(long)]
        current_bin: PathBuf,
        #[arg(long)]
        relay_bin: PathBuf,
        #[arg(long, requires = "previous_relay_bin")]
        previous_bin: Option<PathBuf>,
        #[arg(long, requires = "previous_bin")]
        previous_relay_bin: Option<PathBuf>,
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..))]
        runs: u32,
        #[arg(long)]
        capacity: bool,
    },
    /// Run bidirectional cross-release Pairing compatibility checks (and
    /// optional preceding-floor refusal & trust-preserving healing checks).
    Run {
        /// Path to the pinned floor-release `shaman` executable.
        #[arg(long)]
        old_bin: PathBuf,
        /// Path to the current-build `shaman` executable.
        #[arg(long)]
        current_bin: PathBuf,
        /// Optional path to the preceding-floor `shaman` executable for
        /// bidirectional refusal and trust-preserving healing checks.
        #[arg(long, requires = "preceding_relay_bin")]
        preceding_bin: Option<PathBuf>,
        /// Relay fixture built beside the preceding executable by build-floor.
        #[arg(long, requires = "preceding_bin")]
        preceding_relay_bin: Option<PathBuf>,
        /// Path to `pairing-floor.json` (default: crates/shaman-pairing-wire/pairing-floor.json).
        #[arg(long, default_value = FLOOR_MANIFEST_FILE)]
        manifest: PathBuf,
        /// Per-step timeout in seconds.
        #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECS)]
        timeout_secs: u64,
        /// Print a public-safe JSON summary on stdout.
        #[arg(long)]
        json: bool,
    },
    /// Build a pinned floor binary reproducibly from `pairing-floor.json`,
    /// verifying its git revision, `rust-toolchain.toml`, `Cargo.lock` SHA-256,
    /// and `__build-info`.
    BuildFloor {
        /// Which manifest slot to build (`current` or `preceding`).
        #[arg(long, value_enum, default_value_t = ManifestSlot::Current)]
        slot: ManifestSlot,
        /// Path to `pairing-floor.json`.
        #[arg(long, default_value = FLOOR_MANIFEST_FILE)]
        manifest: PathBuf,
        /// Destination path for the compiled `shaman` executable.
        #[arg(long)]
        out: PathBuf,
        /// Optional Cargo target directory for build artifact caching.
        #[arg(long)]
        target_dir: Option<PathBuf>,
        /// Optional Cargo `--target` triple.
        #[arg(long)]
        target: Option<String>,
        /// Repository root containing the pinned git commit (default: cwd).
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Internal deterministic ACP v1 stdio provider used by both binaries
    /// during cross-release session, prompt, and Approval intervention checks.
    #[command(name = "fake-acp-provider", hide = true)]
    FakeAcpProvider,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum ManifestSlot {
    Current,
    Preceding,
}

#[derive(Clone, Debug, Serialize)]
struct PublicBinarySummary {
    package_version: String,
    protocol_version: u32,
    protocol_floor: u32,
}

impl From<&BuildInfo> for PublicBinarySummary {
    fn from(info: &BuildInfo) -> Self {
        Self {
            package_version: info.version.clone(),
            protocol_version: info.protocol_version,
            protocol_floor: info.protocol_floor,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct DirectionResult {
    direction: String,
    elapsed_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
struct RefusalAndHealResult {
    direction: String,
    elapsed_ms: u64,
    refusal_status: String,
    peer_marked_behind_on_server: Option<bool>,
    pins_preserved: bool,
    relay_logins_preserved: bool,
    grant_preserved_across_upgrade: bool,
    revocation_preserved: bool,
    pair_back_offer_preserved_and_settled: bool,
}

#[derive(Clone, Debug, Serialize)]
struct HarnessReport {
    schema_version: u32,
    old_binary: PublicBinarySummary,
    current_binary: PublicBinarySummary,
    preceding_binary: Option<PublicBinarySummary>,
    compatible_directions: Vec<DirectionResult>,
    refusal_and_heal_directions: Vec<RefusalAndHealResult>,
}

#[derive(Debug, Deserialize)]
struct RuntimeDescriptor {
    base_url: String,
    token: String,
}

/// An isolated disposable Shaman Server channel managed strictly via its own
/// matching local executable (`server start` / `server stop` / `server status`
/// / `serve invite` / `serve peers`). Stops cleanly on drop even when a check
/// fails.
struct DisposableNode {
    bin: PathBuf,
    channel: String,
    _root: TempDir,
    state_dir: PathBuf,
    data_dir: PathBuf,
    config_dir: PathBuf,
    workspace_dir: PathBuf,
    running: bool,
}

impl DisposableNode {
    fn new(role: &str, bin: &Path, serving_port: Option<u16>, with_acp: bool) -> Result<Self> {
        let root = TempDir::new().context("create disposable harness tempdir")?;
        let state_dir = root.path().join("state");
        let data_dir = root.path().join("data");
        let config_dir = root.path().join("config");
        let workspace_dir = root.path().join("workspace");
        for dir in [&state_dir, &data_dir, &config_dir, &workspace_dir] {
            fs::create_dir_all(dir)
                .with_context(|| format!("create disposable dir {}", dir.display()))?;
        }
        let nonce = &Uuid::new_v4().simple().to_string()[..10];
        let channel = format!("floor-{role}-{nonce}");

        let node = Self {
            bin: bin.to_path_buf(),
            channel,
            _root: root,
            state_dir,
            data_dir,
            config_dir,
            workspace_dir,
            running: false,
        };
        node.write_config(serving_port, with_acp)?;
        Ok(node)
    }

    fn write_config(&self, serving_port: Option<u16>, with_acp: bool) -> Result<()> {
        let mut root_obj = serde_json::Map::new();
        if let Some(port) = serving_port {
            root_obj.insert(
                "serving".to_owned(),
                json!({
                    "enabled": true,
                    "listener": true,
                    "bindAddress": "0.0.0.0",
                    "port": port,
                }),
            );
        }
        if with_acp {
            let harness_exe =
                env::current_exe().context("resolve pairing_floor_harness executable path")?;
            let mut provider_map = serde_json::Map::new();
            provider_map.insert(
                SYNTHETIC_ACP_ID.to_owned(),
                json!({
                    "enabled": true,
                    "displayName": "Synthetic ACP",
                    "permissions": "ask",
                    "acp": {
                        "command": harness_exe.to_string_lossy(),
                        "args": ["fake-acp-provider"]
                    }
                }),
            );
            root_obj.insert("provider".to_owned(), Value::Object(provider_map));
        }
        let cfg_path = self.config_dir.join("shaman.jsonc");
        fs::write(&cfg_path, serde_json::to_string_pretty(&root_obj)?)
            .with_context(|| format!("write {}", cfg_path.display()))?;
        Ok(())
    }

    fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.env("SHAMAN_STATE_DIR", &self.state_dir)
            .env("SHAMAN_DATA_DIR", &self.data_dir)
            .env("SHAMAN_CONFIG_DIR", &self.config_dir)
            .env("SHAMAN_CHANNEL", &self.channel)
            .env("SHAMAN_IDENTITY_STORE", "file")
            // Strip Cargo env so release binaries exercise their own release rules cleanly.
            .env_remove("CARGO_MANIFEST_DIR")
            .env_remove("CARGO_PKG_NAME");
        cmd
    }

    fn start(&mut self, timeout: Duration) -> Result<RuntimeDescriptor> {
        let output = self
            .base_command()
            .args([
                "server",
                "start",
                "--identity",
                "software",
                "--startup-timeout-ms",
                &timeout.as_millis().to_string(),
            ])
            .output()
            .with_context(|| format!("invoke {} server start", self.bin.display()))?;
        if !output.status.success() {
            bail!(
                "{} server start failed ({}): stdout={} stderr={}",
                self.bin.display(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        self.running = true;

        // Verify matching local client `server status` agrees it is ready.
        let status_out = self
            .base_command()
            .args(["server", "status"])
            .output()
            .with_context(|| format!("invoke {} server status", self.bin.display()))?;
        if !status_out.status.success() {
            bail!(
                "{} server status failed ({}): stderr={}",
                self.bin.display(),
                status_out.status,
                String::from_utf8_lossy(&status_out.stderr)
            );
        }

        let runtime_path = self.state_dir.join(&self.channel).join("runtime.json");
        let raw = fs::read_to_string(&runtime_path)
            .with_context(|| format!("read {}", runtime_path.display()))?;
        let descriptor: RuntimeDescriptor = serde_json::from_str(&raw)
            .with_context(|| format!("parse {}", runtime_path.display()))?;
        Ok(descriptor)
    }

    fn stop(&mut self) -> Result<()> {
        if !self.running {
            return Ok(());
        }
        self.running = false;
        let output = self
            .base_command()
            .args(["server", "stop", "--stop-timeout-ms", "15000"])
            .output()
            .with_context(|| format!("invoke {} server stop", self.bin.display()))?;
        if !output.status.success() {
            bail!(
                "{} server stop failed ({}): stderr={}",
                self.bin.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    /// Replaces the executable in place on the SAME disposable channel, keeping
    /// identity keys, `peers.json`, `remotes.json`, and grants intact.
    fn upgrade_in_place(&mut self, new_bin: &Path, timeout: Duration) -> Result<RuntimeDescriptor> {
        self.stop()?;
        self.bin = new_bin.to_path_buf();
        self.start(timeout)
    }

    fn cli_json(&self, args: &[&str]) -> Result<Value> {
        let output = self
            .base_command()
            .args(args)
            .output()
            .with_context(|| format!("invoke {} {:?}", self.bin.display(), args))?;
        if !output.status.success() {
            bail!(
                "{} {:?} failed ({}): stdout={} stderr={}",
                self.bin.display(),
                args,
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        serde_json::from_slice(&output.stdout).with_context(|| {
            format!(
                "parse JSON output from {} {:?}: {}",
                self.bin.display(),
                args,
                String::from_utf8_lossy(&output.stdout)
            )
        })
    }
}

impl Drop for DisposableNode {
    fn drop(&mut self) {
        if self.running {
            let _ = self
                .base_command()
                .args(["server", "stop", "--stop-timeout-ms", "5000"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            self.running = false;
        }
    }
}

/// Thin loopback HTTP client scoped to one Server's `runtime.json`.
struct LoopbackApi {
    http: reqwest::Client,
    base_url: String,
    token: String,
}

impl LoopbackApi {
    fn new(desc: RuntimeDescriptor) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .context("build no-proxy loopback HTTP client")?;
        Ok(Self {
            http,
            base_url: desc.base_url.trim_end_matches('/').to_owned(),
            token: desc.token,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    async fn mark_onboarded(&self) -> Result<()> {
        let resp = self
            .http
            .put(self.url("/v1/onboarded"))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("PUT /v1/onboarded")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("PUT /v1/onboarded failed ({status}): {body}");
        }
        Ok(())
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T> {
        let resp = self
            .http
            .get(self.url(path))
            .bearer_auth(&self.token)
            .send()
            .await
            .with_context(|| format!("GET {path}"))?;
        let status = resp.status();
        let bytes = resp.bytes().await.context("read GET response body")?;
        if !status.is_success() {
            bail!(
                "GET {path} failed ({status}): {}",
                String::from_utf8_lossy(&bytes)
            );
        }
        serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "decode GET {path} JSON: {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    }

    async fn post_json<B: Serialize, T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let resp = self
            .http
            .post(self.url(path))
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .with_context(|| format!("POST {path}"))?;
        let status = resp.status();
        let bytes = resp.bytes().await.context("read POST response body")?;
        if !status.is_success() {
            bail!(
                "POST {path} failed ({status}): {}",
                String::from_utf8_lossy(&bytes)
            );
        }
        serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "decode POST {path} JSON: {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    }

    async fn post_json_raw<B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<(StatusCode, Value)> {
        let resp = self
            .http
            .post(self.url(path))
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .with_context(|| format!("POST {path}"))?;
        let status = resp.status();
        let bytes = resp.bytes().await.context("read POST response body")?;
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Ok((status, value))
    }

    async fn post_empty_expect_ok(&self, path: &str, body: Option<&Value>) -> Result<()> {
        let mut req = self.http.post(self.url(path)).bearer_auth(&self.token);
        if let Some(body) = body {
            req = req.json(body);
        }
        let resp = req.send().await.with_context(|| format!("POST {path}"))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("POST {path} failed ({status}): {text}");
        }
        Ok(())
    }

    async fn put_json<B: Serialize, T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let resp = self
            .http
            .put(self.url(path))
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .with_context(|| format!("PUT {path}"))?;
        let status = resp.status();
        let bytes = resp.bytes().await.context("read PUT response body")?;
        if !status.is_success() {
            bail!(
                "PUT {path} failed ({status}): {}",
                String::from_utf8_lossy(&bytes)
            );
        }
        serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "decode PUT {path} JSON: {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    }

    async fn delete_expect_ok(&self, path: &str) -> Result<()> {
        let resp = self
            .http
            .delete(self.url(path))
            .bearer_auth(&self.token)
            .send()
            .await
            .with_context(|| format!("DELETE {path}"))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("DELETE {path} failed ({status}): {text}");
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        HarnessCommand::Phase3 {
            current_bin,
            relay_bin,
            runs,
            capacity,
        } => phase_3::run(&current_bin, &relay_bin, runs, capacity, false, None).await,
        HarnessCommand::Phase4 {
            current_bin,
            relay_bin,
            previous_bin,
            previous_relay_bin,
            runs,
            capacity,
        } => {
            phase_3::run(
                &current_bin,
                &relay_bin,
                runs,
                capacity,
                true,
                previous_bin.as_deref().zip(previous_relay_bin.as_deref()),
            )
            .await
        }
        HarnessCommand::FakeAcpProvider => run_fake_acp_provider(),
        HarnessCommand::BuildFloor {
            slot,
            manifest,
            out,
            target_dir,
            target,
            repo,
        } => run_build_floor(
            slot,
            &manifest,
            &out,
            target_dir.as_deref(),
            target.as_deref(),
            repo.as_deref(),
        ),
        HarnessCommand::Run {
            old_bin,
            current_bin,
            preceding_bin,
            preceding_relay_bin,
            manifest,
            timeout_secs,
            json: emit_json,
        } => {
            let report = run_harness(
                &old_bin,
                &current_bin,
                preceding_bin.as_deref(),
                preceding_relay_bin.as_deref(),
                &manifest,
                Duration::from_secs(timeout_secs),
            )
            .await?;
            if emit_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_human_report(&report);
            }
            Ok(())
        }
    }
}

fn read_build_info(bin: &Path) -> Result<BuildInfo> {
    if !bin.is_file() {
        bail!("binary does not exist: {}", bin.display());
    }
    let output = Command::new(bin)
        .arg("__build-info")
        .output()
        .with_context(|| format!("invoke {} __build-info", bin.display()))?;
    if !output.status.success() {
        bail!(
            "{} __build-info failed ({}): stderr={}",
            bin.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "decode {} __build-info JSON: {}",
            bin.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

async fn run_harness(
    old_bin: &Path,
    current_bin: &Path,
    preceding_bin: Option<&Path>,
    preceding_relay_bin: Option<&Path>,
    manifest_path: &Path,
    timeout: Duration,
) -> Result<HarnessReport> {
    let manifest = load_floor_manifest(manifest_path).map_err(|e| anyhow!("{e}"))?;
    let old_info = read_build_info(old_bin)?;
    let current_info = read_build_info(current_bin)?;

    // Never fake a floor: confirm the real binaries match the pinned manifest
    // (package version, protocol version, and protocol floor) and are mutually
    // compatible.
    verify_binary_matches_manifest("old", &old_info, &manifest.current_floor, manifest_path)?;
    if old_info.protocol_version < current_info.protocol_floor
        || current_info.protocol_version < old_info.protocol_floor
    {
        bail!(
            "old binary ({}/floor {}) and current binary ({}/floor {}) are not mutually compatible",
            old_info.protocol_version,
            old_info.protocol_floor,
            current_info.protocol_version,
            current_info.protocol_floor,
        );
    }

    let mut compatible_directions = Vec::new();
    compatible_directions.push(
        exercise_compatible_direction(
            "old-peer -> current-server",
            old_bin,
            current_bin,
            &current_info,
            timeout,
        )
        .await
        .context("direction old-peer -> current-server")?,
    );
    compatible_directions.push(
        exercise_compatible_direction(
            "current-peer -> old-server",
            current_bin,
            old_bin,
            &old_info,
            timeout,
        )
        .await
        .context("direction current-peer -> old-server")?,
    );

    let mut preceding_summary = None;
    let mut refusal_and_heal_directions = Vec::new();
    if let Some(prec_path) = preceding_bin {
        let relay_bin = preceding_relay_bin
            .context("pass --preceding-relay-bin from build-floor --slot preceding")?;
        let prec_info = read_build_info(prec_path)?;
        if let Some(pinned_prec) = &manifest.preceding_floor {
            verify_binary_matches_manifest("preceding", &prec_info, pinned_prec, manifest_path)?;
        }
        if prec_info.protocol_version >= current_info.protocol_floor {
            bail!(
                "preceding binary protocol {} is not strictly below current floor {}; cannot test refusal",
                prec_info.protocol_version,
                current_info.protocol_floor
            );
        }
        preceding_summary = Some(PublicBinarySummary::from(&prec_info));
        refusal_and_heal_directions.push(
            exercise_refusal_and_heal(
                "preceding-peer -> current-server",
                prec_path,
                relay_bin,
                current_bin,
                UpgradeFirst::Server,
                timeout,
            )
            .await
            .context("refusal-and-heal preceding-peer -> current-server")?,
        );
        refusal_and_heal_directions.push(
            exercise_refusal_and_heal(
                "current-peer -> preceding-server",
                prec_path,
                relay_bin,
                current_bin,
                UpgradeFirst::Peer,
                timeout,
            )
            .await
            .context("refusal-and-heal current-peer -> preceding-server")?,
        );
    }

    Ok(HarnessReport {
        schema_version: 1,
        old_binary: PublicBinarySummary::from(&old_info),
        current_binary: PublicBinarySummary::from(&current_info),
        preceding_binary: preceding_summary,
        compatible_directions,
        refusal_and_heal_directions,
    })
}

fn verify_binary_matches_manifest(
    role: &str,
    info: &BuildInfo,
    pinned: &PinnedFloorBuild,
    manifest_path: &Path,
) -> Result<()> {
    if info.version != pinned.package_version
        || info.protocol_version != pinned.protocol_version
        || info.protocol_floor != pinned.protocol_floor
    {
        bail!(
            "{role} binary (v{}, protocol {}/floor {}) does not match pinned manifest entry (v{}, protocol {}/floor {}) in {}",
            info.version,
            info.protocol_version,
            info.protocol_floor,
            pinned.package_version,
            pinned.protocol_version,
            pinned.protocol_floor,
            manifest_path.display()
        );
    }
    Ok(())
}

async fn exercise_compatible_direction(
    label: &str,
    peer_bin: &Path,
    server_bin: &Path,
    server_info: &BuildInfo,
    timeout: Duration,
) -> Result<DirectionResult> {
    let started = Instant::now();
    let serving_port = pick_free_tcp_port()?;

    let mut server_node = DisposableNode::new("srv", server_bin, Some(serving_port), true)?;
    let mut peer_node = DisposableNode::new("peer", peer_bin, None, false)?;

    let server_api = LoopbackApi::new(server_node.start(timeout)?)?;
    let peer_api = LoopbackApi::new(peer_node.start(timeout)?)?;
    server_api.mark_onboarded().await?;
    peer_api.mark_onboarded().await?;

    // 1. Issue a real `shaman-v2-` Invite through the serving server's own
    //    matching local CLI (`shaman serve invite --no-relays --json`).
    let issued_json = server_node
        .cli_json(&["serve", "invite", "--no-relays", "--json"])
        .context("issue real v2 invite via server CLI")?;
    let issued_invite = issued_json
        .get("invite")
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("shaman-v2-"))
        .ok_or_else(|| {
            anyhow!("server CLI `serve invite --json` did not emit a shaman-v2- invite")
        })?;

    // 2. Verify unknown way-record tolerance on the real peer binary:
    //    - Appending an unknown future way record (type 99) previews cleanly and
    //      still enrols over the known direct way.
    //    - An invite containing ONLY unknown way records is refused with
    //      update guidance naming the side to update and never "version"/"floor".
    let invite_with_unknown_way = append_unknown_way_record(issued_invite)?;
    let (preview_status, _preview_val) = peer_api
        .post_json_raw(
            "/v1/pairing/invites/preview",
            &json!({ "invite": invite_with_unknown_way }),
        )
        .await
        .context("preview invite with appended unknown way record")?;
    if !preview_status.is_success() {
        bail!("peer failed to preview v2 invite with unknown future way record ({preview_status})");
    }

    let unknown_only_invite = build_unknown_way_only_invite()?;
    let (refuse_status, refuse_val) = peer_api
        .post_json_raw(
            "/v1/pairing/invites/preview",
            &json!({ "invite": unknown_only_invite }),
        )
        .await
        .context("preview unknown-only invite")?;
    if refuse_status.is_success() {
        bail!("peer unexpectedly accepted an invite containing only unknown way types");
    }
    let refuse_msg = extract_error_message(&refuse_val, "unknown-only invite preview")?;
    assert_update_guidance_without_jargon(refuse_msg, None, "unknown-only invite preview")?;

    // 3. Enrolment: redeem the real invite (carrying the appended unknown way
    //    record) on the peer -> full PQ mTLS 1.3 Prepare + Commit.
    let remote_name = "floor-target";
    let redeemed: Value = peer_api
        .post_json(
            "/v1/pairing/remotes",
            &json!({
                "invite": invite_with_unknown_way,
                "name": remote_name,
                "ways": [],
                "pair_back": false,
            }),
        )
        .await
        .context("redeem invite across real binaries")?;
    let redeemed_status = redeemed
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("<missing>");
    if redeemed_status != "available" {
        bail!("expected redeemed remote status `available`, got `{redeemed_status}`");
    }

    // Confirm server's matching local CLI (`serve peers --json`) sees the peer.
    let peers_list = read_cli_peers(&server_node)?;
    if peers_list.len() != 1 {
        bail!(
            "expected 1 enrolled peer on server, got {}",
            peers_list.len()
        );
    }
    let peer_fingerprint = peers_list[0].fingerprint.clone();

    // 4. Health probe across the pairing.
    let health: Value = peer_api
        .post_json(
            &format!("/v1/pairing/remotes/{remote_name}/health"),
            &json!({}),
        )
        .await
        .context("probe remote health")?;
    let health_status = health
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("<missing>");
    if health_status != "available" {
        bail!("expected healthy `available` remote, got `{health_status}`");
    }
    let health_protocol = health
        .get("protocol_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    if health_protocol != Some(server_info.protocol_version) {
        bail!(
            "health protocol_version {:?} did not match server binary {}",
            health_protocol,
            server_info.protocol_version
        );
    }

    // 5. Live authenticated pairing updates: keep the Remote in view via its
    //    catalog SSE stream (`GET /v1/remotes/{name}/v1/session-events`), which
    //    holds Redeemer interest so the live updates stream
    //    (`GET /v1/pairing/offered-relays` at floor 147, `/v1/pairing/updates`
    //    after cutover) stays open, then update the peer's grant via the
    //    server's own matching CLI (`serve peers update`) and verify the peer
    //    receives both transitions live.
    let catalog_sse = peer_api
        .http
        .get(peer_api.url(&format!("/v1/remotes/{remote_name}/v1/session-events")))
        .bearer_auth(&peer_api.token)
        .send()
        .await
        .context("open remote catalog SSE stream to keep updates stream active")?;
    if !catalog_sse.status().is_success() {
        bail!(
            "open remote catalog SSE stream failed ({})",
            catalog_sse.status()
        );
    }

    let _ = server_node.cli_json(&[
        "serve",
        "peers",
        "update",
        &peer_fingerprint,
        "--preset",
        "full",
        "--json",
    ])?;
    wait_for_remote_capability(&peer_api, remote_name, "agents:remote", true, timeout)
        .await
        .context("wait for live pairing update adding agents:remote")?;

    let _ = server_node.cli_json(&[
        "serve",
        "peers",
        "update",
        &peer_fingerprint,
        "--preset",
        "operate",
        "--json",
    ])?;
    wait_for_remote_capability(&peer_api, remote_name, "agents:remote", false, timeout)
        .await
        .context("wait for live pairing update returning to operate preset")?;
    drop(catalog_sse);

    // 6. Listing: sessions and models (refreshing to load synthetic-acp).
    let _initial_listing: Value = peer_api
        .get_json(&format!("/v1/remotes/{remote_name}/v1/sessions"))
        .await
        .context("list remote sessions")?;

    let catalog: Value = peer_api
        .post_json(
            &format!("/v1/remotes/{remote_name}/v1/models/refresh"),
            &json!({}),
        )
        .await
        .context("refresh remote model catalog")?;
    let has_synthetic = catalog
        .get("providers")
        .and_then(Value::as_array)
        .is_some_and(|providers| {
            providers
                .iter()
                .any(|p| p.get("provider").and_then(Value::as_str) == Some(SYNTHETIC_ACP_ID))
        });
    if !has_synthetic {
        bail!("synthetic-acp provider missing from remote model catalog");
    }

    // 7. Live session + approval intervention + follow-up prompt over pairing:
    //    Omit optional CreateSessionRequest fields (`session_id`,
    //    `approval_posture`, `linked_issues`, `linked_pull_requests`) to verify
    //    omitted-field tolerance end-to-end.
    let create_body = json!({
        "agent_selection": {
            "provider": SYNTHETIC_ACP_ID,
            "model": "default",
            "options": [],
        },
        "execution_directory": {
            "path": server_node.workspace_dir,
        },
        "prompt": {
            "id": Uuid::new_v4().to_string(),
            "text": "require-approval: run synthetic check",
            "skill_invocations": [],
            "attachments": [],
        },
    });
    let created: Value = peer_api
        .post_json(
            &format!("/v1/remotes/{remote_name}/v1/sessions"),
            &create_body,
        )
        .await
        .context("create remote session on synthetic-acp")?;
    let session_id = created
        .get("session")
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("created session snapshot missing `session.id`"))?
        .to_owned();

    // Confirm listing now contains the created session.
    let after_listing: Value = peer_api
        .get_json(&format!("/v1/remotes/{remote_name}/v1/sessions"))
        .await
        .context("list remote sessions after creation")?;
    let listed = after_listing.as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item.get("summary")
                .and_then(|s| s.get("id"))
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                == Some(session_id.as_str())
        })
    });
    if !listed {
        bail!("newly created remote session {session_id} not found in remote listing");
    }

    // Open live SSE stream across the pairing and drive approval intervention +
    // Turn 1 settlement + follow-up prompt + Turn 2 settlement.
    let events_url = peer_api.url(&format!(
        "/v1/remotes/{remote_name}/v1/sessions/{session_id}/events"
    ));
    let sse_resp = peer_api
        .http
        .get(&events_url)
        .bearer_auth(&peer_api.token)
        .send()
        .await
        .context("open remote session SSE stream")?;
    if !sse_resp.status().is_success() {
        bail!(
            "open remote session SSE stream failed ({})",
            sse_resp.status()
        );
    }

    let mut sse = SseReader::new(sse_resp);
    let mut live_state = LiveSessionState::default();
    let deadline = tokio::time::Instant::now() + timeout;

    // Wait for pending approval intervention on the live stream.
    let approval_id = loop {
        if let Some(id) = live_state.first_pending_approval() {
            break id;
        }
        let event = tokio::time::timeout_at(deadline, sse.next_event())
            .await
            .context("timed out waiting for pending approval on live SSE stream")??
            .ok_or_else(|| anyhow!("SSE stream closed before approval arrived"))?;
        live_state.apply_sse_event(event)?;
    };

    // Resolve the approval intervention across the pairing.
    peer_api
        .post_empty_expect_ok(
            &format!(
                "/v1/remotes/{remote_name}/v1/sessions/{session_id}/approvals/{approval_id}/decision"
            ),
            Some(&json!("accept")),
        )
        .await
        .context("submit approval decision across pairing")?;

    // Wait for Turn 1 to complete with expected synthetic assistant message.
    loop {
        if live_state.has_no_pending_approvals()
            && live_state.completed_turns() >= 1
            && live_state.any_message_contains("Approved and completed.")
        {
            break;
        }
        let event = tokio::time::timeout_at(deadline, sse.next_event())
            .await
            .context("timed out waiting for Turn 1 settlement after approval")??
            .ok_or_else(|| anyhow!("SSE stream closed before Turn 1 settled"))?;
        live_state.apply_sse_event(event)?;
    }

    // Send a follow-up prompt across the pairing and wait for Turn 2 settlement.
    let follow_up_text = "follow-up synthetic prompt";
    let _: Value = peer_api
        .post_json(
            &format!("/v1/remotes/{remote_name}/v1/sessions/{session_id}/prompts"),
            &json!({
                "prompt": {
                    "id": Uuid::new_v4().to_string(),
                    "text": follow_up_text,
                    "skill_invocations": [],
                    "attachments": [],
                },
                "delivery": "queue",
            }),
        )
        .await
        .context("admit follow-up prompt across pairing")?;

    let expected_reply = format!("Synthetic reply: {follow_up_text}");
    loop {
        if live_state.completed_turns() >= 2 && live_state.any_message_contains(&expected_reply) {
            break;
        }
        let event = tokio::time::timeout_at(deadline, sse.next_event())
            .await
            .context("timed out waiting for follow-up Turn 2 settlement")??
            .ok_or_else(|| anyhow!("SSE stream closed before Turn 2 settled"))?;
        live_state.apply_sse_event(event)?;
    }

    // Cleanly stop both servers through their own matching local binaries.
    drop(sse);
    peer_node.stop()?;
    server_node.stop()?;

    Ok(DirectionResult {
        direction: label.to_owned(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[derive(Clone, Copy)]
enum UpgradeFirst {
    Server,
    Peer,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct CliPeerRecord {
    fingerprint: String,
    behind: bool,
    capabilities: BTreeSet<String>,
    posture_ceiling: String,
}

fn read_cli_peers(server_node: &DisposableNode) -> Result<Vec<CliPeerRecord>> {
    let peers_json = server_node.cli_json(&["serve", "peers", "--json"])?;
    let peers_arr = peers_json
        .get("peers")
        .and_then(Value::as_array)
        .or_else(|| peers_json.as_array())
        .ok_or_else(|| anyhow!("expected `peers` JSON array from `serve peers --json`"))?;
    let mut records = Vec::with_capacity(peers_arr.len());
    for entry in peers_arr {
        let fingerprint = entry
            .get("fingerprint")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("peer entry missing `fingerprint`"))?
            .to_owned();
        let behind = entry
            .get("behind")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let capabilities = entry
            .get("capabilities")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("peer entry missing `capabilities`"))?
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect();
        let posture_ceiling = entry
            .get("posture_ceiling")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("peer entry missing `posture_ceiling`"))?
            .to_owned();
        records.push(CliPeerRecord {
            fingerprint,
            behind,
            capabilities,
            posture_ceiling,
        });
    }
    Ok(records)
}

async fn exercise_refusal_and_heal(
    label: &str,
    preceding_bin: &Path,
    preceding_relay: &Path,
    current_bin: &Path,
    upgrade_first: UpgradeFirst,
    timeout: Duration,
) -> Result<RefusalAndHealResult> {
    let started = Instant::now();
    let serving_port = pick_free_tcp_port()?;
    let peer_serving_port = pick_free_tcp_port()?;

    let relay_dir = TempDir::new().context("create tempdir for local relay")?;

    // 1. Pair two preceding-floor binaries on fresh disposable channels with:
    //    - an explicit non-default grant (`operate` + `contained`),
    //    - standing relay logins on both sides,
    //    - a standing pair-back offer (`pair_back: true`) held on server & made on peer, and
    //    - a second revoked peer (tombstone persisted on disk in `revoked-peers.json`).
    let mut server_node =
        DisposableNode::new("prec-srv", preceding_bin, Some(serving_port), false)?;
    let mut peer_node =
        DisposableNode::new("prec-peer", preceding_bin, Some(peer_serving_port), false)?;
    let mut revoked_peer_node = DisposableNode::new("prec-revoked", preceding_bin, None, false)?;

    let server_api = LoopbackApi::new(server_node.start(timeout)?)?;
    let peer_api = LoopbackApi::new(peer_node.start(timeout)?)?;
    let revoked_peer_api = LoopbackApi::new(revoked_peer_node.start(timeout)?)?;
    server_api.mark_onboarded().await?;
    peer_api.mark_onboarded().await?;
    revoked_peer_api.mark_onboarded().await?;

    let (relay, relay_addr) = tokio::time::timeout(
        timeout,
        upgrade_relay(
            preceding_relay,
            relay_dir.path(),
            [&server_api, &peer_api],
            timeout,
        ),
    )
    .await
    .context("relay cutover timed out")??;

    let issued_json = server_node
        .cli_json(&[
            "serve",
            "invite",
            "--no-relays",
            "--preset",
            "operate",
            "--posture-ceiling",
            "contained",
            "--json",
        ])
        .context("issue custom-grant invite via preceding server CLI")?;
    let issued_invite = issued_json
        .get("invite")
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("shaman-v2-"))
        .ok_or_else(|| {
            anyhow!("preceding `serve invite --json` did not emit a shaman-v2- invite")
        })?;

    let remote_name = "cutover-target";
    let initial_remote: Value = peer_api
        .post_json(
            "/v1/pairing/remotes",
            &json!({
                "invite": issued_invite,
                "name": remote_name,
                "ways": [],
                "pair_back": true,
            }),
        )
        .await?;
    let original_server_pin = initial_remote
        .get("fingerprint")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("redeemed remote missing `fingerprint`"))?
        .to_owned();

    let initial_peers = read_cli_peers(&server_node)?;
    let original_peer = initial_peers
        .first()
        .ok_or_else(|| anyhow!("missing enrolled peer before cutover"))?
        .clone();
    if original_peer.posture_ceiling != "contained" {
        bail!(
            "expected initial peer posture_ceiling `contained`, got `{}`",
            original_peer.posture_ceiling
        );
    }

    // Confirm standing pair-back offer is recorded on BOTH sides before cutover.
    let offer_id = wait_for_offer_held(&server_api, &original_peer.fingerprint, timeout)
        .await
        .context("wait for standing pair-back offer on server before cutover")?;
    assert_offer_made(&peer_api, &offer_id, "before cutover").await?;

    // Enroll a second peer, stop it cleanly so it cannot consume the tombstone
    // pre-cutover, then revoke it on the server so its tombstone persists across
    // the floor upgrade.
    let revoked_invite_json = server_node
        .cli_json(&["serve", "invite", "--no-relays", "--json"])
        .context("issue invite for soon-to-be-revoked peer")?;
    let revoked_invite = revoked_invite_json
        .get("invite")
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("shaman-v2-"))
        .ok_or_else(|| anyhow!("revoked peer invite missing shaman-v2- prefix"))?;
    let revoked_remote_name = "revoked-target";
    let _: Value = revoked_peer_api
        .post_json(
            "/v1/pairing/remotes",
            &json!({
                "invite": revoked_invite,
                "name": revoked_remote_name,
                "ways": [],
                "pair_back": false,
            }),
        )
        .await
        .context("enroll soon-to-be-revoked peer")?;
    let peers_with_two = read_cli_peers(&server_node)?;
    let revoked_peer_fp = peers_with_two
        .iter()
        .find(|p| p.fingerprint != original_peer.fingerprint)
        .ok_or_else(|| anyhow!("expected second enrolled peer before revocation"))?
        .fingerprint
        .clone();
    revoked_peer_node.stop()?;
    server_api
        .delete_expect_ok(&format!("/v1/pairing/peers/{revoked_peer_fp}"))
        .await
        .context("revoke second peer before cutover")?;
    assert_revocation_tombstone_present(&server_node, &revoked_peer_fp, "before cutover")?;

    // 2. Upgrade ONE side in place on its same disposable channel.
    let (server_api, peer_api, expected_status, expected_side) = match upgrade_first {
        UpgradeFirst::Server => {
            let new_srv = LoopbackApi::new(server_node.upgrade_in_place(current_bin, timeout)?)?;
            (new_srv, peer_api, "ahead", "here")
        }
        UpgradeFirst::Peer => {
            let new_peer = LoopbackApi::new(peer_node.upgrade_in_place(current_bin, timeout)?)?;
            (server_api, new_peer, "behind", "there")
        }
    };

    // Verify refusal status and update guidance free of "version"/"floor".
    let refused_health: Value = peer_api
        .post_json(
            &format!("/v1/pairing/remotes/{remote_name}/health"),
            &json!({}),
        )
        .await?;
    let actual_refusal_status = refused_health
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("<missing>");
    if actual_refusal_status != expected_status {
        bail!(
            "expected refusal status `{expected_status}` after one-sided cutover, got `{actual_refusal_status}`"
        );
    }

    let (proxy_status, proxy_val) = peer_api
        .post_json_raw(
            &format!("/v1/remotes/{remote_name}/v1/models/refresh"),
            &json!({}),
        )
        .await?;
    if proxy_status.is_success() {
        bail!("expected proxied call across incompatible floor to be refused");
    }
    let refusal_msg = extract_error_message(&proxy_val, "incompatible floor refusal")?;
    assert_update_guidance_without_jargon(
        refusal_msg,
        Some(expected_side),
        "incompatible floor refusal",
    )?;

    // Confirm ALL FIVE items survived refusal on both sides:
    // (1) pins (identities)
    let remotes_after_refusal: Value = peer_api.get_json("/v1/pairing/remotes").await?;
    let peer_kept_server_pin = remotes_after_refusal.as_array().is_some_and(|remotes| {
        remotes.iter().any(|r| {
            r.get("name").and_then(Value::as_str) == Some(remote_name)
                && r.get("fingerprint").and_then(Value::as_str)
                    == Some(original_server_pin.as_str())
        })
    });
    if !peer_kept_server_pin {
        bail!("peer lost remote pairing or server pin during floor refusal");
    }

    // (2) relay logins
    // The old endpoint retains its account but cannot authenticate the
    // upgraded relay wire. Both must authenticate again after healing.
    let (upgraded, preceding) = match upgrade_first {
        UpgradeFirst::Server => (&server_api, &peer_api),
        UpgradeFirst::Peer => (&peer_api, &server_api),
    };
    assert_relay_state(upgraded, &relay_addr, "logged_in", "during refusal").await?;
    // It tries a relay that went away once more, after its backoff, before it
    // calls it unreachable.
    wait_for_relay_state(
        preceding,
        &relay_addr,
        "unreachable",
        "during refusal",
        timeout,
    )
    .await?;

    // (3) grants & (4) revocations (revoked peer not resurrected; tombstone intact)
    let peers_after_refusal = read_cli_peers(&server_node)?;
    if peers_after_refusal
        .iter()
        .any(|p| p.fingerprint == revoked_peer_fp)
    {
        bail!("revoked peer was unexpectedly resurrected during floor refusal");
    }
    assert_revocation_tombstone_present(&server_node, &revoked_peer_fp, "during refusal")?;
    let peer_record = peers_after_refusal
        .iter()
        .find(|p| p.fingerprint == original_peer.fingerprint)
        .ok_or_else(|| anyhow!("server lost peer pairing during floor refusal"))?;
    if peer_record.capabilities != original_peer.capabilities
        || peer_record.posture_ceiling != original_peer.posture_ceiling
    {
        bail!(
            "server mutated peer grant during floor refusal: expected ({:?}, {}), got ({:?}, {})",
            original_peer.capabilities,
            original_peer.posture_ceiling,
            peer_record.capabilities,
            peer_record.posture_ceiling
        );
    }
    let peer_marked_behind =
        matches!(upgrade_first, UpgradeFirst::Server).then_some(peer_record.behind);
    if peer_marked_behind == Some(false) {
        bail!("upgraded server did not mark preceding peer as behind");
    }

    // (5) standing pair-back offer
    assert_offer_held(&server_api, &offer_id, "during refusal").await?;
    assert_offer_made(&peer_api, &offer_id, "during refusal").await?;

    // 3. Upgrade the OTHER side in place (trust-preserving healing, NO second ceremony).
    let (server_api, peer_api) = match upgrade_first {
        UpgradeFirst::Server => {
            let new_peer = LoopbackApi::new(peer_node.upgrade_in_place(current_bin, timeout)?)?;
            (server_api, new_peer)
        }
        UpgradeFirst::Peer => {
            let new_srv = LoopbackApi::new(server_node.upgrade_in_place(current_bin, timeout)?)?;
            (new_srv, peer_api)
        }
    };

    let healed_health: Value = peer_api
        .post_json(
            &format!("/v1/pairing/remotes/{remote_name}/health"),
            &json!({}),
        )
        .await?;
    let healed_status = healed_health
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("<missing>");
    if healed_status != "available" {
        bail!("expected trust-preserving heal to `available`, got `{healed_status}`");
    }

    // Verify ALL FIVE items after healing:
    // (1) pins & (3) grants
    let remotes_healed: Value = peer_api.get_json("/v1/pairing/remotes").await?;
    let peer_healed_ok = remotes_healed.as_array().is_some_and(|remotes| {
        remotes.iter().any(|r| {
            r.get("name").and_then(Value::as_str) == Some(remote_name)
                && r.get("fingerprint").and_then(Value::as_str)
                    == Some(original_server_pin.as_str())
                && r.get("posture_ceiling").and_then(Value::as_str) == Some("contained")
        })
    });
    let peers_healed = read_cli_peers(&server_node)?;
    if peers_healed
        .iter()
        .any(|p| p.fingerprint == revoked_peer_fp)
    {
        bail!("revoked peer was unexpectedly resurrected after healing");
    }
    let server_healed_peer = peers_healed
        .iter()
        .find(|p| p.fingerprint == original_peer.fingerprint)
        .ok_or_else(|| anyhow!("server lost peer record after healing"))?;
    let grant_preserved = server_healed_peer.capabilities == original_peer.capabilities
        && server_healed_peer.posture_ceiling == original_peer.posture_ceiling;
    if !peer_healed_ok || server_healed_peer.behind || !grant_preserved {
        bail!(
            "trust, grant, or behind-clearing failed after upgrading both sides (peer_ok={peer_healed_ok}, behind={}, grant_preserved={grant_preserved})",
            server_healed_peer.behind
        );
    }

    // (2) relay logins survive healing and remain usable against the relay
    assert_relay_state(&server_api, &relay_addr, "logged_in", "server after heal").await?;
    assert_relay_state(&peer_api, &relay_addr, "logged_in", "peer after heal").await?;
    assert_relay_machines_usable(&server_api, &relay_addr, "server after heal").await?;
    assert_relay_machines_usable(&peer_api, &relay_addr, "peer after heal").await?;

    // (4) revocation tombstone survived the floor upgrade: upgrading the
    //     previously revoked peer to the current floor and probing the upgraded server
    //     MUST still receive `revoked` (HTTP 401).
    let revoked_peer_healed_api =
        LoopbackApi::new(revoked_peer_node.upgrade_in_place(current_bin, timeout)?)?;
    let revoked_health: Value = revoked_peer_healed_api
        .post_json(
            &format!("/v1/pairing/remotes/{revoked_remote_name}/health"),
            &json!({}),
        )
        .await
        .context("probe upgraded server from previously revoked peer")?;
    let revoked_status = revoked_health
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("<missing>");
    if revoked_status != "revoked" {
        bail!(
            "expected previously revoked peer to remain `revoked` after floor upgrade, got `{revoked_status}`"
        );
    }

    // (5) standing pair-back offer survived refusal + healing and settles
    //     cleanly once accepted on the healed pairing!
    assert_offer_held(&server_api, &offer_id, "after heal before accept").await?;
    assert_offer_made(&peer_api, &offer_id, "after heal before accept").await?;

    // Keep peer's updates stream live via catalog SSE while server accepts the
    // standing offer so settlement happens immediately.
    let catalog_sse = peer_api
        .http
        .get(peer_api.url(&format!("/v1/remotes/{remote_name}/v1/session-events")))
        .bearer_auth(&peer_api.token)
        .send()
        .await
        .context("open peer catalog SSE stream for pair-back settlement")?;
    if !catalog_sse.status().is_success() {
        bail!(
            "open peer catalog SSE stream failed ({})",
            catalog_sse.status()
        );
    }
    server_api
        .post_empty_expect_ok(
            &format!("/v1/pairing/offers/{offer_id}/answer"),
            Some(&json!({ "accept": { "name": "healed-peer" } })),
        )
        .await
        .context("accept surviving pair-back offer after heal")?;
    wait_for_remote_available(
        &server_api,
        "healed-peer",
        &original_peer.fingerprint,
        timeout,
    )
    .await
    .context("wait for surviving pair-back offer to settle after heal")?;
    let reverse_peers = read_cli_peers(&peer_node)?;
    if !reverse_peers
        .iter()
        .any(|p| p.fingerprint == original_server_pin)
    {
        bail!("peer did not enroll server after surviving pair-back offer settled");
    }
    drop(catalog_sse);

    // Verify proxied listing works again immediately without a second ceremony.
    let _: Value = peer_api
        .get_json(&format!("/v1/remotes/{remote_name}/v1/sessions"))
        .await
        .context("remote session listing after trust-preserving heal")?;

    revoked_peer_node.stop()?;
    peer_node.stop()?;
    server_node.stop()?;
    relay.shutdown().await.context("shut down local relay")?;

    Ok(RefusalAndHealResult {
        direction: label.to_owned(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        refusal_status: expected_status.to_owned(),
        peer_marked_behind_on_server: peer_marked_behind,
        pins_preserved: true,
        relay_logins_preserved: true,
        grant_preserved_across_upgrade: true,
        revocation_preserved: true,
        pair_back_offer_preserved_and_settled: true,
    })
}

fn percent_encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// The preceding binaries cannot log in on today's exact-match relay wire.
// Use their own relay first, then upgrade the relay before either endpoint.
async fn upgrade_relay(
    bin: &Path,
    dir: &Path,
    nodes: [&LoopbackApi; 2],
    timeout: Duration,
) -> Result<(RunningRelay, String)> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let port = pick_free_tcp_port()?;
    let listen_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let relay_addr = format!("http://{listen_addr}");
    let mut old = tokio::process::Command::new(bin)
        .arg(dir.join("relay.db"))
        .arg(listen_addr.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut output = tokio::io::BufReader::new(old.stdout.take().context("relay output")?).lines();
    if output.next_line().await?.as_deref() != Some("ready") {
        bail!("preceding relay failed to start");
    }
    let mut input = old.stdin.take().context("relay input")?;
    for api in nodes {
        let code = begin_relay_login(api, &relay_addr).await?;
        input.write_all(format!("{code}\n").as_bytes()).await?;
        wait_for_login(api, &relay_addr, timeout).await?;
    }
    drop(input);
    if !old.wait().await?.success() {
        bail!("preceding relay failed at shutdown");
    }
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
    provider.set_name("cutover-user", Some("cutover-acct"));
    let config = RelayConfig::new(listen_addr, dir.join("relay.db"), relay_addr.clone())
        .with_connection_log(std::io::sink())
        .with_admission(Admission::nobody().with_named_users(["cutover-user"]));
    let relay = shaman_relay::start(config, provider)
        .await
        .context("start in-process local relay")?;
    Ok((relay, relay_addr))
}

async fn begin_relay_login(api: &LoopbackApi, relay_addr: &str) -> Result<String> {
    let _: Value = api
        .post_json("/v1/relays", &json!({ "address": relay_addr }))
        .await
        .context("add local relay")?;
    let encoded = percent_encode_path_segment(relay_addr);
    let lead: Value = api
        .put_json(
            &format!("/v1/relays/{encoded}/login"),
            &json!({ "afresh": false }),
        )
        .await
        .context("start relay login")?;
    let login = lead
        .pointer("/standing/begun/login")
        .or_else(|| lead.pointer("/standing/under_way/login"));
    // A release older than the login's instructions gives its code beside them.
    let user_code = login
        .and_then(|login| {
            login
                .pointer("/instructions/user_code")
                .or_else(|| login.get("user_code"))
        })
        .and_then(Value::as_str)
        .context("relay login lead missing user_code")?;
    Ok(user_code.to_owned())
}

async fn log_in_node_at_relay(
    api: &LoopbackApi,
    relay_addr: &str,
    provider: &ScriptedProvider,
    timeout: Duration,
) -> Result<()> {
    let user_code = begin_relay_login(api, relay_addr).await?;
    if !provider.approve(
        &user_code,
        RelayIdentity {
            subject: "cutover-acct".to_owned(),
            username: "cutover-user".to_owned(),
        },
    ) {
        bail!("scripted relay provider had no pending login");
    }
    wait_for_login(api, relay_addr, timeout).await
}

async fn wait_for_login(api: &LoopbackApi, relay_addr: &str, timeout: Duration) -> Result<()> {
    wait_for_relay_state(api, relay_addr, "logged_in", "awaiting login", timeout).await
}

async fn wait_for_relay_state(
    api: &LoopbackApi,
    relay_addr: &str,
    expected: &str,
    context_label: &str,
    timeout: Duration,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let Err(unmet) = assert_relay_state(api, relay_addr, expected, context_label).await else {
            return Ok(());
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(unmet.context(format!("timed out waiting on the relay at {relay_addr}")));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn assert_relay_state(
    api: &LoopbackApi,
    relay_addr: &str,
    expected: &str,
    context_label: &str,
) -> Result<()> {
    let listing: Value = api
        .get_json("/v1/relays")
        .await
        .with_context(|| format!("GET /v1/relays ({context_label})"))?;
    let relays = listing
        .get("relays")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("{context_label}: /v1/relays missing `relays` array"))?;
    let entry = relays
        .iter()
        .find(|r| r.get("address").and_then(Value::as_str) == Some(relay_addr))
        .ok_or_else(|| anyhow!("{context_label}: relay {relay_addr} missing from /v1/relays"))?;
    let state = entry
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("<missing>");
    let username = entry
        .pointer("/account/username")
        .and_then(Value::as_str)
        .unwrap_or("<missing>");
    if state != expected || username != "cutover-user" {
        bail!(
            "{context_label}: expected {expected} relay for the synthetic account, got state={state:?}"
        );
    }
    Ok(())
}

async fn assert_relay_machines_usable(
    api: &LoopbackApi,
    relay_addr: &str,
    context_label: &str,
) -> Result<()> {
    let encoded = percent_encode_path_segment(relay_addr);
    let machines: Value = api
        .get_json(&format!("/v1/relays/{encoded}/machines"))
        .await
        .with_context(|| format!("GET /v1/relays/.../machines ({context_label})"))?;
    if machines.pointer("/answer/listed/machines").is_none() {
        bail!(
            "{context_label}: expected relay login to authenticate machines listing, got {machines}"
        );
    }
    Ok(())
}

fn assert_revocation_tombstone_present(
    server_node: &DisposableNode,
    revoked_fp: &str,
    context_label: &str,
) -> Result<()> {
    let path = server_node
        .data_dir
        .join(&server_node.channel)
        .join("revoked-peers.json");
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("{context_label}: read {}", path.display()))?;
    let entries: Vec<String> = serde_json::from_str(&raw)
        .with_context(|| format!("{context_label}: parse {}", path.display()))?;
    if !entries.iter().any(|fp| fp == revoked_fp) {
        bail!(
            "{context_label}: revocation tombstone for {revoked_fp} missing from {}",
            path.display()
        );
    }
    Ok(())
}

async fn wait_for_offer_held(
    server_api: &LoopbackApi,
    peer_fp: &str,
    timeout: Duration,
) -> Result<String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let offers: Value = server_api.get_json("/v1/pairing/offers").await?;
        if let Some(held) = offers.get("held").and_then(Value::as_array)
            && let Some(offer) = held
                .iter()
                .find(|o| o.get("fingerprint").and_then(Value::as_str) == Some(peer_fp))
            && let Some(id) = offer.get("id").and_then(Value::as_str)
        {
            return Ok(id.to_owned());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("timed out waiting for held pair-back offer from {peer_fp}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn assert_offer_held(
    server_api: &LoopbackApi,
    offer_id: &str,
    context_label: &str,
) -> Result<()> {
    let offers: Value = server_api
        .get_json("/v1/pairing/offers")
        .await
        .with_context(|| format!("GET /v1/pairing/offers on server ({context_label})"))?;
    let found = offers
        .get("held")
        .and_then(Value::as_array)
        .is_some_and(|held| {
            held.iter()
                .any(|o| o.get("id").and_then(Value::as_str) == Some(offer_id))
        });
    if !found {
        bail!(
            "{context_label}: standing held offer {offer_id} missing from server /v1/pairing/offers"
        );
    }
    Ok(())
}

async fn assert_offer_made(
    peer_api: &LoopbackApi,
    offer_id: &str,
    context_label: &str,
) -> Result<()> {
    let offers: Value = peer_api
        .get_json("/v1/pairing/offers")
        .await
        .with_context(|| format!("GET /v1/pairing/offers on peer ({context_label})"))?;
    let found = offers
        .get("made")
        .and_then(Value::as_array)
        .is_some_and(|made| {
            made.iter().any(|o| {
                o.get("id").and_then(Value::as_str) == Some(offer_id)
                    && o.get("withdrawn").and_then(Value::as_bool) == Some(false)
            })
        });
    if !found {
        bail!(
            "{context_label}: standing made offer {offer_id} missing from peer /v1/pairing/offers"
        );
    }
    Ok(())
}

async fn wait_for_remote_available(
    api: &LoopbackApi,
    remote_name: &str,
    expected_pin: &str,
    timeout: Duration,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remotes: Value = api.get_json("/v1/pairing/remotes").await?;
        if let Some(arr) = remotes.as_array()
            && arr.iter().any(|r| {
                r.get("name").and_then(Value::as_str) == Some(remote_name)
                    && r.get("fingerprint").and_then(Value::as_str) == Some(expected_pin)
                    && r.get("status").and_then(Value::as_str) == Some("available")
            })
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "timed out waiting for settled remote `{remote_name}` (pin {expected_pin}) to become available"
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_remote_capability(
    peer_api: &LoopbackApi,
    remote_name: &str,
    capability: &str,
    expected_present: bool,
    timeout: Duration,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remotes: Value = peer_api.get_json("/v1/pairing/remotes").await?;
        if let Some(arr) = remotes.as_array()
            && let Some(remote) = arr
                .iter()
                .find(|r| r.get("name").and_then(Value::as_str) == Some(remote_name))
            && let Some(caps) = remote.get("capabilities").and_then(Value::as_array)
            && caps.iter().any(|c| c.as_str() == Some(capability)) == expected_present
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "timed out waiting for remote `{remote_name}` capability `{capability}` present={expected_present}"
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn extract_error_message<'a>(value: &'a Value, context_label: &str) -> Result<&'a str> {
    let msg = value
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| value.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    msg.ok_or_else(|| anyhow!("{context_label}: expected a non-empty refusal message, got {value}"))
}

fn assert_update_guidance_without_jargon(
    message: &str,
    expected_side: Option<&str>,
    context_label: &str,
) -> Result<()> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        bail!("{context_label}: refusal message must not be empty");
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("version") || lower.contains("floor") {
        bail!(
            "{context_label}: update guidance must never say 'version' or 'floor', got: {message:?}"
        );
    }
    match expected_side {
        Some("here") => {
            if !lower.contains("update shaman here") && !lower.contains("update shaman on this") {
                bail!("{context_label}: refusal must tell this side to update, got: {message:?}");
            }
        }
        Some("there") => {
            if !lower.contains("update shaman there")
                && !lower.contains("update shaman on the remote")
            {
                bail!(
                    "{context_label}: refusal must tell the remote side to update, got: {message:?}"
                );
            }
        }
        Some(other) => {
            if !lower.contains(&format!("update shaman {other}")) {
                bail!(
                    "{context_label}: refusal must name `{other}` as the side to update, got: {message:?}"
                );
            }
        }
        None => {
            if !lower.contains("update shaman") {
                bail!("{context_label}: refusal must name the side to update, got: {message:?}");
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reproducible floor build from `pairing-floor.json`
// ---------------------------------------------------------------------------

fn run_build_floor(
    slot: ManifestSlot,
    manifest_path: &Path,
    out_path: &Path,
    target_dir: Option<&Path>,
    target: Option<&str>,
    repo: Option<&Path>,
) -> Result<()> {
    let manifest: PairingFloorManifest =
        load_floor_manifest(manifest_path).map_err(|e| anyhow!("{e}"))?;
    let pinned: &PinnedFloorBuild = match slot {
        ManifestSlot::Current => &manifest.current_floor,
        ManifestSlot::Preceding => manifest.preceding_floor.as_ref().ok_or_else(|| {
            anyhow!(
                "preceding_floor is null in {}; no preceding floor build is pinned yet",
                manifest_path.display()
            )
        })?,
    };
    validate_pinned_build_in_slot(
        "selected_floor",
        pinned,
        slot == ManifestSlot::Current && manifest.preceding_floor.is_some(),
    )
    .map_err(|e| anyhow!("{e}"))?;

    let repo_root = match repo {
        Some(path) => path.to_path_buf(),
        None => env::current_dir().context("resolve current directory")?,
    };

    // Hash `Cargo.lock` directly from the git object (`git show <rev>:Cargo.lock`)
    // rather than from a checked-out worktree file so Windows `core.autocrlf=true`
    // CRLF translation never alters the digest.
    let lock_bytes = git_show_blob(&repo_root, &pinned.revision, "Cargo.lock")?;
    let actual_lock_sha = hex_encode(digest::digest(&digest::SHA256, &lock_bytes).as_ref());
    if actual_lock_sha != pinned.cargo_lock_sha256 {
        bail!(
            "Cargo.lock SHA-256 mismatch at {}: expected {}, got {}",
            pinned.revision,
            pinned.cargo_lock_sha256,
            actual_lock_sha
        );
    }

    // Verify `rust-toolchain.toml` from the git object pins the expected toolchain.
    let toolchain_bytes = git_show_blob(&repo_root, &pinned.revision, "rust-toolchain.toml")?;
    let toolchain_toml = String::from_utf8(toolchain_bytes)
        .context("decode rust-toolchain.toml from pinned revision")?;
    let expected_channel = format!("channel = \"{}\"", pinned.toolchain);
    if !toolchain_toml.contains(&expected_channel) {
        bail!(
            "rust-toolchain.toml at {} does not contain `{expected_channel}`",
            pinned.revision
        );
    }

    // Check out the pinned revision cleanly into an isolated temporary worktree.
    let worktree_parent = TempDir::new().context("create temp dir for floor build worktree")?;
    let worktree_dir = worktree_parent.path().join("src");
    let add_out = Command::new("git")
        .current_dir(&repo_root)
        .args(["worktree", "add", "--detach"])
        .arg(&worktree_dir)
        .arg(&pinned.revision)
        .output()
        .context("run git worktree add --detach")?;
    if !add_out.status.success() {
        bail!(
            "failed to check out pinned revision {}: {}",
            pinned.revision,
            String::from_utf8_lossy(&add_out.stderr)
        );
    }

    let build_result = (|| -> Result<()> {
        // Execute the pinned locked build command.
        let mut cmd = Command::new(&pinned.build_command[0]);
        cmd.current_dir(&worktree_dir)
            .args(&pinned.build_command[1..]);
        if let Some(dir) = target_dir {
            cmd.arg("--target-dir").arg(dir);
        }
        if let Some(triple) = target {
            cmd.arg("--target").arg(triple);
        }
        let status = cmd
            .status()
            .with_context(|| format!("run pinned build command {:?}", pinned.build_command))?;
        if !status.success() {
            bail!("pinned floor build exited with {status}");
        }

        let profile_dir = profile_output_dir(&pinned.build_command);
        let exe_name = format!("shaman{}", env::consts::EXE_SUFFIX);
        let base_target = target_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| worktree_dir.join("target"));
        let built_bin = match target {
            Some(triple) => base_target.join(triple).join(profile_dir).join(&exe_name),
            None => base_target.join(profile_dir).join(&exe_name),
        };
        if !built_bin.is_file() {
            bail!("expected built floor binary at {}", built_bin.display());
        }

        // Verify the real binary reports the pinned floor and version.
        let info = read_build_info(&built_bin)?;
        if info.protocol_floor != pinned.protocol_floor
            || info.protocol_version != pinned.protocol_version
        {
            bail!(
                "built binary reported protocol {}/floor {}, expected {}/floor {}",
                info.protocol_version,
                info.protocol_floor,
                pinned.protocol_version,
                pinned.protocol_floor
            );
        }

        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&built_bin, out_path).with_context(|| {
            format!(
                "copy built floor binary {} -> {}",
                built_bin.display(),
                out_path.display()
            )
        })?;
        if slot == ManifestSlot::Preceding {
            // Build the fixture only after checking and copying the unmodified
            // pinned endpoint. Use the same locked dependency graph and target.
            let examples = worktree_dir.join("examples");
            fs::create_dir_all(&examples)?;
            fs::write(
                examples.join("preceding_relay.rs"),
                include_str!("support/preceding_relay.rs"),
            )?;
            let status = cmd.args(["--example", "preceding_relay"]).status()?;
            if !status.success() {
                bail!("pinned relay fixture build exited with {status}");
            }
            let name = format!("preceding_relay{}", env::consts::EXE_SUFFIX);
            fs::copy(
                built_bin.with_file_name("examples").join(&name),
                out_path.with_file_name(name),
            )?;
        }
        println!(
            "Built verified floor {} binary (v{}, protocol {}/floor {}) -> {}",
            pinned.protocol_floor,
            info.version,
            info.protocol_version,
            info.protocol_floor,
            out_path.display()
        );
        Ok(())
    })();

    let _ = Command::new("git")
        .current_dir(&repo_root)
        .args(["worktree", "remove", "--force"])
        .arg(&worktree_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    build_result
}

fn git_show_blob(repo_root: &Path, rev: &str, path: &str) -> Result<Vec<u8>> {
    let spec = format!("{rev}:{path}");
    let out = Command::new("git")
        .current_dir(repo_root)
        .args(["show", &spec])
        .output()
        .with_context(|| format!("run git show {spec}"))?;
    if !out.status.success() {
        bail!(
            "git show {spec} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(out.stdout)
}

fn profile_output_dir(build_cmd: &[String]) -> &str {
    for pair in build_cmd.windows(2) {
        if pair[0] == "--profile" {
            return if pair[1] == "dev" {
                "debug"
            } else {
                pair[1].as_str()
            };
        }
    }
    if build_cmd.iter().any(|arg| arg == "--release") {
        "release"
    } else {
        "debug"
    }
}

// ---------------------------------------------------------------------------
// Minimal SSE stream reader
// ---------------------------------------------------------------------------

struct SseEvent {
    event: String,
    data: String,
}

struct SseReader {
    stream:
        std::pin::Pin<Box<dyn futures_util::Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>,
    buf: String,
}

impl SseReader {
    fn new(resp: reqwest::Response) -> Self {
        Self {
            stream: Box::pin(resp.bytes_stream()),
            buf: String::new(),
        }
    }

    async fn next_event(&mut self) -> Result<Option<SseEvent>> {
        loop {
            if let Some(event) = self.take_buffered_event() {
                return Ok(Some(event));
            }
            match self.stream.next().await {
                Some(Ok(chunk)) => {
                    self.buf.push_str(&String::from_utf8_lossy(&chunk));
                }
                Some(Err(err)) => return Err(err).context("read SSE chunk"),
                None => return Ok(None),
            }
        }
    }

    fn take_buffered_event(&mut self) -> Option<SseEvent> {
        let normalized = self.buf.replace("\r\n", "\n");
        let split_at = normalized.find("\n\n")?;
        let frame = normalized[..split_at].to_owned();
        self.buf = normalized[split_at + 2..].to_owned();

        let mut event_name = String::new();
        let mut data_lines = Vec::new();
        for line in frame.lines() {
            if let Some(rest) = line.strip_prefix("event:") {
                event_name = rest.trim().to_owned();
            } else if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim_start().to_owned());
            }
        }
        if event_name.is_empty() && data_lines.is_empty() {
            return self.take_buffered_event();
        }
        Some(SseEvent {
            event: event_name,
            data: data_lines.join("\n"),
        })
    }
}

#[derive(Default)]
struct LiveSessionState {
    /// Active pending approvals keyed by `activity_id` -> `approval_id`, plus
    /// any ids reported directly in `session_snapshot.pending_approvals`.
    pending_by_activity: BTreeMap<String, String>,
    snapshot_pending: Vec<String>,
    turns: BTreeMap<String, String>,
    messages: BTreeMap<String, String>,
}

impl LiveSessionState {
    fn first_pending_approval(&self) -> Option<String> {
        self.pending_by_activity
            .values()
            .next()
            .or_else(|| self.snapshot_pending.first())
            .cloned()
    }

    fn has_no_pending_approvals(&self) -> bool {
        self.pending_by_activity.is_empty() && self.snapshot_pending.is_empty()
    }

    fn completed_turns(&self) -> usize {
        self.turns
            .values()
            .filter(|status| status.as_str() == "completed")
            .count()
    }

    fn any_message_contains(&self, needle: &str) -> bool {
        self.messages
            .values()
            .any(|content| content.contains(needle))
    }

    fn apply_sse_event(&mut self, event: SseEvent) -> Result<()> {
        match event.event.as_str() {
            "session_snapshot" => {
                let snap: Value =
                    serde_json::from_str(&event.data).context("decode session_snapshot JSON")?;
                self.pending_by_activity.clear();
                self.snapshot_pending.clear();
                self.turns.clear();
                self.messages.clear();

                if let Some(pending) = snap.get("pending_approvals").and_then(Value::as_array) {
                    for id in pending.iter().filter_map(Value::as_str) {
                        self.snapshot_pending.push(id.to_owned());
                    }
                }
                if let Some(activities) = snap.get("activities").and_then(Value::as_array) {
                    for activity in activities {
                        self.record_approval_activity(activity);
                    }
                }
                if let Some(turns) = snap.get("turns").and_then(Value::as_array) {
                    for turn in turns {
                        if let (Some(id), Some(status)) = (
                            turn.get("id").and_then(Value::as_str),
                            turn.get("status").and_then(Value::as_str),
                        ) {
                            self.turns.insert(id.to_owned(), status.to_owned());
                        }
                    }
                }
                if let Some(messages) = snap.get("messages").and_then(Value::as_array) {
                    for msg in messages {
                        if let Some(id) = msg.get("id").and_then(Value::as_str) {
                            let content = msg
                                .get("content")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            self.messages.insert(id.to_owned(), content.to_owned());
                        }
                    }
                }
            }
            "session_updated" => {
                let update: Value =
                    serde_json::from_str(&event.data).context("decode session_updated JSON")?;
                if let Some(changes) = update.get("changes").and_then(Value::as_array) {
                    for change in changes {
                        let Some(kind) = change.get("type").and_then(Value::as_str) else {
                            continue;
                        };
                        match kind {
                            "activity_added" => {
                                if let Some(activity) = change.get("activity") {
                                    self.record_approval_activity(activity);
                                }
                            }
                            "approval_settled" => {
                                if let Some(activity_id) =
                                    change.get("activity_id").and_then(Value::as_str)
                                    && let Some(approval_id) =
                                        self.pending_by_activity.remove(activity_id)
                                {
                                    self.snapshot_pending.retain(|id| id != &approval_id);
                                }
                            }
                            "turn_added" => {
                                if let Some(turn) = change.get("turn")
                                    && let (Some(id), Some(status)) = (
                                        turn.get("id").and_then(Value::as_str),
                                        turn.get("status").and_then(Value::as_str),
                                    )
                                {
                                    self.turns.insert(id.to_owned(), status.to_owned());
                                }
                            }
                            "turn_status_changed" => {
                                if let (Some(id), Some(status)) = (
                                    change.get("turn_id").and_then(Value::as_str),
                                    change.get("status").and_then(Value::as_str),
                                ) {
                                    self.turns.insert(id.to_owned(), status.to_owned());
                                }
                            }
                            "message_added" => {
                                if let Some(msg) = change.get("message")
                                    && let Some(id) = msg.get("id").and_then(Value::as_str)
                                {
                                    let content = msg
                                        .get("content")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default();
                                    self.messages.insert(id.to_owned(), content.to_owned());
                                }
                            }
                            "message_content_appended" => {
                                if let (Some(id), Some(chunk)) = (
                                    change.get("message_id").and_then(Value::as_str),
                                    change.get("content").and_then(Value::as_str),
                                ) {
                                    self.messages
                                        .entry(id.to_owned())
                                        .or_default()
                                        .push_str(chunk);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn record_approval_activity(&mut self, activity: &Value) {
        if activity.get("kind").and_then(Value::as_str) != Some("approval") {
            return;
        }
        let outcome = activity.get("outcome").and_then(Value::as_str);
        if outcome != Some("pending") {
            return;
        }
        if let (Some(activity_id), Some(approval_id)) = (
            activity.get("id").and_then(Value::as_str),
            activity
                .get("approval")
                .and_then(|a| a.get("id"))
                .and_then(Value::as_str),
        ) {
            self.pending_by_activity
                .insert(activity_id.to_owned(), approval_id.to_owned());
        }
    }
}

// ---------------------------------------------------------------------------
// Synthetic unknown-way invite helpers (pure RFC 4648 unpadded Base32)
// ---------------------------------------------------------------------------

fn append_unknown_way_record(invite_text: &str) -> Result<String> {
    let parsed = parse_invite_v2(invite_text).map_err(|e| anyhow!("{e}"))?;
    let mut binary = encode_invite_v2_binary(&parsed).map_err(|e| anyhow!("{e}"))?;
    // Framed unknown way type 99, length 4, synthetic payload.
    binary.push(99);
    binary.push(4);
    binary.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
    Ok(format!("shaman-v2-{}", encode_base32_unpadded(&binary)))
}

fn build_unknown_way_only_invite() -> Result<String> {
    let mut binary = Vec::new();
    binary.extend_from_slice(&[0x11_u8; 32]); // synthetic pin
    binary.extend_from_slice(&[0x22_u8; 32]); // synthetic token
    let host = b"synthetic-host";
    binary.push(host.len() as u8);
    binary.extend_from_slice(host);
    binary.push(99); // unknown way type
    binary.push(4);
    binary.extend_from_slice(&[0xca, 0xfe, 0xba, 0xbe]);
    Ok(format!("shaman-v2-{}", encode_base32_unpadded(&binary)))
}

fn encode_base32_unpadded(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
    let mut acc: u16 = 0;
    let mut bits: u8 = 0;
    for &byte in bytes {
        acc = (acc << 8) | u16::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((acc >> bits) & 0x1F) as usize;
            out.push(ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((acc << (5 - bits)) & 0x1F) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Cross-platform network address & free port helpers
// ---------------------------------------------------------------------------

fn pick_free_tcp_port() -> Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("bind ephemeral port")?;
    Ok(listener.local_addr()?.port())
}

// ---------------------------------------------------------------------------
// Deterministic synthetic ACP v1 stdio provider (`fake-acp-provider`)
// ---------------------------------------------------------------------------

fn run_fake_acp_provider() -> Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut reader = BufReader::new(stdin.lock());

    let mut held_prompt_id: Option<Value> = None;
    let mut pending_permissions: BTreeMap<String, String> = BTreeMap::new();
    let mut perm_seq: u64 = 0;

    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };

        // Reply from Shaman to our `session/request_permission` request.
        if msg.get("method").is_none()
            && let Some(id_str) = msg.get("id").and_then(Value::as_str)
            && let Some(call_id) = pending_permissions.remove(id_str)
        {
            write_json_line(
                &mut out,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "synthetic-acp-session",
                        "update": {
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": call_id,
                            "status": "completed"
                        }
                    }
                }),
            )?;
            write_json_line(
                &mut out,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "synthetic-acp-session",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "messageId": "m-approved",
                            "content": { "type": "text", "text": "Approved and completed." }
                        }
                    }
                }),
            )?;
            if let Some(prompt_id) = held_prompt_id.take() {
                write_json_line(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_id,
                        "result": { "stopReason": "end_turn" }
                    }),
                )?;
            }
            continue;
        }

        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            continue;
        };
        let id = msg.get("id").cloned();

        match method {
            "initialize" => {
                if let Some(id) = id {
                    write_json_line(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": 1,
                                "agentCapabilities": { "loadSession": true },
                                "agentInfo": { "name": "synthetic-acp", "version": "0.1.0" }
                            }
                        }),
                    )?;
                }
            }
            "session/new" => {
                if let Some(id) = id {
                    write_json_line(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "sessionId": "synthetic-acp-session" }
                        }),
                    )?;
                }
            }
            "session/load" | "session/resume" | "session/close" => {
                if let Some(id) = id {
                    write_json_line(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    )?;
                }
            }
            "session/cancel" => {
                if let Some(prompt_id) = held_prompt_id.take() {
                    write_json_line(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": prompt_id,
                            "result": { "stopReason": "cancelled" }
                        }),
                    )?;
                }
            }
            "session/prompt" => {
                let prompt_text = extract_prompt_text(&msg);
                if prompt_text.contains("require-approval") {
                    perm_seq += 1;
                    let perm_id = format!("perm-{perm_seq}");
                    let call_id = format!("call-{perm_seq}");
                    held_prompt_id = id;
                    pending_permissions.insert(perm_id.clone(), call_id.clone());

                    write_json_line(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "synthetic-acp-session",
                                "update": {
                                    "sessionUpdate": "tool_call",
                                    "toolCallId": call_id,
                                    "kind": "execute",
                                    "title": "Run synthetic check",
                                    "rawInput": { "command": "echo synthetic-ok" }
                                }
                            }
                        }),
                    )?;
                    write_json_line(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": perm_id,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": "synthetic-acp-session",
                                "toolCall": { "toolCallId": call_id },
                                "options": [
                                    { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                                    { "optionId": "no", "name": "Reject", "kind": "reject_once" }
                                ]
                            }
                        }),
                    )?;
                } else {
                    write_json_line(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "synthetic-acp-session",
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "messageId": "m-reply",
                                    "content": {
                                        "type": "text",
                                        "text": format!("Synthetic reply: {prompt_text}")
                                    }
                                }
                            }
                        }),
                    )?;
                    if let Some(id) = id {
                        write_json_line(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            }),
                        )?;
                    }
                }
            }
            _ => {
                if let Some(id) = id {
                    write_json_line(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn extract_prompt_text(msg: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(blocks) = msg
        .get("params")
        .and_then(|p| p.get("prompt"))
        .and_then(Value::as_array)
    {
        for block in blocks {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                parts.push(text.to_owned());
            }
        }
    }
    parts.join("\n")
}

fn write_json_line(out: &mut impl std::io::Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn print_human_report(report: &HarnessReport) {
    println!("Pairing floor cross-release harness: PASS");
    println!(
        "  Old binary:     v{} (protocol {}/floor {})",
        report.old_binary.package_version,
        report.old_binary.protocol_version,
        report.old_binary.protocol_floor
    );
    println!(
        "  Current binary: v{} (protocol {}/floor {})",
        report.current_binary.package_version,
        report.current_binary.protocol_version,
        report.current_binary.protocol_floor
    );
    if let Some(prec) = &report.preceding_binary {
        println!(
            "  Preceding bin:  v{} (protocol {}/floor {})",
            prec.package_version, prec.protocol_version, prec.protocol_floor
        );
    }
    for dir in &report.compatible_directions {
        println!(
            "  [PASS] {} ({} ms): enrolment, unknown-way skip/refusal, health, live updates, listing, live SSE session, approval intervention, follow-up prompt",
            dir.direction, dir.elapsed_ms
        );
    }
    for dir in &report.refusal_and_heal_directions {
        println!(
            "  [PASS] {} ({} ms): refused as {}, pins/logins/grants/revocations/offers preserved, healed and settled offer without second ceremony",
            dir.direction, dir.elapsed_ms, dir.refusal_status
        );
    }
}
