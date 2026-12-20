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
    net::{IpAddr, Ipv4Addr},
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ring::digest::{Context as Sha256Context, SHA256};
use serde::{Deserialize, Deserializer};
use tokio::sync::watch;

use crate::protocol::{
    DEFAULT_TAILSCALE_SAMPLE_TTL, LiveConnectionWithSocket, ServingPathKind, TailscaleAddressMatch,
    TailscaleAttribution, TailscalePeerCarrier, TailscaleRouteKind, TailscaleStatusStanding,
};

/// Default timeout for a single passive `tailscale status --json` invocation.
pub const DEFAULT_TAILSCALE_CLI_TIMEOUT: Duration = Duration::from_secs(2);

/// Default timeout for a single passive OS route lookup (`#1289`).
pub const DEFAULT_TAILSCALE_ROUTE_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum bytes accepted from `tailscale status --json` stdout (2 MiB).
pub const MAX_TAILSCALE_STATUS_BYTES: usize = 2 * 1024 * 1024;

/// Maximum bytes accepted from a passive OS route lookup (64 KiB).
pub const MAX_TAILSCALE_ROUTE_BYTES: usize = 64 * 1024;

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

/// Result of passively inspecting the local OS routing table and tunnel
/// interfaces for a live socket destination (`#1289`).
///
/// Strictly read-only, bounded, and free of interface names, IP addresses, or
/// raw OS error strings in any persisted or exported state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalRouteCorroboration {
    /// Local OS route for `remote_ip` resolves to the same local network
    /// interface that currently owns one of `Self.TailscaleIPs`.
    MatchesTailscaleTunnel,
    /// Local OS route for `remote_ip` resolves to a different (non-Tailscale)
    /// interface (e.g. a physical LAN interface or another gateway).
    ConflictsWithTailscaleTunnel,
    /// Route or tunnel interface could not be determined passively.
    Unavailable,
}

/// Asynchronous provider for passive local OS tunnel/route corroboration
/// (`#1289`). Production uses [`SystemTailscaleRouteInspector`]; tests inject
/// a deterministic stand-in via `ServerTimings`.
pub trait TailscaleRouteInspector: Send + Sync {
    fn inspect_route(
        &self,
        remote_ip: IpAddr,
        self_tailscale_ips: &[IpAddr],
    ) -> Pin<Box<dyn Future<Output = LocalRouteCorroboration> + Send + '_>>;
}

/// Platform-native passive local tunnel/route inspector (`#1289`).
/// Uses `if_addrs::get_if_addrs()` to identify the interface(s) currently
/// owning `Self.TailscaleIPs` (never guessing from interface names alone) and
/// runs a bounded read-only OS route query under existing user permissions.
#[derive(Clone, Debug)]
pub struct SystemTailscaleRouteInspector {
    timeout: Duration,
    max_bytes: usize,
}

impl Default for SystemTailscaleRouteInspector {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TAILSCALE_ROUTE_TIMEOUT,
            max_bytes: MAX_TAILSCALE_ROUTE_BYTES,
        }
    }
}

impl SystemTailscaleRouteInspector {
    pub fn new(timeout: Duration, max_bytes: usize) -> Self {
        Self { timeout, max_bytes }
    }
}

impl TailscaleRouteInspector for SystemTailscaleRouteInspector {
    fn inspect_route(
        &self,
        remote_ip: IpAddr,
        self_tailscale_ips: &[IpAddr],
    ) -> Pin<Box<dyn Future<Output = LocalRouteCorroboration> + Send + '_>> {
        let timeout = self.timeout;
        let max_bytes = self.max_bytes;
        let self_ips: HashSet<IpAddr> = self_tailscale_ips
            .iter()
            .copied()
            .map(normalize_ip)
            .collect();
        let target = normalize_ip(remote_ip);
        Box::pin(async move {
            if self_ips.is_empty() {
                return LocalRouteCorroboration::Unavailable;
            }
            let Ok(ifaces) = if_addrs::get_if_addrs() else {
                return LocalRouteCorroboration::Unavailable;
            };
            let tailscale_ifaces: HashSet<String> = ifaces
                .into_iter()
                .filter(|iface| self_ips.contains(&normalize_ip(iface.ip())))
                .map(|iface| iface.name)
                .collect();
            if tailscale_ifaces.is_empty() {
                // No local OS interface owns Self.TailscaleIPs (e.g. different
                // Linux network namespace or userspace networking mode).
                return LocalRouteCorroboration::Unavailable;
            }
            inspect_os_route(target, &self_ips, &tailscale_ifaces, timeout, max_bytes).await
        })
    }
}

#[cfg(target_os = "macos")]
async fn inspect_os_route(
    remote_ip: IpAddr,
    _self_ips: &HashSet<IpAddr>,
    tailscale_ifaces: &HashSet<String>,
    timeout: Duration,
    max_bytes: usize,
) -> LocalRouteCorroboration {
    let ip_str = remote_ip.to_string();
    let args: Vec<&str> = match remote_ip {
        IpAddr::V4(_) => vec!["-n", "get", &ip_str],
        IpAddr::V6(_) => vec!["-n", "get", "-inet6", &ip_str],
    };
    let Some(stdout) = run_bounded_command(
        std::path::Path::new("/sbin/route"),
        &args,
        timeout,
        max_bytes,
    )
    .await
    else {
        return LocalRouteCorroboration::Unavailable;
    };
    match parse_macos_route_interface(&stdout) {
        Some(iface) if tailscale_ifaces.contains(iface) => {
            LocalRouteCorroboration::MatchesTailscaleTunnel
        }
        Some(_) => LocalRouteCorroboration::ConflictsWithTailscaleTunnel,
        None => LocalRouteCorroboration::Unavailable,
    }
}

#[cfg(target_os = "linux")]
async fn inspect_os_route(
    remote_ip: IpAddr,
    _self_ips: &HashSet<IpAddr>,
    tailscale_ifaces: &HashSet<String>,
    timeout: Duration,
    max_bytes: usize,
) -> LocalRouteCorroboration {
    let Some(ip_bin) = ["/usr/sbin/ip", "/sbin/ip", "/usr/bin/ip"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| is_executable_file(p))
    else {
        return LocalRouteCorroboration::Unavailable;
    };
    let ip_str = remote_ip.to_string();
    let args = ["-o", "route", "get", &ip_str];
    let Some(stdout) = run_bounded_command(&ip_bin, &args, timeout, max_bytes).await else {
        return LocalRouteCorroboration::Unavailable;
    };
    match parse_linux_route_interface(&stdout) {
        Some(iface) if tailscale_ifaces.contains(iface) => {
            LocalRouteCorroboration::MatchesTailscaleTunnel
        }
        Some(_) => LocalRouteCorroboration::ConflictsWithTailscaleTunnel,
        None => LocalRouteCorroboration::Unavailable,
    }
}

#[cfg(target_os = "windows")]
async fn inspect_os_route(
    remote_ip: IpAddr,
    self_ips: &HashSet<IpAddr>,
    _tailscale_ifaces: &HashSet<String>,
    timeout: Duration,
    max_bytes: usize,
) -> LocalRouteCorroboration {
    let Some(route_bin) = std::env::var_os("SystemRoot").map(|root| {
        let mut p = PathBuf::from(root);
        p.push("System32");
        p.push("route.exe");
        p
    }) else {
        return LocalRouteCorroboration::Unavailable;
    };
    if !is_executable_file(&route_bin) {
        return LocalRouteCorroboration::Unavailable;
    }
    let args: [&str; 2] = match remote_ip {
        IpAddr::V4(_) => ["print", "-4"],
        IpAddr::V6(_) => return LocalRouteCorroboration::Unavailable,
    };
    let Some(stdout) = run_bounded_command(&route_bin, &args, timeout, max_bytes).await else {
        return LocalRouteCorroboration::Unavailable;
    };
    match parse_windows_v4_route_interface(&stdout, remote_ip) {
        Some(iface_ip) if self_ips.contains(&normalize_ip(iface_ip)) => {
            LocalRouteCorroboration::MatchesTailscaleTunnel
        }
        Some(_) => LocalRouteCorroboration::ConflictsWithTailscaleTunnel,
        None => LocalRouteCorroboration::Unavailable,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
async fn inspect_os_route(
    _remote_ip: IpAddr,
    _self_ips: &HashSet<IpAddr>,
    _tailscale_ifaces: &HashSet<String>,
    _timeout: Duration,
    _max_bytes: usize,
) -> LocalRouteCorroboration {
    LocalRouteCorroboration::Unavailable
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
async fn run_bounded_command(
    exe: &std::path::Path,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> Option<String> {
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let read_fut = async {
        let cap = max_bytes.saturating_add(1) as u64;
        let mut reader = stdout.take(cap);
        let mut buf = Vec::new();
        let (read_res, status_res) = tokio::join!(reader.read_to_end(&mut buf), child.wait());
        read_res.ok()?;
        let status = status_res.ok()?;
        if !status.success() || buf.len() > max_bytes {
            return None;
        }
        String::from_utf8(buf).ok()
    };
    match tokio::time::timeout(timeout, read_fut).await {
        Ok(res) => res,
        Err(_) => {
            let _ = child.kill().await;
            None
        }
    }
}

/// Parses the egress interface name from macOS `route -n get <ip>` output.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_macos_route_interface(stdout: &str) -> Option<&str> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("interface:") {
            let iface = rest.trim();
            if !iface.is_empty() {
                return Some(iface);
            }
        }
    }
    None
}

/// Parses the egress interface name from Linux `ip -o route get <ip>` output.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_linux_route_interface(stdout: &str) -> Option<&str> {
    let mut tokens = stdout.split_whitespace();
    while let Some(tok) = tokens.next() {
        if tok == "dev" {
            return tokens.next().filter(|iface| !iface.is_empty());
        }
    }
    None
}

/// Parses the longest-prefix matching route's `Interface` IPv4 address from
/// Windows `route print -4` output (`Network Destination | Netmask | Gateway |
/// Interface | Metric`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_windows_v4_route_interface(stdout: &str, remote_ip: IpAddr) -> Option<IpAddr> {
    let IpAddr::V4(target) = normalize_ip(remote_ip) else {
        return None;
    };
    let target_u32 = u32::from(target);
    let mut best: Option<(u32, u32, IpAddr)> = None;
    for line in stdout.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let Ok(dest) = cols[0].parse::<Ipv4Addr>() else {
            continue;
        };
        let Ok(mask) = cols[1].parse::<Ipv4Addr>() else {
            continue;
        };
        let Ok(iface_ip) = cols[3].parse::<Ipv4Addr>() else {
            continue;
        };
        let Ok(metric) = cols[4].parse::<u32>() else {
            continue;
        };
        let mask_u32 = u32::from(mask);
        let dest_u32 = u32::from(dest);
        if (target_u32 & mask_u32) != (dest_u32 & mask_u32) {
            continue;
        }
        let prefix_bits = mask_u32.count_ones();
        let replace = match best {
            None => true,
            Some((best_bits, best_metric, _)) => {
                prefix_bits > best_bits || (prefix_bits == best_bits && metric < best_metric)
            }
        };
        if replace {
            best = Some((prefix_bits, metric, IpAddr::V4(iface_ip)));
        }
    }
    best.map(|(_, _, ip)| ip)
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
enum IpCidr {
    V4 { network: u32, prefix_len: u8 },
    V6 { network: u128, prefix_len: u8 },
}

impl IpCidr {
    fn parse(raw: &str) -> Option<Self> {
        let (addr_str, len_str) = raw.trim().split_once('/')?;
        let ip = normalize_ip(addr_str.parse::<IpAddr>().ok()?);
        let prefix_len: u8 = len_str.parse().ok()?;
        match ip {
            IpAddr::V4(v4) if prefix_len <= 32 => {
                let mask = if prefix_len == 0 {
                    0
                } else {
                    !0u32 << (32 - prefix_len)
                };
                Some(Self::V4 {
                    network: u32::from(v4) & mask,
                    prefix_len,
                })
            }
            IpAddr::V6(v6) if prefix_len <= 128 => {
                let mask = if prefix_len == 0 {
                    0
                } else {
                    !0u128 << (128 - prefix_len)
                };
                Some(Self::V6 {
                    network: u128::from(v6) & mask,
                    prefix_len,
                })
            }
            _ => None,
        }
    }

    fn is_default_route(&self) -> bool {
        self.prefix_len() == 0
    }

    fn prefix_len(&self) -> u8 {
        match *self {
            Self::V4 { prefix_len, .. } | Self::V6 { prefix_len, .. } => prefix_len,
        }
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (*self, normalize_ip(ip)) {
            (
                Self::V4 {
                    network,
                    prefix_len,
                },
                IpAddr::V4(v4),
            ) => {
                let mask = if prefix_len == 0 {
                    0
                } else {
                    !0u32 << (32 - prefix_len)
                };
                (u32::from(v4) & mask) == network
            }
            (
                Self::V6 {
                    network,
                    prefix_len,
                },
                IpAddr::V6(v6),
            ) => {
                let mask = if prefix_len == 0 {
                    0
                } else {
                    !0u128 << (128 - prefix_len)
                };
                (u128::from(v6) & mask) == network
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PeerCarrierInfo {
    carrier: TailscalePeerCarrier,
    derp_also_present: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MatchedPeerEvidence {
    route_kind: TailscaleRouteKind,
    peer_carrier: TailscalePeerCarrier,
    derp_also_present: bool,
    route_corroboration: LocalRouteCorroboration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MatchCardinality {
    Unique(PeerCarrierInfo),
    Ambiguous,
}

#[derive(Debug)]
struct ParsedTailscaleSnapshot {
    profile_hash: [u8; 32],
    self_ips: HashSet<IpAddr>,
    self_ips_vec: Vec<IpAddr>,
    /// Live socket IPs that matched a unique Tailscale direct peer, most-
    /// specific `PrimaryRoutes` subnet router, or unique selected `ExitNode`
    /// at ingest time. Unrelated tailnet peer IPs and inventory are discarded
    /// immediately and never retained in memory (`#1288`, `#1289`).
    matched_peers: HashMap<IpAddr, MatchedPeerEvidence>,
}

/// Custom deserializer that distinguishes an absent JSON key (`None`) from a
/// present key with `null` or string value (`Some(Option<String>)`).
fn deserialize_present_opt_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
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
    #[serde(rename = "PrimaryRoutes", default)]
    primary_routes: Option<Vec<String>>,
    #[serde(rename = "ExitNode", default)]
    exit_node: Option<bool>,
    #[serde(rename = "Active", default)]
    active: Option<bool>,
    #[serde(rename = "Online", default)]
    online: Option<bool>,
    #[serde(rename = "CurAddr", default)]
    cur_addr: Option<String>,
    #[serde(rename = "Relay", default)]
    relay: Option<String>,
    #[serde(
        rename = "PeerRelay",
        default,
        deserialize_with = "deserialize_present_opt_string"
    )]
    peer_relay: Option<Option<String>>,
}

/// Classifies a matched Tailscale peer's fresh active carrier status (`#1289`,
/// `#1245`, `#1247`).
///
/// Rules:
/// - Idle (`Active != Some(true)`) or offline (`Online == Some(false)`) peers
///   NEVER infer a current carrier from `Relay`, `CurAddr`, or `PeerRelay`.
/// - Contradictory `CurAddr` AND `PeerRelay` -> `Unknown`.
/// - Active with `CurAddr` (and empty `PeerRelay`) -> `Direct`, with
///   `derp_also_present = true` when `Relay` is simultaneously populated.
/// - Active with `PeerRelay` (and empty `CurAddr`) -> `PeerRelay`.
/// - Active with empty `CurAddr`, explicitly present empty `PeerRelay`, and
///   non-empty `Relay` -> `Derp`. Never defaults a missing `PeerRelay` field
///   to evidence for DERP.
fn classify_peer_carrier(node: &RawNode) -> PeerCarrierInfo {
    if node.active != Some(true) || node.online == Some(false) {
        return PeerCarrierInfo {
            carrier: TailscalePeerCarrier::Unknown,
            derp_also_present: false,
        };
    }
    let has_cur_addr = node
        .cur_addr
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_relay = node.relay.as_deref().is_some_and(|s| !s.trim().is_empty());
    let peer_relay_field_present = node.peer_relay.is_some();
    let has_peer_relay = node
        .peer_relay
        .as_ref()
        .and_then(|opt| opt.as_deref())
        .is_some_and(|s| !s.trim().is_empty());

    if has_cur_addr && has_peer_relay {
        // Contradictory direct and peer relay observation -> leave unknown.
        return PeerCarrierInfo {
            carrier: TailscalePeerCarrier::Unknown,
            derp_also_present: false,
        };
    }
    if has_cur_addr {
        return PeerCarrierInfo {
            carrier: TailscalePeerCarrier::Direct,
            derp_also_present: has_relay,
        };
    }
    if has_peer_relay {
        return PeerCarrierInfo {
            carrier: TailscalePeerCarrier::PeerRelay,
            derp_also_present: false,
        };
    }
    if has_relay && peer_relay_field_present {
        return PeerCarrierInfo {
            carrier: TailscalePeerCarrier::Derp,
            derp_also_present: false,
        };
    }
    PeerCarrierInfo {
        carrier: TailscalePeerCarrier::Unknown,
        derp_also_present: false,
    }
}

/// Parses `tailscale status --json` against the current live socket IP set and
/// immediately discards all raw peer inventory, names, hostnames, users, keys,
/// endpoints, DERP region codes, CIDRs, profile strings, and unrelated peer
/// IPs (`#1288`, `#1289`).
///
/// Ambiguity is still checked across the entire peer table and `Self` so two
/// peers sharing an IP, tying on a subnet prefix, or both marked as exit node
/// never falsely match.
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

    let mut self_ips_vec: Vec<IpAddr> = parsed
        .self_node
        .as_ref()
        .and_then(|s| s.tailscale_ips.as_ref())
        .into_iter()
        .flatten()
        .filter_map(|raw| raw.parse::<IpAddr>().ok().map(normalize_ip))
        .collect();
    self_ips_vec.sort();
    self_ips_vec.dedup();
    let self_ips: HashSet<IpAddr> = self_ips_vec.iter().copied().collect();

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
    for ip in &self_ips_vec {
        hasher.update(ip.to_string().as_bytes());
        hasher.update(&[0]);
    }
    let digest = hasher.finish();
    let mut profile_hash = [0u8; 32];
    profile_hash.copy_from_slice(digest.as_ref());

    let mut peer_ips: HashMap<IpAddr, MatchCardinality> = HashMap::new();
    let mut subnet_routes: Vec<(IpCidr, PeerCarrierInfo)> = Vec::new();
    let mut selected_exit_node: Option<MatchCardinality> = None;

    if let Some(peers) = parsed.peers {
        for (_key, peer) in peers {
            let carrier_info = classify_peer_carrier(&peer);

            let mut this_peer_ips = HashSet::new();
            for raw in peer.tailscale_ips.into_iter().flatten() {
                if let Ok(ip) = raw.parse::<IpAddr>() {
                    this_peer_ips.insert(normalize_ip(ip));
                }
            }
            for ip in this_peer_ips {
                if self_ips.contains(&ip) {
                    peer_ips.insert(ip, MatchCardinality::Ambiguous);
                } else {
                    peer_ips
                        .entry(ip)
                        .and_modify(|c| *c = MatchCardinality::Ambiguous)
                        .or_insert(MatchCardinality::Unique(carrier_info));
                }
            }

            // Supported subnet routes: PrimaryRoutes only (never merely
            // advertised AllowedIPs), skipping 0.0.0.0/0 and ::/0 which are
            // handled via ExitNode selection alone.
            for raw_cidr in peer.primary_routes.into_iter().flatten() {
                if let Some(cidr) = IpCidr::parse(&raw_cidr)
                    && !cidr.is_default_route()
                {
                    subnet_routes.push((cidr, carrier_info));
                }
            }

            // Selected exit node: ExitNode == true only (ExitNodeOption alone
            // is an offer and is never sufficient).
            if peer.exit_node == Some(true) {
                selected_exit_node = match selected_exit_node {
                    None => Some(MatchCardinality::Unique(carrier_info)),
                    Some(_) => Some(MatchCardinality::Ambiguous),
                };
            }
        }
    }

    let mut matched_peers: HashMap<IpAddr, MatchedPeerEvidence> = HashMap::new();
    for &live_ip in live_socket_ips {
        let ip = normalize_ip(live_ip);
        if self_ips.contains(&ip) || ip.is_unspecified() {
            continue;
        }
        // 1. Direct peer TailscaleIPs match (highest priority).
        if let Some(card) = peer_ips.get(&ip) {
            if let MatchCardinality::Unique(info) = card {
                matched_peers.insert(
                    ip,
                    MatchedPeerEvidence {
                        route_kind: TailscaleRouteKind::DirectPeer,
                        peer_carrier: info.carrier,
                        derp_also_present: info.derp_also_present,
                        route_corroboration: LocalRouteCorroboration::Unavailable,
                    },
                );
            }
            // If Ambiguous, suppress completely (do not fall through to subnet/exit).
            continue;
        }

        if ip.is_loopback() {
            continue;
        }

        // 2. Most-specific PrimaryRoutes subnet router match.
        let mut best_prefix: Option<u8> = None;
        let mut best_router: Option<MatchCardinality> = None;
        for (cidr, info) in &subnet_routes {
            if !cidr.contains(ip) {
                continue;
            }
            let len = cidr.prefix_len();
            match best_prefix {
                None => {
                    best_prefix = Some(len);
                    best_router = Some(MatchCardinality::Unique(*info));
                }
                Some(prev) if len > prev => {
                    best_prefix = Some(len);
                    best_router = Some(MatchCardinality::Unique(*info));
                }
                Some(prev) if len == prev => {
                    best_router = Some(MatchCardinality::Ambiguous);
                }
                _ => {}
            }
        }
        if let Some(card) = best_router {
            if let MatchCardinality::Unique(info) = card {
                matched_peers.insert(
                    ip,
                    MatchedPeerEvidence {
                        route_kind: TailscaleRouteKind::SubnetRouter,
                        peer_carrier: info.carrier,
                        derp_also_present: info.derp_also_present,
                        route_corroboration: LocalRouteCorroboration::Unavailable,
                    },
                );
            }
            continue;
        }

        // 3. Unique selected exit node candidate (still requires local socket
        //    + OS tunnel route corroboration before any claim is emitted).
        if let Some(MatchCardinality::Unique(info)) = selected_exit_node {
            matched_peers.insert(
                ip,
                MatchedPeerEvidence {
                    route_kind: TailscaleRouteKind::ExitNode,
                    peer_carrier: info.carrier,
                    derp_also_present: info.derp_also_present,
                    route_corroboration: LocalRouteCorroboration::Unavailable,
                },
            );
        }
    }

    Ok(ParsedTailscaleSnapshot {
        profile_hash,
        self_ips,
        self_ips_vec,
        matched_peers,
    })
}

struct AcceptedSample {
    fetched_at: Instant,
    profile_hash: [u8; 32],
    self_ips: HashSet<IpAddr>,
    matched_peers: HashMap<IpAddr, MatchedPeerEvidence>,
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
        self.finish_refresh_with_routes(token, result, live_socket_ips, &HashMap::new())
    }

    /// Like [`Self::finish_refresh`], also applying passive OS tunnel/route
    /// corroboration results for the matched live socket IPs (`#1289`).
    pub fn finish_refresh_with_routes(
        &self,
        token: u64,
        result: Result<String, TailscaleStatusReadError>,
        live_socket_ips: &HashSet<IpAddr>,
        route_corroborations: &HashMap<IpAddr, LocalRouteCorroboration>,
    ) -> bool {
        let normalized_live: HashSet<IpAddr> =
            live_socket_ips.iter().copied().map(normalize_ip).collect();
        let parsed = result.and_then(|json| {
            let mut snap = parse_tailscale_status_json(&json, &normalized_live)?;
            for (ip, evidence) in &mut snap.matched_peers {
                if let Some(&corrob) = route_corroborations.get(ip) {
                    evidence.route_corroboration = corrob;
                }
            }
            Ok(snap)
        });
        self.finish_refresh_parsed(token, parsed)
    }

    fn finish_refresh_parsed(
        &self,
        token: u64,
        parsed: Result<ParsedTailscaleSnapshot, TailscaleStatusReadError>,
    ) -> bool {
        let now = (self.clock)();
        let changed = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.enabled || state.generation != token {
                return false;
            }
            match parsed {
                Ok(snapshot) => {
                    let prev_standing = state.standing;
                    let prev_hash = state.sample.as_ref().map(|s| s.profile_hash);
                    let prev_peers = state.sample.as_ref().map(|s| &s.matched_peers);
                    let content_changed = prev_standing != TailscaleStatusStanding::Available
                        || prev_hash != Some(snapshot.profile_hash)
                        || prev_peers != Some(&snapshot.matched_peers);
                    state.standing = TailscaleStatusStanding::Available;
                    state.sample = Some(AcceptedSample {
                        fetched_at: now,
                        profile_hash: snapshot.profile_hash,
                        self_ips: snapshot.self_ips,
                        matched_peers: snapshot.matched_peers,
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
    #[allow(dead_code)]
    pub async fn refresh_once(
        &self,
        provider: &dyn TailscaleStatusProvider,
        live_socket_ips: impl Fn() -> HashSet<IpAddr>,
    ) {
        self.refresh_once_with_routes(provider, None, live_socket_ips)
            .await;
    }

    /// Runs one bounded refresh against `provider` and optional passive
    /// `route_inspector` if enabled, corroborating only matched live socket
    /// IPs and rejecting late callbacks on generation change (`#1289`).
    pub async fn refresh_once_with_routes(
        &self,
        provider: &dyn TailscaleStatusProvider,
        route_inspector: Option<&dyn TailscaleRouteInspector>,
        live_socket_ips: impl Fn() -> HashSet<IpAddr>,
    ) {
        let Some(token) = self.begin_refresh() else {
            return;
        };
        let result = provider.read_status().await;
        let current_live: HashSet<IpAddr> =
            live_socket_ips().into_iter().map(normalize_ip).collect();
        let parsed = match result {
            Ok(json) => match parse_tailscale_status_json(&json, &current_live) {
                Ok(mut snap) => {
                    if let Some(inspector) = route_inspector {
                        let ips_to_check: Vec<IpAddr> =
                            snap.matched_peers.keys().copied().collect();
                        for ip in ips_to_check {
                            let corrob = inspector.inspect_route(ip, &snap.self_ips_vec).await;
                            if let Some(ev) = snap.matched_peers.get_mut(&ip) {
                                ev.route_corroboration = corrob;
                            }
                        }
                    }
                    Ok(snap)
                }
                Err(err) => Err(err),
            },
            Err(err) => Err(err),
        };
        self.finish_refresh_parsed(token, parsed);
    }

    fn clear_matches(connections: &mut [LiveConnectionWithSocket]) {
        for entry in connections.iter_mut() {
            if let Some(primary) = &mut entry.record.primary {
                primary.tailscale_match = None;
            }
        }
    }

    /// Correlates each live connection's actual current socket addresses
    /// against the current fresh Tailscale status sample and passive tunnel/
    /// route corroboration (`#1288`, `#1289`).
    ///
    /// Rules enforced:
    /// - Opt-out (`Disabled`), absent (`Unavailable`), `Denied`, or expired
    ///   (`Stale`) samples never produce a match.
    /// - Saved addresses, interfaces, or `100.64.0.0/10` / `fd7a:115c:a1e0::/48`
    ///   prefixes alone never match; an actual live socket `SocketAddr` must
    ///   uniquely match one peer or supported route in the current profile.
    /// - **Likely via Tailscale** requires BOTH a live local socket matching
    ///   `Self.TailscaleIPs` AND corroborated OS tunnel/route evidence
    ///   (`MatchesTailscaleTunnel`). Direct peer matches without corroboration
    ///   remain **Address match**.
    /// - Subnet router (`PrimaryRoutes`) and selected exit node (`ExitNode`)
    ///   candidates are suppressed completely unless BOTH local socket and OS
    ///   tunnel/route evidence corroborate them.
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
            let Some(evidence) = sample.matched_peers.get(&ip) else {
                continue;
            };
            let local_matches_self = entry.local_addr.is_some_and(|local| {
                let lip = normalize_ip(local.ip());
                !lip.is_unspecified() && sample.self_ips.contains(&lip)
            });
            let tunnel_corroborated = local_matches_self
                && evidence.route_corroboration == LocalRouteCorroboration::MatchesTailscaleTunnel;

            let attribution = match (evidence.route_kind, tunnel_corroborated) {
                (TailscaleRouteKind::DirectPeer, true) => TailscaleAttribution::LikelyViaTailscale,
                (TailscaleRouteKind::DirectPeer, false) => TailscaleAttribution::AddressMatch,
                (TailscaleRouteKind::SubnetRouter | TailscaleRouteKind::ExitNode, true) => {
                    TailscaleAttribution::LikelyViaTailscale
                }
                (TailscaleRouteKind::SubnetRouter | TailscaleRouteKind::ExitNode, false)
                | (TailscaleRouteKind::Unknown, _) => continue,
            };

            primary.tailscale_match = Some(TailscaleAddressMatch {
                sample_age_ms: age_ms,
                relay_local_leg_only: primary.kind.is_relay(),
                attribution,
                route_kind: evidence.route_kind,
                peer_carrier: evidence.peer_carrier,
                derp_also_present: evidence.derp_also_present,
            });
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
        live_conn_with_local(id, kind, remote_addr, None)
    }

    fn live_conn_with_local(
        id: &str,
        kind: ServingPathKind,
        remote_addr: Option<SocketAddr>,
        local_addr: Option<SocketAddr>,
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
            local_addr,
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
                    .matched_peers
                    .contains_key(&"100.80.0.9".parse::<IpAddr>().unwrap())
            );
            assert!(
                sample
                    .matched_peers
                    .contains_key(&"fd7a:115c:a1e0::9".parse::<IpAddr>().unwrap())
            );
            assert!(
                !sample
                    .matched_peers
                    .contains_key(&"100.80.0.99".parse::<IpAddr>().unwrap()),
                "unrelated tailnet peer IP must be discarded immediately upon ingest"
            );
            assert!(
                !sample
                    .matched_peers
                    .contains_key(&"100.80.0.50".parse::<IpAddr>().unwrap()),
                "ambiguous peer IP must never be retained"
            );
            assert_eq!(sample.matched_peers.len(), 2);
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
                attribution: TailscaleAttribution::AddressMatch,
                route_kind: TailscaleRouteKind::DirectPeer,
                peer_carrier: TailscalePeerCarrier::Unknown,
                derp_also_present: false,
            })
        );
        assert_eq!(
            conns[1].record.primary.as_ref().unwrap().tailscale_match,
            Some(TailscaleAddressMatch {
                sample_age_ms: 3_000,
                relay_local_leg_only: false,
                attribution: TailscaleAttribution::AddressMatch,
                route_kind: TailscaleRouteKind::DirectPeer,
                peer_carrier: TailscalePeerCarrier::Unknown,
                derp_also_present: false,
            })
        );
        assert_eq!(
            conns[2].record.primary.as_ref().unwrap().tailscale_match,
            Some(TailscaleAddressMatch {
                sample_age_ms: 3_000,
                relay_local_leg_only: true,
                attribution: TailscaleAttribution::AddressMatch,
                route_kind: TailscaleRouteKind::DirectPeer,
                peer_carrier: TailscalePeerCarrier::Unknown,
                derp_also_present: false,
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

    #[test]
    fn requires_corroborated_socket_and_tunnel_for_likely_via_tailscale_subnet_and_exit_node() {
        let base = Instant::now();
        let now_ms = Arc::new(AtomicU64::new(0));
        let now_clock = Arc::clone(&now_ms);
        let observer = TailscaleObserver::with_ttl_and_clock(
            true,
            Duration::from_secs(30),
            Arc::new(move || base + Duration::from_millis(now_clock.load(Ordering::Acquire))),
        );

        let status_json = r#"{
            "BackendState": "Running",
            "CurrentTailnet": {"Name": "corp.ts.net"},
            "Self": {
                "ID": "self-1",
                "PublicKey": "nodekey:self-1",
                "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"]
            },
            "Peer": {
                "nodekey:direct": {
                    "ID": "peer-direct",
                    "TailscaleIPs": ["100.80.0.9"],
                    "Active": true,
                    "Online": true,
                    "CurAddr": "198.51.100.2:41641",
                    "Relay": "sfo",
                    "PeerRelay": ""
                },
                "nodekey:router-broad": {
                    "ID": "peer-router-broad",
                    "TailscaleIPs": ["100.80.0.20"],
                    "PrimaryRoutes": ["10.0.0.0/8"],
                    "Active": true,
                    "Online": true,
                    "CurAddr": "",
                    "Relay": "sfo",
                    "PeerRelay": ""
                },
                "nodekey:router-specific": {
                    "ID": "peer-router-specific",
                    "TailscaleIPs": ["100.80.0.21"],
                    "PrimaryRoutes": ["10.20.0.0/16"],
                    "Active": true,
                    "Online": true,
                    "CurAddr": "198.51.100.21:41641",
                    "Relay": "sin",
                    "PeerRelay": ""
                },
                "nodekey:exit-offer-only": {
                    "ID": "peer-exit-offer",
                    "TailscaleIPs": ["100.80.0.30"],
                    "ExitNodeOption": true,
                    "ExitNode": false,
                    "Active": true,
                    "Online": true,
                    "CurAddr": "198.51.100.30:41641",
                    "Relay": "sfo",
                    "PeerRelay": ""
                },
                "nodekey:exit-selected": {
                    "ID": "peer-exit-selected",
                    "TailscaleIPs": ["100.80.0.31"],
                    "ExitNodeOption": true,
                    "ExitNode": true,
                    "Active": true,
                    "Online": true,
                    "CurAddr": "",
                    "Relay": "sfo",
                    "PeerRelay": "203.0.113.5:40000:1"
                }
            }
        }"#;

        let mut conns = vec![
            // 0. Direct peer with matching local Tailscale socket + corroborated tunnel -> LikelyViaTailscale.
            live_conn_with_local(
                "direct-corroborated",
                ServingPathKind::DirectQuic,
                Some("100.80.0.9:7777".parse().unwrap()),
                Some("100.64.0.1:50000".parse().unwrap()),
            ),
            // 1. Direct peer without local socket -> AddressMatch only.
            live_conn_with_local(
                "direct-no-local",
                ServingPathKind::DirectQuic,
                Some("100.80.0.9:7777".parse().unwrap()),
                None,
            ),
            // 2. Direct peer with non-Tailscale local socket -> AddressMatch only.
            live_conn_with_local(
                "direct-lan-local",
                ServingPathKind::DirectQuic,
                Some("100.80.0.9:7777".parse().unwrap()),
                Some("192.168.1.50:50000".parse().unwrap()),
            ),
            // 3. Subnet route 10.20.1.9 (matches most-specific /16 router) + corroborated -> LikelyViaTailscale + SubnetRouter.
            live_conn_with_local(
                "subnet-corroborated",
                ServingPathKind::DirectQuic,
                Some("10.20.1.9:7777".parse().unwrap()),
                Some("100.64.0.1:50001".parse().unwrap()),
            ),
            // 4. Subnet route 10.99.1.9 where local OS route points to LAN (conflict) -> suppressed (None).
            live_conn_with_local(
                "subnet-lan-conflict",
                ServingPathKind::DirectQuic,
                Some("10.99.1.9:7777".parse().unwrap()),
                Some("100.64.0.1:50002".parse().unwrap()),
            ),
            // 5. Public destination via selected exit node + corroborated -> LikelyViaTailscale + ExitNode.
            live_conn_with_local(
                "exit-corroborated",
                ServingPathKind::DirectQuic,
                Some("198.51.100.99:7777".parse().unwrap()),
                Some("100.64.0.1:50003".parse().unwrap()),
            ),
            // 6. LAN exception (conflicts with tunnel even with exit node selected) -> suppressed (None).
            live_conn_with_local(
                "exit-lan-exception",
                ServingPathKind::DirectQuic,
                Some("192.168.1.88:7777".parse().unwrap()),
                Some("192.168.1.50:50004".parse().unwrap()),
            ),
        ];

        let mut routes = HashMap::new();
        routes.insert(
            "100.80.0.9".parse().unwrap(),
            LocalRouteCorroboration::MatchesTailscaleTunnel,
        );
        routes.insert(
            "10.20.1.9".parse().unwrap(),
            LocalRouteCorroboration::MatchesTailscaleTunnel,
        );
        routes.insert(
            "10.99.1.9".parse().unwrap(),
            LocalRouteCorroboration::ConflictsWithTailscaleTunnel,
        );
        routes.insert(
            "198.51.100.99".parse().unwrap(),
            LocalRouteCorroboration::MatchesTailscaleTunnel,
        );
        routes.insert(
            "192.168.1.88".parse().unwrap(),
            LocalRouteCorroboration::ConflictsWithTailscaleTunnel,
        );

        let live_ips = socket_ip_set(&conns);
        let tok = observer.begin_refresh().unwrap();
        assert!(observer.finish_refresh_with_routes(
            tok,
            Ok(status_json.to_owned()),
            &live_ips,
            &routes,
        ));
        now_ms.store(4_000, Ordering::Release);

        let (standing, age) = observer.correlate_connections(&mut conns);
        assert_eq!(standing, TailscaleStatusStanding::Available);
        assert_eq!(age, Some(4_000));

        // 0: Corroborated direct peer -> LikelyViaTailscale + simultaneous UDP & DERP.
        let m0 = conns[0]
            .record
            .primary
            .as_ref()
            .unwrap()
            .tailscale_match
            .as_ref()
            .unwrap();
        assert_eq!(m0.attribution, TailscaleAttribution::LikelyViaTailscale);
        assert_eq!(m0.route_kind, TailscaleRouteKind::DirectPeer);
        assert_eq!(m0.peer_carrier, TailscalePeerCarrier::Direct);
        assert!(m0.derp_also_present);

        // 1 & 2: Missing or non-Tailscale local socket -> AddressMatch only.
        assert_eq!(
            conns[1]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .as_ref()
                .unwrap()
                .attribution,
            TailscaleAttribution::AddressMatch
        );
        assert_eq!(
            conns[2]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .as_ref()
                .unwrap()
                .attribution,
            TailscaleAttribution::AddressMatch
        );

        // 3: Most-specific corroborated subnet router -> LikelyViaTailscale + SubnetRouter + Direct (from /16 router, NOT /8 DERP router).
        let m3 = conns[3]
            .record
            .primary
            .as_ref()
            .unwrap()
            .tailscale_match
            .as_ref()
            .unwrap();
        assert_eq!(m3.attribution, TailscaleAttribution::LikelyViaTailscale);
        assert_eq!(m3.route_kind, TailscaleRouteKind::SubnetRouter);
        assert_eq!(m3.peer_carrier, TailscalePeerCarrier::Direct);
        assert!(m3.derp_also_present);

        // 4: Subnet route conflicting with LAN -> suppressed completely.
        assert!(
            conns[4]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );

        // 5: Corroborated selected exit node -> LikelyViaTailscale + ExitNode + PeerRelay.
        let m5 = conns[5]
            .record
            .primary
            .as_ref()
            .unwrap()
            .tailscale_match
            .as_ref()
            .unwrap();
        assert_eq!(m5.attribution, TailscaleAttribution::LikelyViaTailscale);
        assert_eq!(m5.route_kind, TailscaleRouteKind::ExitNode);
        assert_eq!(m5.peer_carrier, TailscalePeerCarrier::PeerRelay);
        assert!(!m5.derp_also_present);

        // 6: LAN exception -> suppressed completely.
        assert!(
            conns[6]
                .record
                .primary
                .as_ref()
                .unwrap()
                .tailscale_match
                .is_none()
        );
    }

    #[test]
    fn classifies_active_peer_carriers_and_never_infers_from_idle_offline_conflict_or_missing_peer_relay()
     {
        let status_json = r#"{
            "BackendState": "Running",
            "Self": {"ID": "s1", "TailscaleIPs": ["100.64.0.1"]},
            "Peer": {
                "p1": {"TailscaleIPs": ["100.80.0.1"], "Active": true, "Online": true, "CurAddr": "198.51.100.1:41641", "Relay": "", "PeerRelay": ""},
                "p2": {"TailscaleIPs": ["100.80.0.2"], "Active": true, "Online": true, "CurAddr": "198.51.100.2:41641", "Relay": "sfo", "PeerRelay": ""},
                "p3": {"TailscaleIPs": ["100.80.0.3"], "Active": true, "Online": true, "CurAddr": "", "Relay": "sfo", "PeerRelay": "203.0.113.3:40000:1"},
                "p4": {"TailscaleIPs": ["100.80.0.4"], "Active": true, "Online": true, "CurAddr": "", "Relay": "sfo", "PeerRelay": ""},
                "p5": {"TailscaleIPs": ["100.80.0.5"], "Active": false, "Online": true, "CurAddr": "", "Relay": "sfo", "PeerRelay": ""},
                "p6": {"TailscaleIPs": ["100.80.0.6"], "Active": true, "Online": false, "CurAddr": "", "Relay": "sfo", "PeerRelay": ""},
                "p7": {"TailscaleIPs": ["100.80.0.7"], "Active": true, "Online": true, "CurAddr": "198.51.100.7:41641", "Relay": "sfo", "PeerRelay": "203.0.113.7:40000:1"},
                "p8": {"TailscaleIPs": ["100.80.0.8"], "Active": true, "Online": true, "CurAddr": "", "Relay": "sfo"}
            }
        }"#;
        let live_ips: HashSet<IpAddr> = (1..=8)
            .map(|i| format!("100.80.0.{i}").parse::<IpAddr>().unwrap())
            .collect();
        let snap = parse_tailscale_status_json(status_json, &live_ips).unwrap();

        // p1: Active direct UDP only.
        let e1 = snap.matched_peers[&"100.80.0.1".parse().unwrap()];
        assert_eq!(e1.peer_carrier, TailscalePeerCarrier::Direct);
        assert!(!e1.derp_also_present);

        // p2: Active direct UDP + simultaneous DERP Relay field.
        let e2 = snap.matched_peers[&"100.80.0.2".parse().unwrap()];
        assert_eq!(e2.peer_carrier, TailscalePeerCarrier::Direct);
        assert!(e2.derp_also_present);

        // p3: Active peer relay.
        let e3 = snap.matched_peers[&"100.80.0.3".parse().unwrap()];
        assert_eq!(e3.peer_carrier, TailscalePeerCarrier::PeerRelay);
        assert!(!e3.derp_also_present);

        // p4: Active DERP (explicit empty PeerRelay field).
        let e4 = snap.matched_peers[&"100.80.0.4".parse().unwrap()];
        assert_eq!(e4.peer_carrier, TailscalePeerCarrier::Derp);
        assert!(!e4.derp_also_present);

        // p5: Idle with Relay populated -> MUST stay Unknown (never infer DERP!).
        let e5 = snap.matched_peers[&"100.80.0.5".parse().unwrap()];
        assert_eq!(e5.peer_carrier, TailscalePeerCarrier::Unknown);

        // p6: Offline with Active+Relay -> MUST stay Unknown.
        let e6 = snap.matched_peers[&"100.80.0.6".parse().unwrap()];
        assert_eq!(e6.peer_carrier, TailscalePeerCarrier::Unknown);

        // p7: Contradictory CurAddr and PeerRelay -> MUST stay Unknown.
        let e7 = snap.matched_peers[&"100.80.0.7".parse().unwrap()];
        assert_eq!(e7.peer_carrier, TailscalePeerCarrier::Unknown);

        // p8: Missing PeerRelay field -> MUST NOT default to DERP.
        let e8 = snap.matched_peers[&"100.80.0.8".parse().unwrap()];
        assert_eq!(e8.peer_carrier, TailscalePeerCarrier::Unknown);
    }

    #[test]
    fn parses_platform_route_outputs_for_macos_linux_and_windows() {
        let mac_utun = "\
   route to: 100.80.0.9
destination: 100.64.0.0
       mask: 255.192.0.0
  interface: utun4
      flags: <UP,DONE,CLONING,STATIC>
";
        assert_eq!(parse_macos_route_interface(mac_utun), Some("utun4"));

        let linux_ts = "100.80.0.9 dev tailscale0 table 52 src 100.64.0.1 uid 1000 \\    cache";
        assert_eq!(parse_linux_route_interface(linux_ts), Some("tailscale0"));

        let windows_routes = "\
IPv4 Route Table
===========================================================================
Active Routes:
Network Destination        Netmask          Gateway       Interface  Metric
          0.0.0.0          0.0.0.0      192.168.1.1     192.168.1.50     25
       100.64.0.0      255.192.0.0         On-link       100.64.0.1      5
       10.20.0.0      255.255.0.0         On-link       100.64.0.1      5
      192.168.1.0    255.255.255.0         On-link     192.168.1.50    281
===========================================================================
";
        assert_eq!(
            parse_windows_v4_route_interface(windows_routes, "100.80.0.9".parse().unwrap()),
            Some("100.64.0.1".parse().unwrap())
        );
        assert_eq!(
            parse_windows_v4_route_interface(windows_routes, "10.20.1.9".parse().unwrap()),
            Some("100.64.0.1".parse().unwrap())
        );
        assert_eq!(
            parse_windows_v4_route_interface(windows_routes, "192.168.1.88".parse().unwrap()),
            Some("192.168.1.50".parse().unwrap())
        );
    }
}
