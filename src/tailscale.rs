//! Passive local Tailscale status collection and live-socket address matching
//! (`#1288`, `#1245`, `#1247`).
//!
//! Design invariants:
//! - Strictly passive: reads local installed Tailscale status under existing
//!   permissions (`tailscale status --json`). Never prompts, elevates, pings,
//!   runs `netcheck`, calls `WhoIs`, or triggers recovery.
//! - Shared and bounded independently of network map visibility: opening or
//!   closing map windows never starts a command, lookup, or prompt.
//! - Minimal data retention: raw JSON, peer names, hostnames, DNS names,
//!   profiles, keys, endpoints, and unrelated peer inventory are discarded
//!   immediately upon parsing. Only a unique-IP lookup table and a SHA-256
//!   profile fingerprint are kept in memory for the sample's TTL.
//! - Strict invalidation: cleared immediately on opt-out, wake/roam, profile
//!   change, stale TTL expiry, or failed refresh. Late callbacks from an
//!   earlier generation are rejected.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    net::IpAddr,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ring::digest::{Context as Sha256Context, SHA256};
use serde::Deserialize;
use tokio::sync::watch;

use crate::protocol::{
    DEFAULT_TAILSCALE_SAMPLE_TTL, LiveConnectionWithSocket, ServingPathKind, TailscaleAddressMatch,
    TailscaleStatusStanding,
};

/// Default timeout for a single passive `tailscale status --json` invocation.
pub const DEFAULT_TAILSCALE_CLI_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum bytes accepted from `tailscale status --json` stdout (2 MiB).
pub const MAX_TAILSCALE_STATUS_BYTES: usize = 2 * 1024 * 1024;

/// Failure classification from reading local Tailscale status.
/// Never carries raw stderr, hostnames, IPs, or user/profile strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TailscaleStatusReadError {
    /// Tailscale is not installed, not running, signed out, or unsupported.
    Absent,
    /// Local status access was explicitly denied under existing permissions.
    Denied,
    /// Transient read failure (timeout, oversized output, malformed JSON, I/O).
    Failed,
}

/// Asynchronous provider for local Tailscale `status --json` text.
/// Production uses [`SystemTailscaleProvider`]; tests inject a deterministic
/// stand-in via `ServerTimings`.
pub trait TailscaleStatusProvider: Send + Sync {
    fn read_status(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<String, TailscaleStatusReadError>> + Send + '_>>;
}

/// Platform-native trusted local Tailscale CLI status reader (`#1288`).
/// Uses existing user permissions only, never prompts or elevates, and bounds
/// both wall-clock time and stdout size.
#[derive(Clone, Debug)]
pub struct SystemTailscaleProvider {
    timeout: Duration,
    max_bytes: usize,
}

impl Default for SystemTailscaleProvider {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TAILSCALE_CLI_TIMEOUT,
            max_bytes: MAX_TAILSCALE_STATUS_BYTES,
        }
    }
}

impl SystemTailscaleProvider {
    pub fn new(timeout: Duration, max_bytes: usize) -> Self {
        Self { timeout, max_bytes }
    }

    fn discover_executable() -> Option<PathBuf> {
        discover_trusted_tailscale_executable()
    }
}

impl TailscaleStatusProvider for SystemTailscaleProvider {
    fn read_status(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<String, TailscaleStatusReadError>> + Send + '_>> {
        let timeout = self.timeout;
        let max_bytes = self.max_bytes;
        Box::pin(async move {
            let Some(exe) = Self::discover_executable() else {
                return Err(TailscaleStatusReadError::Absent);
            };
            run_tailscale_status_command(&exe, timeout, max_bytes).await
        })
    }
}

#[cfg(target_os = "macos")]
fn trusted_candidate_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
        PathBuf::from("/opt/homebrew/bin/tailscale"),
        PathBuf::from("/usr/local/bin/tailscale"),
    ]
}

#[cfg(target_os = "linux")]
fn trusted_candidate_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/usr/bin/tailscale"),
        PathBuf::from("/usr/local/bin/tailscale"),
    ]
}

#[cfg(target_os = "windows")]
fn trusted_candidate_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(env_key) {
            let mut p = PathBuf::from(base);
            p.push("Tailscale");
            p.push("tailscale.exe");
            paths.push(p);
        }
    }
    paths
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn trusted_candidate_paths() -> Vec<PathBuf> {
    Vec::new()
}

fn is_executable_file(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn discover_trusted_tailscale_executable() -> Option<PathBuf> {
    for candidate in trusted_candidate_paths() {
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    // Fall back to verified executable on PATH (never shells out).
    let bin_name = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

async fn run_tailscale_status_command(
    exe: &std::path::Path,
    timeout: Duration,
    max_bytes: usize,
) -> Result<String, TailscaleStatusReadError> {
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    let mut cmd = Command::new(exe);
    cmd.args(["status", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return Err(match err.kind() {
                std::io::ErrorKind::NotFound => TailscaleStatusReadError::Absent,
                std::io::ErrorKind::PermissionDenied => TailscaleStatusReadError::Denied,
                _ => TailscaleStatusReadError::Failed,
            });
        }
    };

    let Some(stdout) = child.stdout.take() else {
        return Err(TailscaleStatusReadError::Failed);
    };
    let Some(stderr) = child.stderr.take() else {
        return Err(TailscaleStatusReadError::Failed);
    };

    let read_fut = async {
        let cap = max_bytes.saturating_add(1) as u64;
        let mut out_reader = stdout.take(cap);
        let mut err_reader = stderr.take(8 * 1024);
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let (out_res, err_res, status_res) = tokio::join!(
            out_reader.read_to_end(&mut out_buf),
            err_reader.read_to_end(&mut err_buf),
            child.wait()
        );
        out_res.map_err(|_| TailscaleStatusReadError::Failed)?;
        let _ = err_res;
        let status = status_res.map_err(|_| TailscaleStatusReadError::Failed)?;

        if out_buf.len() > max_bytes {
            return Err(TailscaleStatusReadError::Failed);
        }
        if !status.success() {
            let err_text = String::from_utf8_lossy(&err_buf);
            return Err(classify_cli_stderr(&err_text));
        }
        String::from_utf8(out_buf).map_err(|_| TailscaleStatusReadError::Failed)
    };

    match tokio::time::timeout(timeout, read_fut).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill().await;
            Err(TailscaleStatusReadError::Failed)
        }
    }
}

fn classify_cli_stderr(stderr: &str) -> TailscaleStatusReadError {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("access is denied")
        || lower.contains("access denied")
        || lower.contains("operation not permitted")
        || lower.contains("eacces")
        || lower.contains("eperm")
    {
        TailscaleStatusReadError::Denied
    } else if lower.contains("not running")
        || lower.contains("is stopped")
        || lower.contains("logged out")
        || lower.contains("needs login")
        || lower.contains("failed to connect to local tailscaled")
        || lower.contains("no such file or directory")
        || lower.contains("cannot find the file specified")
    {
        TailscaleStatusReadError::Absent
    } else {
        TailscaleStatusReadError::Failed
    }
}

/// Normalizes an IP address, unwrapping IPv4-mapped IPv6 (`::ffff:a.b.c.d`) to
/// its canonical IPv4 form as Shaman already does for direct addresses.
pub fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MatchCardinality {
    Unique,
    Ambiguous,
}

#[derive(Debug)]
struct ParsedTailscaleSnapshot {
    profile_hash: [u8; 32],
    /// Unique peer IPs that matched a current live connection socket at ingest
    /// time. Unrelated tailnet peer IPs are discarded immediately and never
    /// retained in memory (`#1288`).
    matched_ips: HashSet<IpAddr>,
}

#[derive(Deserialize)]
struct RawTailscaleStatus {
    #[serde(rename = "BackendState", default)]
    backend_state: Option<String>,
    #[serde(rename = "CurrentTailnet", default)]
    current_tailnet: Option<RawCurrentTailnet>,
    #[serde(rename = "Self", default)]
    self_node: Option<RawNode>,
    #[serde(rename = "Peer", default)]
    peers: Option<HashMap<String, RawNode>>,
}

#[derive(Deserialize)]
struct RawCurrentTailnet {
    #[serde(rename = "Name", default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct RawNode {
    #[serde(rename = "ID", default)]
    id: Option<String>,
    #[serde(rename = "PublicKey", default)]
    public_key: Option<String>,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Option<Vec<String>>,
}

/// Parses `tailscale status --json` against the current live socket IP set and
/// immediately discards all raw peer inventory, names, hostnames, users, keys,
/// profile strings, and unrelated peer IPs (`#1288`).
///
/// Ambiguity is still checked across the entire peer table and `Self` so two
/// peers sharing an IP never falsely match.
fn parse_tailscale_status_json(
    raw_json: &str,
    live_socket_ips: &HashSet<IpAddr>,
) -> Result<ParsedTailscaleSnapshot, TailscaleStatusReadError> {
    let parsed: RawTailscaleStatus =
        serde_json::from_str(raw_json).map_err(|_| TailscaleStatusReadError::Failed)?;

    match parsed.backend_state.as_deref() {
        Some("Running") => {}
        Some(_) | None => return Err(TailscaleStatusReadError::Absent),
    }

    let mut self_ips: Vec<IpAddr> = parsed
        .self_node
        .as_ref()
        .and_then(|s| s.tailscale_ips.as_ref())
        .into_iter()
        .flatten()
        .filter_map(|raw| raw.parse::<IpAddr>().ok().map(normalize_ip))
        .collect();
    self_ips.sort();
    self_ips.dedup();
    let self_ip_set: HashSet<IpAddr> = self_ips.iter().copied().collect();

    // Compute an opaque profile fingerprint so profile switches invalidate
    // earlier matches without retaining any profile or tailnet name in memory.
    let mut hasher = Sha256Context::new(&SHA256);
    if let Some(tailnet) = parsed
        .current_tailnet
        .as_ref()
        .and_then(|t| t.name.as_deref())
    {
        hasher.update(tailnet.as_bytes());
    }
    hasher.update(&[0]);
    if let Some(self_id) = parsed.self_node.as_ref().and_then(|s| s.id.as_deref()) {
        hasher.update(self_id.as_bytes());
    }
    hasher.update(&[0]);
    if let Some(pk) = parsed
        .self_node
        .as_ref()
        .and_then(|s| s.public_key.as_deref())
    {
        hasher.update(pk.as_bytes());
    }
    hasher.update(&[0]);
    for ip in &self_ips {
        hasher.update(ip.to_string().as_bytes());
        hasher.update(&[0]);
    }
    let digest = hasher.finish();
    let mut profile_hash = [0u8; 32];
    profile_hash.copy_from_slice(digest.as_ref());

    let mut peer_ips: HashMap<IpAddr, MatchCardinality> = HashMap::new();
    if let Some(peers) = parsed.peers {
        for (_key, peer) in peers {
            let mut this_peer_ips = HashSet::new();
            for raw in peer.tailscale_ips.into_iter().flatten() {
                if let Ok(ip) = raw.parse::<IpAddr>() {
                    this_peer_ips.insert(normalize_ip(ip));
                }
            }
            for ip in this_peer_ips {
                if self_ip_set.contains(&ip) {
                    peer_ips.insert(ip, MatchCardinality::Ambiguous);
                } else {
                    peer_ips
                        .entry(ip)
                        .and_modify(|c| *c = MatchCardinality::Ambiguous)
                        .or_insert(MatchCardinality::Unique);
                }
            }
        }
    }

    let matched_ips: HashSet<IpAddr> = peer_ips
        .into_iter()
        .filter_map(|(ip, card)| {
            (card == MatchCardinality::Unique && live_socket_ips.contains(&ip)).then_some(ip)
        })
        .collect();

    Ok(ParsedTailscaleSnapshot {
        profile_hash,
        matched_ips,
    })
}

struct AcceptedSample {
    fetched_at: Instant,
    profile_hash: [u8; 32],
    matched_ips: HashSet<IpAddr>,
}

struct ObserverState {
    enabled: bool,
    generation: u64,
    standing: TailscaleStatusStanding,
    sample: Option<AcceptedSample>,
}

/// Shared, bounded passive Tailscale status observer owned by the Server
/// (`#1288`).
///
/// Correlates live connection sockets against the latest fresh local Tailscale
/// status sample without starting any command, lookup, or prompt when a map
/// opens.
pub struct TailscaleObserver {
    state: Mutex<ObserverState>,
    changes: watch::Sender<u64>,
    ttl: Duration,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
}

impl TailscaleObserver {
    pub fn new(enabled: bool) -> Self {
        Self::with_ttl_and_clock(
            enabled,
            DEFAULT_TAILSCALE_SAMPLE_TTL,
            Arc::new(Instant::now),
        )
    }

    pub fn with_ttl_and_clock(
        enabled: bool,
        ttl: Duration,
        clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        let standing = if enabled {
            TailscaleStatusStanding::Unavailable
        } else {
            TailscaleStatusStanding::Disabled
        };
        Self {
            state: Mutex::new(ObserverState {
                enabled,
                generation: 1,
                standing,
                sample: None,
            }),
            changes: watch::Sender::new(0),
            ttl,
            clock,
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub fn is_enabled(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).enabled
    }

    pub fn ttl_ms(&self) -> u64 {
        self.ttl.as_millis().min(u128::from(u64::MAX)) as u64
    }

    fn notify(&self) {
        self.changes.send_modify(|seq| *seq = seq.wrapping_add(1));
    }

    /// Applies the desktop `networkMap.tailscale` setting. Switching off
    /// immediately clears cached peer IPs, invalidates any in-flight refresh,
    /// and notifies open maps so derived labels disappear at once (`#1288`).
    pub fn set_enabled(&self, enabled: bool) {
        let changed = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.enabled == enabled {
                false
            } else {
                state.enabled = enabled;
                state.generation = state.generation.wrapping_add(1);
                state.sample = None;
                state.standing = if enabled {
                    TailscaleStatusStanding::Unavailable
                } else {
                    TailscaleStatusStanding::Disabled
                };
                true
            }
        };
        if changed {
            self.notify();
        }
    }

    /// Invalidates cached Tailscale evidence on system wake or network change,
    /// rejecting any in-flight refresh from before the event (`#1288`).
    pub fn invalidate_on_wake_or_roam(&self) {
        let changed = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.generation = state.generation.wrapping_add(1);
            let had_sample = state.sample.take().is_some();
            if !state.enabled {
                false
            } else if had_sample || state.standing == TailscaleStatusStanding::Available {
                state.standing = TailscaleStatusStanding::Stale;
                true
            } else {
                false
            }
        };
        if changed {
            self.notify();
        }
    }

    /// Begins a bounded refresh attempt if enabled, returning a monotonic
    /// generation token that must match when [`Self::finish_refresh`] lands.
    pub fn begin_refresh(&self) -> Option<u64> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.enabled {
            return None;
        }
        state.generation = state.generation.wrapping_add(1);
        Some(state.generation)
    }

    /// Lands a refresh result if and only if `token` matches the current
    /// generation and the integration is still enabled. Unrelated peer IPs not
    /// present in `live_socket_ips` are discarded immediately before storage.
    /// Late callbacks from an earlier generation (e.g., before opt-out, wake,
    /// or a newer refresh) are silently rejected (`#1288`).
    pub fn finish_refresh(
        &self,
        token: u64,
        result: Result<String, TailscaleStatusReadError>,
        live_socket_ips: &HashSet<IpAddr>,
    ) -> bool {
        let now = (self.clock)();
        let normalized_live: HashSet<IpAddr> =
            live_socket_ips.iter().copied().map(normalize_ip).collect();
        let parsed = result.and_then(|json| parse_tailscale_status_json(&json, &normalized_live));
        let changed = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.enabled || state.generation != token {
                return false;
            }
            match parsed {
                Ok(snapshot) => {
                    let prev_standing = state.standing;
                    let prev_hash = state.sample.as_ref().map(|s| s.profile_hash);
                    let prev_ips = state.sample.as_ref().map(|s| &s.matched_ips);
                    let content_changed = prev_standing != TailscaleStatusStanding::Available
                        || prev_hash != Some(snapshot.profile_hash)
                        || prev_ips != Some(&snapshot.matched_ips);
                    state.standing = TailscaleStatusStanding::Available;
                    state.sample = Some(AcceptedSample {
                        fetched_at: now,
                        profile_hash: snapshot.profile_hash,
                        matched_ips: snapshot.matched_ips,
                    });
                    content_changed
                }
                Err(TailscaleStatusReadError::Absent) => {
                    let changed = state.standing != TailscaleStatusStanding::Unavailable
                        || state.sample.is_some();
                    state.standing = TailscaleStatusStanding::Unavailable;
                    state.sample = None;
                    changed
                }
                Err(TailscaleStatusReadError::Denied) => {
                    let changed =
                        state.standing != TailscaleStatusStanding::Denied || state.sample.is_some();
                    state.standing = TailscaleStatusStanding::Denied;
                    state.sample = None;
                    changed
                }
                Err(TailscaleStatusReadError::Failed) => {
                    let had_sample = state.sample.take().is_some();
                    let next_standing = if had_sample
                        || state.standing == TailscaleStatusStanding::Available
                        || state.standing == TailscaleStatusStanding::Stale
                    {
                        TailscaleStatusStanding::Stale
                    } else {
                        TailscaleStatusStanding::Unavailable
                    };
                    let changed = had_sample || state.standing != next_standing;
                    state.standing = next_standing;
                    changed
                }
            }
        };
        if changed {
            self.notify();
        }
        true
    }

    /// Runs one bounded refresh against `provider` if enabled, filtering
    /// unrelated peer IPs against `live_socket_ips` immediately upon ingest.
    pub async fn refresh_once(
        &self,
        provider: &dyn TailscaleStatusProvider,
        live_socket_ips: impl Fn() -> HashSet<IpAddr>,
    ) {
        let Some(token) = self.begin_refresh() else {
            return;
        };
        let result = provider.read_status().await;
        let current_live = live_socket_ips();
        self.finish_refresh(token, result, &current_live);
    }

    fn clear_matches(connections: &mut [LiveConnectionWithSocket]) {
        for entry in connections.iter_mut() {
            if let Some(primary) = &mut entry.record.primary {
                primary.tailscale_match = None;
            }
        }
    }

    /// Correlates each live connection's actual current socket address against
    /// the current fresh Tailscale status sample.
    ///
    /// Rules enforced (`#1288`):
    /// - Opt-out (`Disabled`), absent (`Unavailable`), `Denied`, or expired
    ///   (`Stale`) samples never produce a match.
    /// - Saved addresses, interfaces, or `100.64.0.0/10` / `fd7a:115c:a1e0::/48`
    ///   prefixes alone never match; an actual live socket `SocketAddr` must
    ///   uniquely match one peer in the current active profile.
    /// - WSL and unknown paths never match.
    /// - Relay paths set `relay_local_leg_only = true` so the match applies
    ///   strictly to the observed local leg to the Shaman relay.
    pub fn correlate_connections(
        &self,
        connections: &mut [LiveConnectionWithSocket],
    ) -> (TailscaleStatusStanding, Option<u64>) {
        Self::clear_matches(connections);
        let now = (self.clock)();
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.enabled {
            return (TailscaleStatusStanding::Disabled, None);
        }

        let Some(sample) = &state.sample else {
            return (state.standing, None);
        };

        let elapsed = now.saturating_duration_since(sample.fetched_at);
        let age_ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
        if elapsed > self.ttl {
            return (TailscaleStatusStanding::Stale, Some(age_ms));
        }

        for entry in connections.iter_mut() {
            let Some(primary) = &mut entry.record.primary else {
                continue;
            };
            if matches!(
                primary.kind,
                ServingPathKind::DirectWsl | ServingPathKind::Unknown
            ) {
                continue;
            }
            let Some(addr) = entry.remote_addr else {
                continue;
            };
            let ip = normalize_ip(addr.ip());
            if sample.matched_ips.contains(&ip) {
                primary.tailscale_match = Some(TailscaleAddressMatch {
                    sample_age_ms: age_ms,
                    relay_local_leg_only: primary.kind.is_relay(),
                });
            }
        }

        (TailscaleStatusStanding::Available, Some(age_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, LiveConnectionRecord,
        PathInstance,
    };
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn synthetic_status_json(tailnet: &str, self_id: &str, peers: &[(&str, &[&str])]) -> String {
        let mut peer_entries = Vec::new();
        for (i, (name, ips)) in peers.iter().enumerate() {
            let ip_list: Vec<String> = ips.iter().map(|ip| format!("\"{ip}\"")).collect();
            peer_entries.push(format!(
                "\"nodekey:secret-{i}\": {{\"ID\": \"peer-{i}\", \"HostName\": \"{name}\", \"DNSName\": \"{name}.{tailnet}.\", \"TailscaleIPs\": [{}]}}",
                ip_list.join(",")
            ));
        }
        format!(
            r#"{{
                "BackendState": "Running",
                "CurrentTailnet": {{"Name": "{tailnet}"}},
                "Self": {{"ID": "{self_id}", "PublicKey": "nodekey:self-{self_id}", "TailscaleIPs": ["100.64.0.1"]}},
                "Peer": {{{}}}
            }}"#,
            peer_entries.join(",")
        )
    }

    fn live_conn(
        id: &str,
        kind: ServingPathKind,
        remote_addr: Option<SocketAddr>,
    ) -> LiveConnectionWithSocket {
        LiveConnectionWithSocket {
            record: LiveConnectionRecord {
                connection_id: id.to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: "a".repeat(64),
                remote_alias: Some("studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(format!("path-{id}"), kind)),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            },
            remote_addr,
        }
    }

    fn socket_ip_set(conns: &[LiveConnectionWithSocket]) -> HashSet<IpAddr> {
        conns
            .iter()
            .filter_map(|c| c.remote_addr.map(|a| normalize_ip(a.ip())))
            .collect()
    }

    #[test]
    fn correlates_unique_live_socket_discards_unrelated_inventory_and_rejects_ambiguous_prefix_or_wsl()
     {
        let base = Instant::now();
        let now_ms = Arc::new(AtomicU64::new(0));
        let now_clock = Arc::clone(&now_ms);
        let observer = TailscaleObserver::with_ttl_and_clock(
            true,
            Duration::from_secs(30),
            Arc::new(move || base + Duration::from_millis(now_clock.load(Ordering::Acquire))),
        );

        let mut conns = vec![
            // Direct QUIC to unique Tailscale IPv4 peer -> matches.
            live_conn(
                "c1",
                ServingPathKind::DirectQuic,
                Some("100.80.0.9:7777".parse().unwrap()),
            ),
            // Direct TCP to IPv4-mapped IPv6 of same unique peer -> matches.
            live_conn(
                "c2",
                ServingPathKind::DirectTcp,
                Some("[::ffff:100.80.0.9]:7777".parse().unwrap()),
            ),
            // Relay QUIC whose local leg socket matches a Tailscale peer -> matches local leg only.
            live_conn(
                "c3",
                ServingPathKind::RelayQuic,
                Some("[fd7a:115c:a1e0::9]:443".parse().unwrap()),
            ),
            // Ambiguous IP claimed by two peers -> no match.
            live_conn(
                "c4",
                ServingPathKind::DirectQuic,
                Some("100.80.0.50:7777".parse().unwrap()),
            ),
            // Unmatched CGNAT 100.64.0.0/10 address -> prefix alone never matches.
            live_conn(
                "c5",
                ServingPathKind::DirectQuic,
                Some("100.80.0.200:7777".parse().unwrap()),
            ),
            // No live socket (saved address only) -> never matches.
            live_conn("c6", ServingPathKind::DirectQuic, None),
            // WSL path -> never matches host Tailscale peer.
            live_conn(
                "c7",
                ServingPathKind::DirectWsl,
                Some("100.80.0.9:7777".parse().unwrap()),
            ),
        ];

        let json = synthetic_status_json(
            "example.ts.net",
            "self-1",
            &[
                ("studio-secret-name", &["100.80.0.9", "fd7a:115c:a1e0::9"]),
                ("dup-a", &["100.80.0.50"]),
                ("dup-b", &["100.80.0.50"]),
                ("unrelated-nas", &["100.80.0.99"]),
            ],
        );
        let live_ips = socket_ip_set(&conns);
        let tok = observer.begin_refresh().unwrap();
        assert!(observer.finish_refresh(tok, Ok(json), &live_ips));

        // Unrelated tailnet peer IPs and ambiguous IPs must NEVER be retained in memory (#1288).
        {
            let state = observer.state.lock().unwrap();
            let sample = state.sample.as_ref().expect("sample stored");
            assert!(
                sample
                    .matched_ips
                    .contains(&"100.80.0.9".parse::<IpAddr>().unwrap())
            );
            assert!(
                sample
                    .matched_ips
                    .contains(&"fd7a:115c:a1e0::9".parse::<IpAddr>().unwrap())
            );
            assert!(
                !sample
                    .matched_ips
                    .contains(&"100.80.0.99".parse::<IpAddr>().unwrap()),
                "unrelated tailnet peer IP must be discarded immediately upon ingest"
            );
            assert!(
                !sample
                    .matched_ips
                    .contains(&"100.80.0.50".parse::<IpAddr>().unwrap()),
                "ambiguous peer IP must never be retained"
            );
            assert_eq!(sample.matched_ips.len(), 2);
        }

        now_ms.store(3_000, Ordering::Release);

        let (standing, age) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Available);
        assert_eq!(age, Some(3_000));

        assert_eq!(
            conns[0].record.primary.as_ref().unwrap().tailscale_match,
            Some(TailscaleAddressMatch {
                sample_age_ms: 3_000,
                relay_local_leg_only: false,
            })
        );
        assert_eq!(
            conns[1].record.primary.as_ref().unwrap().tailscale_match,
            Some(TailscaleAddressMatch {
                sample_age_ms: 3_000,
                relay_local_leg_only: false,
            })
        );
        assert_eq!(
            conns[2].record.primary.as_ref().unwrap().tailscale_match,
            Some(TailscaleAddressMatch {
                sample_age_ms: 3_000,
                relay_local_leg_only: true,
            })
        );
        assert!(
            conns[3]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );
        assert!(
            conns[4]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );
        assert!(
            conns[5]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );
        assert!(
            conns[6]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );

        // Serialized connection records contain zero Tailscale peer names, IPs, or tailnet names.
        let serialized =
            serde_json::to_string(&conns.iter().map(|c| &c.record).collect::<Vec<_>>()).unwrap();
        assert!(!serialized.contains("studio-secret-name"));
        assert!(!serialized.contains("unrelated-nas"));
        assert!(!serialized.contains("example.ts.net"));
        assert!(!serialized.contains("100.80.0."));
        assert!(!serialized.contains("fd7a:115c"));
    }

    #[test]
    fn invalidates_on_opt_out_wake_profile_change_stale_ttl_and_rejects_late_callbacks() {
        let base = Instant::now();
        let now_ms = Arc::new(AtomicU64::new(0));
        let now_clock = Arc::clone(&now_ms);
        let observer = TailscaleObserver::with_ttl_and_clock(
            true,
            Duration::from_secs(30),
            Arc::new(move || base + Duration::from_millis(now_clock.load(Ordering::Acquire))),
        );

        let mut conns = vec![live_conn(
            "c1",
            ServingPathKind::DirectQuic,
            Some("100.80.0.9:7777".parse().unwrap()),
        )];
        let live_ips = socket_ip_set(&conns);

        let profile_a =
            synthetic_status_json("corp-a.ts.net", "self-a", &[("studio", &["100.80.0.9"])]);
        let late_token = observer.begin_refresh().unwrap();
        // Newer refresh supersedes late_token.
        let tok1 = observer.begin_refresh().unwrap();
        assert!(observer.finish_refresh(tok1, Ok(profile_a.clone()), &live_ips));
        // Late callback from earlier generation is rejected.
        assert!(!observer.finish_refresh(
            late_token,
            Err(TailscaleStatusReadError::Denied),
            &live_ips,
        ));

        let (standing, _) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Available);
        assert!(
            conns[0]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_some()
        );

        // TTL expiry -> Stale, match cleared.
        now_ms.store(31_000, Ordering::Release);
        let (standing, _) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Stale);
        assert!(
            conns[0]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );

        // Profile change to profile_b (without 100.80.0.9) -> old match cleared.
        let profile_b =
            synthetic_status_json("personal-b.ts.net", "self-b", &[("home", &["100.80.0.10"])]);
        let tok2 = observer.begin_refresh().unwrap();
        assert!(observer.finish_refresh(tok2, Ok(profile_b), &live_ips));
        let (standing, _) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Available);
        assert!(
            conns[0]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );

        // Wake/roam invalidates in-flight refresh and clears sample.
        let tok_pre_wake = observer.begin_refresh().unwrap();
        observer.invalidate_on_wake_or_roam();
        assert!(!observer.finish_refresh(tok_pre_wake, Ok(profile_a.clone()), &live_ips));
        let (standing, _) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Stale);

        // Opt-out mid-view clears sample, stops new refreshes, rejects late callbacks.
        let tok_fresh = observer.begin_refresh().unwrap();
        assert!(observer.finish_refresh(tok_fresh, Ok(profile_a.clone()), &live_ips));
        let tok_in_flight = observer.begin_refresh().unwrap();
        observer.set_enabled(false);
        assert!(observer.begin_refresh().is_none());
        assert!(!observer.finish_refresh(tok_in_flight, Ok(profile_a), &live_ips));
        let (standing, _) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Disabled);
        assert!(
            conns[0]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );
    }

    #[test]
    fn distinguishes_absent_signed_out_and_permission_denied() {
        let observer = TailscaleObserver::new(true);
        let mut conns = vec![live_conn(
            "c1",
            ServingPathKind::DirectQuic,
            Some("100.80.0.9:7777".parse().unwrap()),
        )];
        let live_ips = socket_ip_set(&conns);

        // Denied -> TailscaleStatusStanding::Denied.
        let tok = observer.begin_refresh().unwrap();
        observer.finish_refresh(tok, Err(TailscaleStatusReadError::Denied), &live_ips);
        let (standing, _) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Denied);
        assert!(
            conns[0]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );

        // Signed out (`NeedsLogin`) -> Unavailable.
        let tok = observer.begin_refresh().unwrap();
        observer.finish_refresh(
            tok,
            Ok(r#"{"BackendState":"NeedsLogin","Peer":{}}"#.to_owned()),
            &live_ips,
        );
        let (standing, _) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Unavailable);

        // Absent -> Unavailable.
        let tok = observer.begin_refresh().unwrap();
        observer.finish_refresh(tok, Err(TailscaleStatusReadError::Absent), &live_ips);
        let (standing, _) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Unavailable);
    }

    #[test]
    fn classifies_cli_stderr_across_platforms() {
        assert_eq!(
            classify_cli_stderr("failed to connect to local tailscaled: permission denied"),
            TailscaleStatusReadError::Denied
        );
        assert_eq!(
            classify_cli_stderr("Access is denied."),
            TailscaleStatusReadError::Denied
        );
        assert_eq!(
            classify_cli_stderr("Tailscale is stopped."),
            TailscaleStatusReadError::Absent
        );
        assert_eq!(
            classify_cli_stderr("failed to connect to local tailscaled"),
            TailscaleStatusReadError::Absent
        );
        assert_eq!(
            classify_cli_stderr("unexpected transport timeout"),
            TailscaleStatusReadError::Failed
        );
    }
}
