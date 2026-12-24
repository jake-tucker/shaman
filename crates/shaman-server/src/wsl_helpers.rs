//! Hidden internal helpers for WSL2 supervision, build probing, and stdin-only
//! pairing bootstrap (Spec #1034 Sections 5–8; ADR-0103; ADR-0104; ADR-0008).
//!
//! - `shaman __build-info`: emits JSON describing this binary's version,
//!   protocol range, build identity, release track, WSL vsock capability,
//!   canonical executable path, and ADR-0099 `UpdateEligibility` without
//!   starting a Server.
//! - `shaman __wsl-keep`: long-lived keepalive anchor launched under hidden
//!   `wsl.exe` on Windows, reusing `Keeper`'s `server.lock` and `last_stop`
//!   discipline (ADR-0063) over a detached Linux Server and exiting with
//!   [`WSL_KEEP_MANUAL_STOP_EXIT_CODE`] on `Manual stop`.
//! - `shaman __wsl-enable-serving`: reads JSON parameters from stdin only,
//!   allocates or reuses the distro/channel's stable vsock port, enables
//!   host-only WSL serving (`serving.enabled = true`, `serving.listener = false`,
//!   `serving.relays = []`), and prints a WSL-only Invite as JSON on stdout.
//! - `shaman __wsl-redeem`: reads the Windows WSL-only Invite and target Remote
//!   name as JSON from stdin only (never argv or logs) and redeems it against
//!   the local Server over `AF_VSOCK` for pair-back.

use std::{
    collections::HashSet,
    ffi::OsStr,
    fmt,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use clap::Args;
use serde::{Deserialize, Serialize};

use crate::{
    logging,
    managed_client::{
        Administration, KeeperTimings, ManagedClient, ManagedClientConfig, ServerStatus,
        WSL_KEEP_MANUAL_STOP_EXIT_CODE, WslKeepOutcome, channel::Channel, keep_wsl_server,
        running_administration,
    },
    protocol::{
        EnableWslServingRequest, InviteOfferAnswer, InviteRelays, InviteText, OfferInviteRequest,
        PROTOCOL_FLOOR, PROTOCOL_VERSION, PeerGrantPreset, RedeemInviteRequest, Remote,
        RemoteStatus, Way, update::UpdateEligibility,
    },
};

/// Hidden command printing build and ADR-0099 update-eligibility metadata as JSON.
pub const BUILD_INFO_COMMAND: &str = "__build-info";
/// Hidden command acting as the WSL2 keepalive anchor under `wsl.exe`.
pub const WSL_KEEP_COMMAND: &str = "__wsl-keep";
/// Hidden stdin-only command enabling host-only WSL serving and issuing a WSL-only Invite.
pub const WSL_ENABLE_SERVING_COMMAND: &str = "__wsl-enable-serving";
/// Hidden stdin-only command redeeming a Windows WSL-only Invite for pair-back.
pub const WSL_REDEEM_COMMAND: &str = "__wsl-redeem";

/// Maximum bytes read from stdin for internal JSON helper payloads.
const MAX_HELPER_STDIN_BYTES: u64 = 64 * 1024;

/// Default Remote name inside WSL2 when pairing back to the Windows host.
pub const DEFAULT_WINDOWS_REMOTE_NAME: &str = "windows";

/// JSON emitted by `shaman __build-info`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BuildInfo {
    pub version: String,
    pub protocol_version: u32,
    pub protocol_floor: u32,
    pub build_identity: String,
    pub release_track: Option<String>,
    pub wsl_vsock: bool,
    pub canonical_exe: PathBuf,
    pub update_eligibility: UpdateEligibility,
}

/// Collects build and ADR-0099 update-eligibility metadata for this binary
/// without starting a Server or touching `<data_dir>/updates/`.
pub fn collect_build_info() -> Result<BuildInfo> {
    let release_channel =
        Channel::from_environment().is_ok_and(|channel| channel.as_str() == Channel::RELEASE);
    let canonical_exe = std::env::current_exe()
        .and_then(|exe| dunce::canonicalize(&exe).or(Ok(exe)))
        .context("find current Shaman executable")?;
    let install = crate::updater::classify_this_install(release_channel);
    let build_identity = crate::build_identity::for_executable(&canonical_exe)
        .context("read build identity of current Shaman executable")?;
    Ok(BuildInfo {
        version: crate::updater::reported_version(),
        protocol_version: PROTOCOL_VERSION,
        protocol_floor: PROTOCOL_FLOOR,
        build_identity,
        release_track: crate::updater::release_track().map(str::to_owned),
        wsl_vsock: cfg!(any(target_os = "linux", windows)),
        canonical_exe,
        update_eligibility: install.eligibility,
    })
}

/// Runs `shaman __build-info`, writing JSON to stdout without starting a Server.
pub fn run_build_info() -> ExitCode {
    let (mut out, mut err) = (io::stdout(), io::stderr());
    match collect_build_info().and_then(|info| write_json_line(&mut out, &info)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(err, "Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Command-line flags for `shaman __wsl-keep`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Args)]
pub struct WslKeepArguments {
    /// Stable executable path on disk to exec when restarting a crashed Server.
    /// Defaults to `argv[0]` when invoked by path so an in-place `shaman update`
    /// never falls back on a deleted `/proc/self/exe` inode.
    #[arg(long)]
    pub executable: Option<PathBuf>,
    /// Look interval override in milliseconds for tests.
    #[arg(long, hide = true)]
    pub look_interval_ms: Option<u64>,
    /// Maximum crash-restart backoff override in milliseconds for tests.
    #[arg(long, hide = true)]
    pub max_launch_backoff_ms: Option<u64>,
    /// Startup timeout override in milliseconds for tests.
    #[arg(long, hide = true)]
    pub startup_timeout_ms: Option<u64>,
}

/// Resolves the stable on-disk executable path that `shaman __wsl-keep` passes
/// to `ManagedClientConfig::with_server_executable`, preferring an explicit
/// `--executable`, then `argv[0]` whenever invoked with a path (so `shaman
/// update` replacing the file on disk does not break crash restarts via
/// `/proc/self/exe (deleted)`), and falling back to `fallback_exe` only when
/// `argv[0]` is a bare program name.
pub(crate) fn resolve_stable_executable(
    explicit: Option<&Path>,
    argv0: Option<&OsStr>,
    fallback_exe: impl FnOnce() -> io::Result<PathBuf>,
) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return std::path::absolute(path)
            .with_context(|| format!("resolve executable path {}", path.display()));
    }
    if let Some(raw) = argv0.filter(|value| !value.is_empty()) {
        let candidate = PathBuf::from(raw);
        if candidate.is_absolute() {
            return Ok(candidate);
        }
        if candidate.components().count() > 1 {
            return std::path::absolute(&candidate)
                .with_context(|| format!("resolve executable path {}", candidate.display()));
        }
    }
    fallback_exe().context("find current Shaman executable")
}

/// Runs `shaman __wsl-keep`, exiting with [`WSL_KEEP_MANUAL_STOP_EXIT_CODE`]
/// once `last_stop` records a `Manual stop`.
pub async fn run_wsl_keep(
    mut config: ManagedClientConfig,
    arguments: WslKeepArguments,
) -> ExitCode {
    let mut err = io::stderr();
    let argv0 = std::env::args_os().next();
    let executable = match resolve_stable_executable(
        arguments.executable.as_deref(),
        argv0.as_deref(),
        std::env::current_exe,
    ) {
        Ok(executable) => executable,
        Err(error) => {
            let _ = writeln!(err, "Error: {error:#}");
            return ExitCode::FAILURE;
        }
    };
    config = config.with_server_executable(executable);
    if let Some(timeout_ms) = arguments.startup_timeout_ms {
        config = config.with_startup_timeout(Duration::from_millis(timeout_ms));
    }
    let mut timings = KeeperTimings::default();
    if let Some(interval_ms) = arguments.look_interval_ms {
        timings.look_interval = Duration::from_millis(interval_ms);
    }
    if let Some(backoff_ms) = arguments.max_launch_backoff_ms {
        timings.max_launch_backoff = Duration::from_millis(backoff_ms);
    }
    let _log_guard = logging::init(config.runtime(), logging::Role::Keeper)
        .inspect_err(|error| eprintln!("Could not open a log: {error:#}"))
        .ok();
    match keep_wsl_server(&config, timings).await {
        Ok(WslKeepOutcome::ManuallyStopped) => ExitCode::from(WSL_KEEP_MANUAL_STOP_EXIT_CODE),
        Err(error) => {
            let _ = writeln!(err, "Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// JSON payload read on stdin by `shaman __wsl-enable-serving` (never argv or logs).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslEnableServingInput {
    /// WSL distro name used with the active channel to allocate a stable vsock
    /// port in `0x5348_0000..=0x5348_FFFF`. Falls back to `WSL_DISTRO_NAME`
    /// when omitted.
    #[serde(default)]
    pub distro: Option<String>,
}

/// JSON payload written to stdout by `shaman __wsl-enable-serving`.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslEnableServingOutput {
    /// Stable 32-bit vsock port allocated or reused for this distro and channel.
    pub port: u32,
    /// WSL-only Invite string (secret — never written to logs).
    pub invite: InviteText,
    /// Ways encoded in `invite` (always `[Way::Wsl { port }]`).
    pub ways: Vec<Way>,
    /// Seconds until the Invite expires.
    pub expires_in_seconds: u64,
}

impl fmt::Debug for WslEnableServingOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WslEnableServingOutput")
            .field("port", &self.port)
            .field("invite", &self.invite)
            .field("ways", &self.ways)
            .field("expires_in_seconds", &self.expires_in_seconds)
            .finish()
    }
}

/// JSON payload read on stdin by `shaman __wsl-redeem` (never argv or logs).
#[derive(Clone, Deserialize, Serialize)]
pub struct WslRedeemInput {
    /// Windows WSL-only Invite string (secret — never logged or accepted in argv).
    pub invite: InviteText,
    /// Target Remote name inside WSL2 (defaults to `"windows"` when omitted).
    #[serde(default)]
    pub name: Option<String>,
    /// When true (or when `name` is omitted), append `-2`, `-3`, ... if the
    /// target Remote name is already in use by another Remote.
    #[serde(default)]
    pub suffix_on_collision: bool,
}

impl fmt::Debug for WslRedeemInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WslRedeemInput")
            .field("invite", &self.invite)
            .field("name", &self.name)
            .field("suffix_on_collision", &self.suffix_on_collision)
            .finish()
    }
}

/// Runs `shaman __wsl-enable-serving`, reading JSON parameters strictly from
/// stdin and writing the allocated vsock port and WSL-only Invite to stdout.
pub async fn run_wsl_enable_serving(config: ManagedClientConfig) -> ExitCode {
    let (mut input, mut out, mut err) = (io::stdin(), io::stdout(), io::stderr());
    match run_wsl_enable_serving_io(config, &mut input, &mut out).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if !crate::cli::said_identity_refusal(&error, &mut err) {
                let _ = writeln!(err, "Error: {error:#}");
            }
            ExitCode::FAILURE
        }
    }
}

async fn run_wsl_enable_serving_io(
    config: ManagedClientConfig,
    stdin: &mut dyn io::Read,
    stdout: &mut dyn io::Write,
) -> Result<()> {
    let payload: WslEnableServingInput = read_stdin_json(stdin, "WSL serving parameters")?;
    let distro = resolve_distro_name(
        payload.distro.as_deref(),
        std::env::var("WSL_DISTRO_NAME").ok().as_deref(),
    )?;
    let reached = ReachedServer::connect(config).await?;
    let enabled = reached
        .admin()
        .enable_wsl_serving(EnableWslServingRequest {
            distro: Some(distro),
            host_only: true,
        })
        .await?;
    let answer = reached
        .admin()
        .offer_invite(OfferInviteRequest {
            addresses: false,
            relays: InviteRelays::None,
            wsl: Some(true),
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            // The Windows machine runs this distro and could do anything in it
            // without Shaman, so it and its Agents are held to nothing here
            // (ADR-0106), while unattended setup never grants `network:read`
            // implicitly (#1290).
            grant: PeerGrantPreset::Full.unreviewed_grant().into(),
        })
        .await?;
    let offered = match answer {
        InviteOfferAnswer::Issued(offered) => offered,
        InviteOfferAnswer::Failed {
            message,
            identity_problem: Some(problem),
            ..
        } => {
            return Err(crate::protocol::SessionError {
                identity_problem: Some(problem),
                ..crate::protocol::SessionError::new(
                    crate::protocol::SessionErrorCode::ServingListenerFailed,
                    message,
                )
            }
            .into());
        }
        InviteOfferAnswer::Failed { message, .. } => bail!("{message}"),
        InviteOfferAnswer::NothingToOffer { why, .. } => {
            bail!("could not issue a WSL-only invite: {why:?}")
        }
        InviteOfferAnswer::RelayWithheld { why } => {
            bail!("could not issue a WSL-only invite: {why:?}")
        }
    };
    if offered.issued.ways.is_empty()
        || !offered
            .issued
            .ways
            .iter()
            .all(|way| matches!(way, Way::Wsl { .. }))
    {
        bail!("issued invite unexpectedly included non-WSL ways");
    }
    let output = WslEnableServingOutput {
        port: enabled.port,
        invite: offered.issued.invite,
        ways: offered.issued.ways,
        expires_in_seconds: offered.expires_in_seconds,
    };
    write_json_line(stdout, &output)
}

/// Runs `shaman __wsl-redeem`, reading the Windows Invite and target Remote
/// name strictly from stdin and redeeming it against the local Server over
/// `AF_VSOCK`.
pub async fn run_wsl_redeem(config: ManagedClientConfig) -> ExitCode {
    let (mut input, mut out, mut err) = (io::stdin(), io::stdout(), io::stderr());
    match run_wsl_redeem_io(config, &mut input, &mut out).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if !crate::cli::said_identity_refusal(&error, &mut err) {
                let _ = writeln!(err, "Error: {error:#}");
            }
            ExitCode::FAILURE
        }
    }
}

async fn run_wsl_redeem_io(
    config: ManagedClientConfig,
    stdin: &mut dyn io::Read,
    stdout: &mut dyn io::Write,
) -> Result<()> {
    let payload: WslRedeemInput = read_stdin_json(stdin, "WSL redeem parameters")?;
    let parsed = validate_wsl_only_invite(&payload.invite)?;
    let invite_fingerprint = parsed.server_pin.to_hex();
    let reached = ReachedServer::connect(config).await?;
    let existing_remotes = reached.admin().list_remotes().await?;
    let target_name = choose_wsl_redeem_name(
        payload.name.as_deref(),
        payload.suffix_on_collision,
        &invite_fingerprint,
        &existing_remotes,
    );
    if let Some(existing) = existing_remotes
        .into_iter()
        .find(|remote| remote.fingerprint == invite_fingerprint && remote.name == target_name)
    {
        if existing.ways == parsed.ways
            && let Ok(health) = reached.admin().probe_remote(&existing.name).await
            && health.status == RemoteStatus::Available
        {
            let mut active = existing;
            active.status = health.status;
            return write_json_line(stdout, &active);
        }
        // Existing pairing to the same Windows Server is stale (e.g., revoked
        // or vsock port changed): remove it so re-redemption can keep the same
        // Remote name idempotently.
        let _ = reached.admin().remove_remote(&existing.name).await;
    }
    let remote = reached
        .admin()
        .redeem_invite(RedeemInviteRequest {
            invite: payload.invite,
            name: Some(target_name),
            ways: Vec::new(),
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await?;
    write_json_line(stdout, &remote)
}

/// Reaches the Channel's Server: attaches directly if a Ready Server is already
/// running (without replacing it), or starts one via `ManagedClient::for_one_command`.
enum ReachedServer {
    Existing(Administration),
    Started(ManagedClient),
}

impl ReachedServer {
    async fn connect(config: ManagedClientConfig) -> Result<Self> {
        let (status, admin) = running_administration(&config).await?;
        if let (ServerStatus::Ready(_), Some(admin)) = (status, admin) {
            return Ok(Self::Existing(admin));
        }
        let (client, _) = ManagedClient::for_one_command(config).await?;
        Ok(Self::Started(client))
    }

    fn admin(&self) -> Administration {
        match self {
            Self::Existing(admin) => admin.clone(),
            Self::Started(client) => client.administration(),
        }
    }
}

/// Reads and deserializes a bounded JSON payload from `stdin` without ever
/// echoing raw stdin bytes in error messages (ADR-0008).
pub(crate) fn read_stdin_json<T: serde::de::DeserializeOwned>(
    stdin: &mut dyn io::Read,
    label: &str,
) -> Result<T> {
    let mut raw = Vec::new();
    let limit = MAX_HELPER_STDIN_BYTES + 1;
    stdin
        .take(limit)
        .read_to_end(&mut raw)
        .with_context(|| format!("read {label} from stdin"))?;
    if raw.len() as u64 > MAX_HELPER_STDIN_BYTES {
        bail!("{label} on stdin exceeds maximum size of {MAX_HELPER_STDIN_BYTES} bytes");
    }
    if raw.iter().all(u8::is_ascii_whitespace) {
        bail!("expected JSON {label} on stdin, got empty input");
    }
    // Never include `raw` or serde's value excerpts in error output so secrets
    // on stdin cannot leak to stderr or logs.
    serde_json::from_slice(&raw).map_err(|_| anyhow::anyhow!("invalid JSON {label} on stdin"))
}

/// Resolves the WSL distro name from the JSON payload or `WSL_DISTRO_NAME`.
pub(crate) fn resolve_distro_name(
    requested: Option<&str>,
    env_distro: Option<&str>,
) -> Result<String> {
    requested
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| env_distro.map(str::trim).filter(|value| !value.is_empty()))
        .map(str::to_owned)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "WSL distro name is required (provide `distro` in stdin JSON or set WSL_DISTRO_NAME)"
            )
        })
}

/// Verifies that `invite` parses as a valid Shaman Invite carrying only
/// `Way::Wsl` ways, never leaking the raw Invite text in error messages.
pub(crate) fn validate_wsl_only_invite(
    invite: &InviteText,
) -> Result<crate::pairing::ParsedInvite> {
    let parsed = crate::pairing::parse_invite(invite)
        .map_err(|failure| anyhow::anyhow!("invalid WSL invite: {}", failure.message))?;
    if parsed.ways.is_empty() || !parsed.ways.iter().all(|way| matches!(way, Way::Wsl { .. })) {
        bail!("WSL pair-back invite must contain only WSL ways");
    }
    Ok(parsed)
}

/// Resolves the target Remote name for `shaman __wsl-redeem`:
/// - Excludes any existing Remote whose `fingerprint` matches
///   `invite_fingerprint` when checking name collisions so idempotent re-runs
///   against the same Windows Server keep its existing name rather than
///   suffixing to `windows-2`.
/// - When `requested_name` is omitted or blank, reuses the existing same-key
///   Remote's name if already paired, otherwise picks `"windows"` suffixed
///   (`windows-2`, `windows-3`, ...) against other-key Remotes.
/// - When `requested_name` is given and `suffix_on_collision` is true,
///   suffixes only against Remotes with a different fingerprint.
pub(crate) fn choose_wsl_redeem_name(
    requested_name: Option<&str>,
    suffix_on_collision: bool,
    invite_fingerprint: &str,
    existing_remotes: &[Remote],
) -> String {
    let other_names: HashSet<String> = existing_remotes
        .iter()
        .filter(|remote| remote.fingerprint != invite_fingerprint)
        .map(|remote| remote.name.clone())
        .collect();
    match requested_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) if suffix_on_collision => choose_available_remote_name(name, &other_names),
        Some(name) => name.to_owned(),
        None => {
            if let Some(same_key) = existing_remotes
                .iter()
                .find(|remote| remote.fingerprint == invite_fingerprint)
            {
                return same_key.name.clone();
            }
            choose_available_remote_name(DEFAULT_WINDOWS_REMOTE_NAME, &other_names)
        }
    }
}

/// Picks `base` if unused in `existing`, otherwise `base-2`, `base-3`, ...
pub(crate) fn choose_available_remote_name(base: &str, existing: &HashSet<String>) -> String {
    if !existing.contains(base) {
        return base.to_owned();
    }
    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn write_json_line<T: Serialize>(stdout: &mut dyn io::Write, value: &T) -> Result<()> {
    let mut json = serde_json::to_string(value)?;
    json.push('\n');
    stdout.write_all(json.as_bytes())?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn resolve_stable_executable_prefers_explicit_then_path_argv0_over_fallback() {
        let root = if cfg!(windows) {
            PathBuf::from(r"C:\shaman")
        } else {
            PathBuf::from("/home/user/.local/bin")
        };
        let explicit = root.join("explicit-shaman");
        let argv_abs = root.join("shaman");
        let fallback_path = root.join("fallback-shaman");

        // 1. Explicit `--executable` wins.
        let resolved =
            resolve_stable_executable(Some(&explicit), Some(argv_abs.as_os_str()), || {
                unreachable!("fallback must not be called when explicit path is given")
            })
            .unwrap();
        assert_eq!(resolved, explicit);

        // 2. Absolute `argv[0]` wins without touching `/proc/self/exe` fallback.
        let resolved = resolve_stable_executable(None, Some(argv_abs.as_os_str()), || {
            unreachable!("fallback must not be called when argv[0] is absolute")
        })
        .unwrap();
        assert_eq!(resolved, argv_abs);

        // 3. Relative path with directory component resolves against cwd without fallback.
        let relative = Path::new("bin").join("shaman");
        let resolved = resolve_stable_executable(None, Some(relative.as_os_str()), || {
            unreachable!("fallback must not be called when argv[0] has a directory component")
        })
        .unwrap();
        assert!(resolved.is_absolute(), "{resolved:?}");
        assert!(resolved.ends_with(&relative), "{resolved:?}");

        // 4. Bare command name (`shaman`) falls back to `current_exe`.
        let resolved = resolve_stable_executable(None, Some(OsStr::new("shaman")), || {
            Ok(fallback_path.clone())
        })
        .unwrap();
        assert_eq!(resolved, fallback_path);
    }

    #[test]
    fn read_stdin_json_rejects_empty_oversized_and_malformed_without_leaking_secrets() {
        let mut empty = Cursor::new(b"   \n");
        let err = read_stdin_json::<WslRedeemInput>(&mut empty, "WSL redeem parameters")
            .unwrap_err()
            .to_string();
        assert!(err.contains("empty input"), "{err}");

        let secret = "shaman-super-secret-invite-token-999999";
        let malformed = format!("{{\"invite\":\"{secret}\"");
        let mut cursor = Cursor::new(malformed.as_bytes());
        let err = read_stdin_json::<WslRedeemInput>(&mut cursor, "WSL redeem parameters")
            .unwrap_err()
            .to_string();
        assert!(
            !err.contains(secret),
            "malformed JSON error must never echo stdin secrets: {err}"
        );

        let oversized = vec![b'a'; (MAX_HELPER_STDIN_BYTES as usize) + 16];
        let mut big = Cursor::new(oversized);
        let err = read_stdin_json::<WslEnableServingInput>(&mut big, "WSL serving parameters")
            .unwrap_err()
            .to_string();
        assert!(err.contains("exceeds maximum size"), "{err}");
    }

    #[test]
    fn debug_formatting_redacts_invite_secrets() {
        let secret = "shaman-invite-secret-do-not-log";
        let input = WslRedeemInput {
            invite: InviteText(secret.to_owned()),
            name: Some("windows".to_owned()),
            suffix_on_collision: false,
        };
        let output = WslEnableServingOutput {
            port: 0x5348_0001,
            invite: InviteText(secret.to_owned()),
            ways: vec![Way::Wsl { port: 0x5348_0001 }],
            expires_in_seconds: 300,
        };
        assert!(!format!("{input:?}").contains(secret));
        assert!(!format!("{output:?}").contains(secret));
    }

    #[test]
    fn resolve_distro_name_prefers_stdin_over_env_and_rejects_missing() {
        assert_eq!(
            resolve_distro_name(Some("Ubuntu-24.04"), Some("Debian")).unwrap(),
            "Ubuntu-24.04"
        );
        assert_eq!(
            resolve_distro_name(Some("   "), Some("Debian")).unwrap(),
            "Debian"
        );
        assert_eq!(resolve_distro_name(None, Some("Ubuntu")).unwrap(), "Ubuntu");
        assert!(resolve_distro_name(None, None).is_err());
        assert!(resolve_distro_name(Some(""), Some("  ")).is_err());
    }

    #[test]
    fn choose_available_remote_name_suffixes_collisions() {
        let mut existing = HashSet::new();
        assert_eq!(
            choose_available_remote_name("windows", &existing),
            "windows"
        );
        existing.insert("windows".to_owned());
        assert_eq!(
            choose_available_remote_name("windows", &existing),
            "windows-2"
        );
        existing.insert("windows-2".to_owned());
        assert_eq!(
            choose_available_remote_name("windows", &existing),
            "windows-3"
        );
    }

    #[test]
    fn choose_wsl_redeem_name_keeps_same_key_name_and_suffixes_different_key_collisions() {
        let remote = |name: &str, fingerprint: &str| Remote {
            edit_revision: Default::default(),
            name: name.to_owned(),
            fingerprint: fingerprint.to_owned(),
            ways: vec![Way::Wsl { port: 0x5349_0001 }],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        };
        let same_fp = "fp-windows-host";
        let other_fp = "fp-other-host";

        // Same Windows Server already paired as "windows": idempotent re-run
        // with `name: None` or `suffix_on_collision: true` keeps "windows".
        let existing_same = vec![remote("windows", same_fp)];
        assert_eq!(
            choose_wsl_redeem_name(None, false, same_fp, &existing_same),
            "windows"
        );
        assert_eq!(
            choose_wsl_redeem_name(Some("windows"), true, same_fp, &existing_same),
            "windows"
        );

        // Same Windows Server already paired under a custom or suffixed name:
        // omitted `name` reuses its existing name instead of creating a duplicate.
        let existing_suffixed = vec![remote("windows", other_fp), remote("windows-2", same_fp)];
        assert_eq!(
            choose_wsl_redeem_name(None, false, same_fp, &existing_suffixed),
            "windows-2"
        );

        // Different server owns "windows": suffixes to "windows-2".
        let existing_other = vec![remote("windows", other_fp)];
        assert_eq!(
            choose_wsl_redeem_name(None, false, same_fp, &existing_other),
            "windows-2"
        );
        assert_eq!(
            choose_wsl_redeem_name(Some("windows"), true, same_fp, &existing_other),
            "windows-2"
        );
        // Explicit name without `suffix_on_collision` stays as requested.
        assert_eq!(
            choose_wsl_redeem_name(Some("windows"), false, same_fp, &existing_other),
            "windows"
        );
    }

    #[test]
    fn collect_build_info_populates_all_required_fields() {
        let info = collect_build_info().unwrap();
        assert!(!info.version.is_empty());
        assert_eq!(info.protocol_version, PROTOCOL_VERSION);
        assert_eq!(info.protocol_floor, PROTOCOL_FLOOR);
        assert!(!info.build_identity.is_empty());
        assert_eq!(info.wsl_vsock, cfg!(any(target_os = "linux", windows)));
        assert!(info.canonical_exe.is_absolute(), "{:?}", info.canonical_exe);
        let json = serde_json::to_value(&info).unwrap();
        for key in [
            "version",
            "protocol_version",
            "protocol_floor",
            "build_identity",
            "release_track",
            "wsl_vsock",
            "canonical_exe",
            "update_eligibility",
        ] {
            assert!(json.get(key).is_some(), "missing key `{key}` in {json}");
        }
    }
}
