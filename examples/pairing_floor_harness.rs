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
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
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
    validate_pinned_build,
};
use shaman_protocol::{
    AdmitPromptRequest, AgentSelection, Decision, ExecutionDirectory, InitialPrompt, InviteText,
    IssueInviteRequest, IssuedInvite, ModelCatalog, ModelId, Peer, PeerCapability,
    PreviewInviteRequest, PromptDelivery, PromptId, ProviderId, RedeemInviteRequest, Remote,
    RemoteHealth, RemoteStatus, SessionListing, SessionSnapshot, SessionUpdate, TurnStatus, Way,
    session_projection::apply_update,
};
use tempfile::TempDir;
use uuid::Uuid;

const SYNTHETIC_ACP_ID: &str = "synthetic-acp";
const DEFAULT_TIMEOUT_SECS: u64 = 90;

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
        #[arg(long)]
        preceding_bin: Option<PathBuf>,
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
    enrolment_ok: bool,
    unknown_way_skipped_ok: bool,
    unknown_only_refusal_ok: bool,
    health_ok: bool,
    live_updates_ok: bool,
    listing_ok: bool,
    live_session_sse_ok: bool,
    intervention_approval_ok: bool,
    follow_up_prompt_ok: bool,
}

#[derive(Clone, Debug, Serialize)]
struct RefusalAndHealResult {
    direction: String,
    elapsed_ms: u64,
    refusal_status: String,
    peer_marked_behind_on_server: Option<bool>,
    identity_preserved_across_upgrade: bool,
    healed_without_second_ceremony: bool,
}

#[derive(Clone, Debug, Serialize)]
struct HarnessReport {
    schema_version: u32,
    old_binary: PublicBinarySummary,
    current_binary: PublicBinarySummary,
    preceding_binary: Option<PublicBinarySummary>,
    compatible_directions: Vec<DirectionResult>,
    refusal_and_heal_directions: Vec<RefusalAndHealResult>,
    passed: bool,
}

#[derive(Debug, Deserialize)]
struct RuntimeDescriptor {
    base_url: String,
    token: String,
}

/// An isolated disposable Shaman Server channel managed strictly via its own
/// matching local executable (`server start` / `server stop` / `server status`
/// / `serve peers`). Stops cleanly on drop even when a check fails.
struct DisposableNode {
    bin: PathBuf,
    channel: String,
    root: TempDir,
    state_dir: PathBuf,
    data_dir: PathBuf,
    config_dir: PathBuf,
    workspace_dir: PathBuf,
    serving_port: Option<u16>,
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
            root,
            state_dir,
            data_dir,
            config_dir,
            workspace_dir,
            serving_port,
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

    fn serving_way(&self) -> Result<Way> {
        let port = self
            .serving_port
            .ok_or_else(|| anyhow!("node has no serving port configured"))?;
        Ok(Way::Direct(pick_reachable_local_addr(port)?))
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
        let _ = &self.root;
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
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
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
            manifest,
            timeout_secs,
            json: emit_json,
        } => {
            let report = run_harness(
                &old_bin,
                &current_bin,
                preceding_bin.as_deref(),
                &manifest,
                Duration::from_secs(timeout_secs),
            )
            .await?;
            if emit_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_human_report(&report);
            }
            if !report.passed {
                bail!("pairing floor harness failed");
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
    manifest_path: &Path,
    timeout: Duration,
) -> Result<HarnessReport> {
    let manifest = load_floor_manifest(manifest_path).map_err(|e| anyhow!("{e}"))?;
    let old_info = read_build_info(old_bin)?;
    let current_info = read_build_info(current_bin)?;

    // Never fake a floor: confirm the real binaries match the pinned floor and
    // current build's protocol ranges.
    if old_info.protocol_version < manifest.current_floor.protocol_floor
        || old_info.protocol_floor > manifest.current_floor.protocol_floor
    {
        bail!(
            "old binary protocol ({}/floor {}) does not match pinned floor {} in {}",
            old_info.protocol_version,
            old_info.protocol_floor,
            manifest.current_floor.protocol_floor,
            manifest_path.display()
        );
    }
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
            &old_info,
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
            &current_info,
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
        let prec_info = read_build_info(prec_path)?;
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
        passed: true,
    })
}

async fn exercise_compatible_direction(
    label: &str,
    peer_bin: &Path,
    _peer_info: &BuildInfo,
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

    // 1. Issue a real `shaman-v2-` Invite from the serving server.
    let direct_way = server_node.serving_way()?;
    let issued: IssuedInvite = server_api
        .post_json(
            "/v1/pairing/invites",
            &IssueInviteRequest::offering(vec![direct_way]),
        )
        .await
        .context("issue real v2 invite")?;

    // 2. Verify unknown way-record tolerance on the real peer binary:
    //    - Appending an unknown future way record (type 99) previews cleanly and
    //      still enrols over the known direct way.
    //    - An invite containing ONLY unknown way records is refused with
    //      update guidance naming the side to update and never "version"/"floor".
    let invite_with_unknown_way = append_unknown_way_record(&issued.invite.0)?;
    let (preview_status, _preview_val) = peer_api
        .post_json_raw(
            "/v1/pairing/invites/preview",
            &PreviewInviteRequest {
                invite: InviteText(invite_with_unknown_way.clone()),
            },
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
            &PreviewInviteRequest {
                invite: InviteText(unknown_only_invite),
            },
        )
        .await
        .context("preview unknown-only invite")?;
    if refuse_status.is_success() {
        bail!("peer unexpectedly accepted an invite containing only unknown way types");
    }
    let refuse_msg = refuse_val
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert_update_guidance_without_jargon(refuse_msg, "unknown-only invite preview")?;

    // 3. Enrolment: redeem the real invite (carrying the appended unknown way
    //    record) on the peer -> full PQ mTLS 1.3 Prepare + Commit.
    let remote_name = "floor-target";
    let redeemed: Remote = peer_api
        .post_json(
            "/v1/pairing/remotes",
            &RedeemInviteRequest {
                invite: InviteText(invite_with_unknown_way),
                name: Some(remote_name.to_owned()),
                ways: Vec::new(),
                pair_back: false,
            },
        )
        .await
        .context("redeem invite across real binaries")?;
    if redeemed.status != RemoteStatus::Available {
        bail!(
            "expected redeemed remote status Available, got {:?}",
            redeemed.status
        );
    }

    // Confirm server's matching local CLI (`serve peers --json`) sees the peer.
    let peers_json = server_node.cli_json(&["serve", "peers", "--json"])?;
    let peers_arr = peers_json
        .get("peers")
        .and_then(Value::as_array)
        .or_else(|| peers_json.as_array())
        .ok_or_else(|| anyhow!("expected `peers` JSON array from `serve peers --json`"))?;
    if peers_arr.len() != 1 {
        bail!(
            "expected 1 enrolled peer on server, got {}",
            peers_arr.len()
        );
    }
    let peer_fingerprint = peers_arr[0]
        .get("fingerprint")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("peer entry missing fingerprint"))?
        .to_owned();

    // 4. Health probe across the pairing.
    let health: RemoteHealth = peer_api
        .post_json(
            &format!("/v1/pairing/remotes/{remote_name}/health"),
            &json!({}),
        )
        .await
        .context("probe remote health")?;
    if health.status != RemoteStatus::Available {
        bail!("expected healthy Available remote, got {:?}", health.status);
    }
    if health.protocol_version != Some(server_info.protocol_version) {
        bail!(
            "health protocol_version {:?} did not match server binary {}",
            health.protocol_version,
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
    wait_for_remote_capability(
        &peer_api,
        remote_name,
        PeerCapability::AgentsRemote,
        true,
        timeout,
    )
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
    wait_for_remote_capability(
        &peer_api,
        remote_name,
        PeerCapability::AgentsRemote,
        false,
        timeout,
    )
    .await
    .context("wait for live pairing update returning to operate preset")?;
    drop(catalog_sse);

    // 6. Listing: sessions and models (refreshing to load synthetic-acp).
    let _initial_listing: SessionListing = peer_api
        .get_json(&format!("/v1/remotes/{remote_name}/v1/sessions"))
        .await
        .context("list remote sessions")?;

    let catalog: ModelCatalog = peer_api
        .post_json(
            &format!("/v1/remotes/{remote_name}/v1/models/refresh"),
            &json!({}),
        )
        .await
        .context("refresh remote model catalog")?;
    if !catalog
        .providers
        .iter()
        .any(|p| p.provider.as_str() == SYNTHETIC_ACP_ID)
    {
        bail!("synthetic-acp provider missing from remote model catalog");
    }

    // 7. Live session + Approval intervention + Follow-up prompt over pairing:
    //    Omit optional CreateSessionRequest fields (`session_id`,
    //    `approval_posture`, `linked_issues`, `linked_pull_requests`) to verify
    //    omitted-field tolerance end-to-end.
    let create_body = json!({
        "agent_selection": AgentSelection {
            provider: ProviderId::new(SYNTHETIC_ACP_ID),
            model: ModelId::new("default"),
            options: Vec::new(),
        },
        "execution_directory": ExecutionDirectory {
            path: server_node.workspace_dir.clone(),
        },
        "prompt": InitialPrompt {
            id: PromptId::new(),
            text: "require-approval: run synthetic check".to_owned(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        }
    });
    let created: SessionSnapshot = peer_api
        .post_json(
            &format!("/v1/remotes/{remote_name}/v1/sessions"),
            &create_body,
        )
        .await
        .context("create remote session on synthetic-acp")?;
    let session_id = created.session.id;

    // Confirm listing now contains the created session.
    let after_listing: SessionListing = peer_api
        .get_json(&format!("/v1/remotes/{remote_name}/v1/sessions"))
        .await
        .context("list remote sessions after creation")?;
    if !after_listing.0.iter().any(|s| s.id() == session_id) {
        bail!("newly created remote session {session_id} not found in remote listing");
    }

    // Open live SSE stream across the pairing and drive Approval intervention +
    // Turn 1 settlement + follow-up Prompt + Turn 2 settlement.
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
    let mut snapshot: Option<SessionSnapshot> = None;
    let deadline = tokio::time::Instant::now() + timeout;

    // Wait for pending Approval intervention on the live stream.
    let approval_id = loop {
        if let Some(snap) = snapshot.as_ref()
            && let Some(&approval_id) = snap.pending_approvals.first()
        {
            break approval_id;
        }
        let event = tokio::time::timeout_at(deadline, sse.next_event())
            .await
            .context("timed out waiting for pending Approval on live SSE stream")??
            .ok_or_else(|| anyhow!("SSE stream closed before Approval arrived"))?;
        apply_sse_event(&mut snapshot, event)?;
    };

    // Resolve the Approval intervention across the pairing.
    peer_api
        .post_empty_expect_ok(
            &format!(
                "/v1/remotes/{remote_name}/v1/sessions/{session_id}/approvals/{approval_id}/decision"
            ),
            Some(&serde_json::to_value(Decision::Accept)?),
        )
        .await
        .context("submit Approval decision across pairing")?;

    // Wait for Turn 1 to complete with expected synthetic assistant message.
    loop {
        if let Some(snap) = snapshot.as_ref()
            && snap.pending_approvals.is_empty()
            && snap.turns.iter().any(|t| t.status == TurnStatus::Completed)
            && snap
                .messages
                .iter()
                .any(|m| m.content.contains("Approved and completed."))
        {
            break;
        }
        let event = tokio::time::timeout_at(deadline, sse.next_event())
            .await
            .context("timed out waiting for Turn 1 settlement after Approval")??
            .ok_or_else(|| anyhow!("SSE stream closed before Turn 1 settled"))?;
        apply_sse_event(&mut snapshot, event)?;
    }

    // Send a follow-up Prompt across the pairing and wait for Turn 2 settlement.
    let follow_up_text = "follow-up synthetic prompt";
    let _: Value = peer_api
        .post_json(
            &format!("/v1/remotes/{remote_name}/v1/sessions/{session_id}/prompts"),
            &AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: follow_up_text.to_owned(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .context("admit follow-up prompt across pairing")?;

    loop {
        if let Some(snap) = snapshot.as_ref()
            && snap
                .turns
                .iter()
                .filter(|t| t.status == TurnStatus::Completed)
                .count()
                >= 2
            && snap.messages.iter().any(|m| {
                m.content
                    .contains(&format!("Synthetic reply: {follow_up_text}"))
            })
        {
            break;
        }
        let event = tokio::time::timeout_at(deadline, sse.next_event())
            .await
            .context("timed out waiting for follow-up Turn 2 settlement")??
            .ok_or_else(|| anyhow!("SSE stream closed before Turn 2 settled"))?;
        apply_sse_event(&mut snapshot, event)?;
    }

    // Cleanly stop both servers through their own matching local binaries.
    drop(sse);
    peer_node.stop()?;
    server_node.stop()?;

    Ok(DirectionResult {
        direction: label.to_owned(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        enrolment_ok: true,
        unknown_way_skipped_ok: true,
        unknown_only_refusal_ok: true,
        health_ok: true,
        live_updates_ok: true,
        listing_ok: true,
        live_session_sse_ok: true,
        intervention_approval_ok: true,
        follow_up_prompt_ok: true,
    })
}

#[derive(Clone, Copy)]
enum UpgradeFirst {
    Server,
    Peer,
}

async fn exercise_refusal_and_heal(
    label: &str,
    preceding_bin: &Path,
    current_bin: &Path,
    upgrade_first: UpgradeFirst,
    timeout: Duration,
) -> Result<RefusalAndHealResult> {
    let started = Instant::now();
    let serving_port = pick_free_tcp_port()?;

    // 1. Pair two preceding-floor binaries on fresh disposable channels.
    let mut server_node =
        DisposableNode::new("prec-srv", preceding_bin, Some(serving_port), false)?;
    let mut peer_node = DisposableNode::new("prec-peer", preceding_bin, None, false)?;

    let server_api = LoopbackApi::new(server_node.start(timeout)?)?;
    let peer_api = LoopbackApi::new(peer_node.start(timeout)?)?;
    server_api.mark_onboarded().await?;
    peer_api.mark_onboarded().await?;

    let direct_way = server_node.serving_way()?;
    let issued: IssuedInvite = server_api
        .post_json(
            "/v1/pairing/invites",
            &IssueInviteRequest::offering(vec![direct_way]),
        )
        .await?;
    let remote_name = "cutover-target";
    let initial_remote: Remote = peer_api
        .post_json(
            "/v1/pairing/remotes",
            &RedeemInviteRequest {
                invite: issued.invite,
                name: Some(remote_name.to_owned()),
                ways: Vec::new(),
                pair_back: false,
            },
        )
        .await?;
    let original_server_pin = initial_remote.fingerprint.clone();
    let initial_peers: Vec<Peer> = server_api.get_json("/v1/pairing/peers").await?;
    let original_peer_pin = initial_peers
        .first()
        .ok_or_else(|| anyhow!("missing enrolled peer before cutover"))?
        .fingerprint
        .clone();

    // 2. Upgrade ONE side in place on its same disposable channel.
    let (server_api, peer_api, expected_status) = match upgrade_first {
        UpgradeFirst::Server => {
            let new_srv = LoopbackApi::new(server_node.upgrade_in_place(current_bin, timeout)?)?;
            (new_srv, peer_api, RemoteStatus::Ahead)
        }
        UpgradeFirst::Peer => {
            let new_peer = LoopbackApi::new(peer_node.upgrade_in_place(current_bin, timeout)?)?;
            (server_api, new_peer, RemoteStatus::Behind)
        }
    };

    // Verify refusal status and trust preservation on both sides.
    let refused_health: RemoteHealth = peer_api
        .post_json(
            &format!("/v1/pairing/remotes/{remote_name}/health"),
            &json!({}),
        )
        .await?;
    if refused_health.status != expected_status {
        bail!(
            "expected refusal status {expected_status:?} after one-sided cutover, got {:?}",
            refused_health.status
        );
    }

    // Confirm a proxied API call also refuses with update guidance free of
    // "version"/"floor" jargon.
    let (proxy_status, proxy_val) = peer_api
        .post_json_raw(
            &format!("/v1/remotes/{remote_name}/v1/models/refresh"),
            &json!({}),
        )
        .await?;
    if proxy_status.is_success() {
        bail!("expected proxied call across incompatible floor to be refused");
    }
    if let Some(msg) = proxy_val.get("message").and_then(Value::as_str) {
        assert_update_guidance_without_jargon(msg, "incompatible floor refusal")?;
    }

    // Confirm pairing records and pins survived refusal on both sides.
    let remotes_after_refusal: Vec<Remote> = peer_api.get_json("/v1/pairing/remotes").await?;
    let peers_after_refusal: Vec<Peer> = server_api.get_json("/v1/pairing/peers").await?;
    if !remotes_after_refusal
        .iter()
        .any(|r| r.name == remote_name && r.fingerprint == original_server_pin)
    {
        bail!("peer lost remote pairing or server pin during floor refusal");
    }
    let peer_record = peers_after_refusal
        .iter()
        .find(|p| p.fingerprint == original_peer_pin)
        .ok_or_else(|| anyhow!("server lost peer pairing during floor refusal"))?;
    let peer_marked_behind =
        matches!(upgrade_first, UpgradeFirst::Server).then_some(peer_record.behind);
    if peer_marked_behind == Some(false) {
        bail!("upgraded server did not mark preceding peer as behind");
    }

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

    let healed_health: RemoteHealth = peer_api
        .post_json(
            &format!("/v1/pairing/remotes/{remote_name}/health"),
            &json!({}),
        )
        .await?;
    if healed_health.status != RemoteStatus::Available {
        bail!(
            "expected trust-preserving heal to Available, got {:?}",
            healed_health.status
        );
    }

    let remotes_healed: Vec<Remote> = peer_api.get_json("/v1/pairing/remotes").await?;
    let peers_healed: Vec<Peer> = server_api.get_json("/v1/pairing/peers").await?;
    let identity_preserved = remotes_healed
        .iter()
        .any(|r| r.name == remote_name && r.fingerprint == original_server_pin)
        && peers_healed
            .iter()
            .any(|p| p.fingerprint == original_peer_pin && !p.behind);
    if !identity_preserved {
        bail!("trust or behind-clearing failed after upgrading both sides");
    }

    // Verify proxied listing works again immediately without a second ceremony.
    let _: SessionListing = peer_api
        .get_json(&format!("/v1/remotes/{remote_name}/v1/sessions"))
        .await
        .context("remote session listing after trust-preserving heal")?;

    peer_node.stop()?;
    server_node.stop()?;

    Ok(RefusalAndHealResult {
        direction: label.to_owned(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        refusal_status: format!("{expected_status:?}"),
        peer_marked_behind_on_server: peer_marked_behind,
        identity_preserved_across_upgrade: true,
        healed_without_second_ceremony: true,
    })
}

async fn wait_for_remote_capability(
    peer_api: &LoopbackApi,
    remote_name: &str,
    capability: PeerCapability,
    expected_present: bool,
    timeout: Duration,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remotes: Vec<Remote> = peer_api.get_json("/v1/pairing/remotes").await?;
        if let Some(remote) = remotes.iter().find(|r| r.name == remote_name)
            && let Some(caps) = &remote.capabilities
            && caps.contains(&capability) == expected_present
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "timed out waiting for remote `{remote_name}` capability {capability:?} present={expected_present}"
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn assert_update_guidance_without_jargon(message: &str, context_label: &str) -> Result<()> {
    let lower = message.to_ascii_lowercase();
    if lower.contains("version") || lower.contains("floor") {
        bail!(
            "{context_label}: update guidance must never say 'version' or 'floor', got: {message:?}"
        );
    }
    if !lower.contains("update shaman") {
        bail!("{context_label}: refusal must name the side to update, got: {message:?}");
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
    validate_pinned_build("selected_floor", pinned).map_err(|e| anyhow!("{e}"))?;

    let repo_root = match repo {
        Some(path) => path.to_path_buf(),
        None => env::current_dir().context("resolve current directory")?,
    };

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
        // Verify Cargo.lock SHA-256 matches the pinned digest exactly.
        let lock_bytes = fs::read(worktree_dir.join("Cargo.lock"))
            .context("read Cargo.lock in pinned worktree")?;
        let actual_lock_sha = hex_encode(digest::digest(&digest::SHA256, &lock_bytes).as_ref());
        if actual_lock_sha != pinned.cargo_lock_sha256 {
            bail!(
                "Cargo.lock SHA-256 mismatch at {}: expected {}, got {}",
                pinned.revision,
                pinned.cargo_lock_sha256,
                actual_lock_sha
            );
        }

        // Verify rust-toolchain.toml pins the expected toolchain channel.
        let toolchain_toml = fs::read_to_string(worktree_dir.join("rust-toolchain.toml"))
            .context("read rust-toolchain.toml in pinned worktree")?;
        let expected_channel = format!("channel = \"{}\"", pinned.toolchain);
        if !toolchain_toml.contains(&expected_channel) {
            bail!(
                "rust-toolchain.toml at {} does not contain `{expected_channel}`",
                pinned.revision
            );
        }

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

fn apply_sse_event(snapshot: &mut Option<SessionSnapshot>, event: SseEvent) -> Result<()> {
    match event.event.as_str() {
        "session_snapshot" => {
            let snap: SessionSnapshot =
                serde_json::from_str(&event.data).context("decode session_snapshot SSE event")?;
            *snapshot = Some(snap);
        }
        "session_updated" => {
            let update: SessionUpdate =
                serde_json::from_str(&event.data).context("decode session_updated SSE event")?;
            if let Some(snap) = snapshot.as_mut() {
                apply_update(snap, &update).context("apply SessionUpdate to SessionSnapshot")?;
            }
        }
        _ => {}
    }
    Ok(())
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

/// Prefers a reachable non-loopback local IPv4 address (matching post-Phase 1
/// direct-candidate rules) and falls back to `127.0.0.1` in isolated sandboxes
/// with no non-loopback interface.
fn pick_reachable_local_addr(port: u16) -> Result<SocketAddr> {
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for iface in interfaces {
            let IpAddr::V4(ip) = iface.ip() else {
                continue;
            };
            if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() {
                continue;
            }
            let candidate = SocketAddr::new(IpAddr::V4(ip), port);
            if TcpStream::connect_timeout(&candidate, Duration::from_millis(250)).is_ok() {
                return Ok(candidate);
            }
        }
    }
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    if TcpStream::connect_timeout(&loopback, Duration::from_millis(500)).is_ok() {
        return Ok(loopback);
    }
    bail!("serving listener on port {port} was not reachable on any local interface")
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
            "  [PASS] {} ({} ms): enrolment, unknown-way skip/refusal, health, live updates, listing, live SSE session, Approval intervention, follow-up prompt",
            dir.direction, dir.elapsed_ms
        );
    }
    for dir in &report.refusal_and_heal_directions {
        println!(
            "  [PASS] {} ({} ms): refused as {}, identity preserved, healed without second ceremony",
            dir.direction, dir.elapsed_ms, dir.refusal_status
        );
    }
}
