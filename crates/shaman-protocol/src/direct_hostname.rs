//! Shared hostname and manual direct-endpoint parser, canonical keying, and
//! `serving.hostnames` validation (ADR-0119, #506, #1176).
//!
//! One parser governs `serving.hostnames` in Settings (both the schema in
//! `shaman-protocol` and `server_declaration` in the Server), CLI flags
//! (`shaman serve invite --hostname` / `--address`), `/serve`, desktop settings,
//! `shaman-pairing`, and `shaman-thin-client`.

use std::{
    collections::HashSet,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    num::NonZeroU16,
};

use idna::uts46::{AsciiDenyList, DnsLength, Hyphens, Uts46};
use serde::{Deserialize, Serialize};

use crate::direct_address::{DirectAddressPolicy, DirectAddressRejection};

/// Maximum direct hostnames staged in a single Serving offer or pinned in
/// `serving.hostnames` (Spec #1168, ADR-0119). Offers exceeding this bound are
/// rejected locally without truncation.
pub const MAX_DIRECT_HOSTNAMES: usize = 16;

/// Maximum ASCII byte length of one DNS label (RFC 1035).
pub const MAX_DNS_LABEL_BYTES: usize = 63;

/// Maximum ASCII byte length of a DNS name excluding an optional trailing root
/// dot (RFC 1035: 255 wire octets minus leading length and trailing root null).
pub const MAX_DNS_NAME_ASCII_BYTES: usize = 253;

/// Hard upper bound on raw UTF-8 hostname input bytes before IDNA conversion to
/// bound parser work against pathological inputs.
pub const MAX_HOSTNAME_INPUT_BYTES: usize = 1024;

/// Effective TCP port (and optional explicit UDP port) of a direct way.
///
/// Both ports belong to the same direct way even when their numbers differ. An
/// explicit TCP port means TCP-only (`udp: None`) unless an explicit UDP port
/// is supplied; a manual endpoint never infers UDP forwarding.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct DirectPorts {
    pub tcp: NonZeroU16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp: Option<NonZeroU16>,
}

impl DirectPorts {
    /// A TCP-only direct way (always emitted in Phase 1).
    pub const fn tcp_only(tcp: NonZeroU16) -> Self {
        Self { tcp, udp: None }
    }

    /// A dual-port direct way with explicit TCP and UDP ports (even when equal).
    pub const fn dual(tcp: NonZeroU16, udp: NonZeroU16) -> Self {
        Self {
            tcp,
            udp: Some(udp),
        }
    }

    /// Builds TCP-only ports from a raw `u16`, rejecting port `0`.
    pub fn from_tcp(port: u16) -> Result<Self, EndpointParseError> {
        NonZeroU16::new(port)
            .map(Self::tcp_only)
            .ok_or(EndpointParseError::InvalidPort)
    }

    /// Builds dual TCP + UDP ports from raw `u16` values, rejecting port `0`.
    pub fn from_dual(tcp: u16, udp: u16) -> Result<Self, EndpointParseError> {
        let tcp = NonZeroU16::new(tcp).ok_or(EndpointParseError::InvalidPort)?;
        let udp = NonZeroU16::new(udp).ok_or(EndpointParseError::InvalidPort)?;
        Ok(Self::dual(tcp, udp))
    }

    /// Whether this endpoint carries an explicit UDP port in addition to TCP.
    pub const fn has_udp(self) -> bool {
        self.udp.is_some()
    }
}

/// How a configured or invite-only hostname chooses its effective port(s).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum HostnamePortMode {
    /// No explicit port was given (`HOST`): follows the open Serving listener's
    /// actual bound TCP port (and its open UDP port when advertised).
    FollowListener,
    /// Explicit external port(s) were given (`HOST:PORT`, or explicit dual TCP
    /// + UDP forwarding): never follows listener rebinds and never infers UDP.
    Explicit(DirectPorts),
}

impl HostnamePortMode {
    /// Resolves effective ports against the current open listener's ports
    /// (`None` when the listener is closed).
    pub const fn resolve_effective(
        self,
        listener_ports: Option<DirectPorts>,
    ) -> Option<DirectPorts> {
        match self {
            Self::FollowListener => listener_ports,
            Self::Explicit(ports) => Some(ports),
        }
    }

    /// Whether this hostname follows the Serving listener's bound port(s).
    pub const fn follows_listener(self) -> bool {
        matches!(self, Self::FollowListener)
    }
}

/// Provenance of a hostname direct way (Spec #1168, ADR-0119).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostnameProvenance {
    /// Configured persistently on the Serving Server (`serving.hostnames` /
    /// `/serve`), refreshed over live updates (v2 invite types `6` / `12`).
    Persistent,
    /// Supplied manually for a single Invite (`shaman serve invite --hostname`
    /// / `/serve` extra), kept independently on the Remote (types `9` / `15`).
    InviteOnly,
}

impl HostnameProvenance {
    /// Whether this hostname came from an explicit one-invite manual addition.
    pub const fn is_manual(self) -> bool {
        matches!(self, Self::InviteOnly)
    }
}

/// Provenance of an IP direct way (Spec #1168, ADR-0119).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpProvenance {
    /// Discovered automatically from the Serving Server's open listener and
    /// host interfaces, refreshed over live updates (types `1` / `2` / `10` / `11`).
    Automatic,
    /// Explicitly added as a manual IP endpoint for a single Invite, kept
    /// independently on the Remote (types `7` / `8` / `13` / `14`).
    Manual,
}

impl IpProvenance {
    /// Whether this IP endpoint was manually supplied rather than discovered.
    pub const fn is_manual(self) -> bool {
        matches!(self, Self::Manual)
    }
}

/// Why a hostname or manual endpoint string was rejected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EndpointParseError {
    Empty,
    LabelTooLong,
    TooLong,
    WhitespaceNotAllowed,
    ControlOrBidiCharacter,
    UrlNotAllowed,
    CredentialsNotAllowed,
    PathNotAllowed,
    IpLiteralNotAllowed,
    MissingPortForIp,
    InvalidPort,
    InvalidHostname,
    IneligibleAddress(DirectAddressRejection),
}

impl fmt::Display for EndpointParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("direct endpoint cannot be empty"),
            Self::LabelTooLong => {
                formatter.write_str("hostname label exceeds the 63-byte DNS label limit")
            }
            Self::TooLong => formatter.write_str("hostname exceeds the maximum DNS length"),
            Self::WhitespaceNotAllowed => {
                formatter.write_str("direct endpoint must not contain whitespace")
            }
            Self::ControlOrBidiCharacter => {
                formatter.write_str("hostname must not contain control or invisible characters")
            }
            Self::UrlNotAllowed => {
                formatter.write_str("enter a hostname or address without a URL scheme such as https://")
            }
            Self::CredentialsNotAllowed => {
                formatter.write_str("direct endpoint must not contain credentials or '@'")
            }
            Self::PathNotAllowed => {
                formatter.write_str("direct endpoint must not contain a path, query, or fragment")
            }
            Self::IpLiteralNotAllowed => {
                formatter.write_str("hostname field cannot contain an IP address")
            }
            Self::MissingPortForIp => {
                formatter.write_str("manual IP address must include an explicit port (for example 198.51.100.10:7777)")
            }
            Self::InvalidPort => {
                formatter.write_str("port must be a decimal number between 1 and 65535")
            }
            Self::InvalidHostname => formatter.write_str(
                "hostname must be a valid DNS name, single label, .local name, or internationalized domain name",
            ),
            Self::IneligibleAddress(reason) => write!(formatter, "{reason}"),
        }
    }
}

impl std::error::Error for EndpointParseError {}

/// A validated direct hostname preserving its original display spelling
/// alongside its canonical UTS #46 ASCII lookup form.
///
/// - `display()` preserves user case and Unicode (e.g. `Büro.Example.` or
///   `Workstation.Local`) for previews, `/serve`, CLI output, thin-client
///   display, and stored Remotes.
/// - `lookup_name()` and `canonical_ascii()` return the lowercased UTS #46
///   ASCII form **preserving any trailing `.`** so absolute DNS lookup
///   semantics are never lost and relative vs absolute names stay distinct.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DirectHostname {
    display: String,
    canonical_ascii: String,
}

impl TryFrom<String> for DirectHostname {
    type Error = EndpointParseError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse_exact(&value)
    }
}

impl From<DirectHostname> for String {
    fn from(value: DirectHostname) -> Self {
        value.display
    }
}

impl fmt::Display for DirectHostname {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.display)
    }
}

impl DirectHostname {
    /// Parses user-entered hostname text (trimming outer whitespace first).
    pub fn parse(input: &str) -> Result<Self, EndpointParseError> {
        Self::parse_exact(input.trim())
    }

    /// Parses an exact wire or stored hostname with no surrounding whitespace.
    pub fn parse_exact(input: &str) -> Result<Self, EndpointParseError> {
        validate_common_host_chars(input)?;
        if input.contains('[') || input.contains(']') || input.contains(':') {
            return Err(classify_colon_or_bracket_host(input));
        }
        if input.contains('%') {
            return Err(EndpointParseError::InvalidHostname);
        }
        if input == "." {
            return Err(EndpointParseError::InvalidHostname);
        }

        let canonical_ascii = Uts46::new()
            .to_ascii(
                input.as_bytes(),
                AsciiDenyList::STD3,
                Hyphens::CheckFirstLast,
                DnsLength::Ignore,
            )
            .map_err(|_| EndpointParseError::InvalidHostname)?
            .into_owned();

        validate_ascii_hostname(&canonical_ascii)?;

        Ok(Self {
            display: input.to_owned(),
            canonical_ascii,
        })
    }

    /// Preserved user spelling for previews, `/serve`, CLI, thin-client
    /// display, and stored Remotes.
    pub fn display(&self) -> &str {
        &self.display
    }

    /// Canonical lowercased UTS #46 ASCII form, preserving a single trailing
    /// `.` when the name is absolute.
    pub fn canonical_ascii(&self) -> &str {
        &self.canonical_ascii
    }

    /// Exact ASCII host string passed to the OS resolver, preserving trailing
    /// `.` absolute lookup semantics.
    pub fn lookup_name(&self) -> &str {
        &self.canonical_ascii
    }

    /// Canonical ASCII form without any trailing root dot, used for HTTP proxy
    /// `NO_PROXY` / URI host matching.
    pub fn proxy_match_host(&self) -> &str {
        self.canonical_ascii
            .strip_suffix('.')
            .unwrap_or(&self.canonical_ascii)
    }

    /// Whether this hostname carries absolute DNS lookup semantics (trailing
    /// root dot).
    pub fn is_absolute(&self) -> bool {
        self.canonical_ascii.ends_with('.')
    }

    /// Whether this hostname is a single DNS label (e.g. `workstation` or
    /// `workstation.`).
    pub fn is_single_label(&self) -> bool {
        !self.proxy_match_host().contains('.')
    }

    /// Whether this hostname is in the `.local` mDNS namespace (`*.local` or
    /// `*.local.`).
    pub fn is_local(&self) -> bool {
        let stripped = self.proxy_match_host();
        stripped
            .rsplit_once('.')
            .is_some_and(|(_, tld)| tld == "local")
    }
}

/// Canonical deduplication and comparison key for a hostname endpoint:
/// lowercased UTS #46 ASCII (preserving trailing `.` absolute semantics) plus
/// effective ports.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct HostnameKey {
    pub canonical_ascii: String,
    pub ports: DirectPorts,
}

impl HostnameKey {
    pub fn new(host: &DirectHostname, ports: DirectPorts) -> Self {
        Self {
            canonical_ascii: host.canonical_ascii().to_owned(),
            ports,
        }
    }
}

/// Canonical deduplication and comparison key for an IP direct endpoint:
/// normalized IP address plus effective ports.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct IpEndpointKey {
    pub ip: IpAddr,
    pub ports: DirectPorts,
}

impl IpEndpointKey {
    pub fn new(ip: IpAddr, ports: DirectPorts) -> Self {
        Self {
            ip: ip.to_canonical(),
            ports,
        }
    }

    /// Canonical TCP socket address for this IP endpoint (normalized mapped
    /// IPv4, zero IPv6 scope/flowinfo).
    pub fn tcp_socket_addr(&self) -> SocketAddr {
        canonical_socket_addr(self.ip, self.ports.tcp.get())
    }
}

/// Canonical key across all direct way kinds (IP or hostname), used to detect
/// overlap across origins and deduplicate dial candidates so any matching
/// endpoint is dialled once.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DirectEndpointKey {
    Ip(IpEndpointKey),
    Hostname(HostnameKey),
}

/// A parsed `HOST[:PORT]` specification for persistent configuration
/// (`serving.hostnames` / `/serve`) or CLI `--hostname HOST[:PORT]`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostnameSpec {
    pub host: DirectHostname,
    pub port_mode: HostnamePortMode,
}

impl HostnameSpec {
    /// Parses `HOST` (listener-following) or `HOST:PORT` (explicit TCP-only
    /// forwarding), trimming outer whitespace.
    pub fn parse(input: &str) -> Result<Self, EndpointParseError> {
        Self::parse_exact(input.trim())
    }

    /// Parses exact `HOST` or `HOST:PORT` with no surrounding whitespace.
    pub fn parse_exact(input: &str) -> Result<Self, EndpointParseError> {
        validate_common_host_chars(input)?;
        if input.contains('[') || input.contains(']') {
            return Err(classify_colon_or_bracket_host(input));
        }

        let mut colons = input.match_indices(':');
        match (colons.next(), colons.next()) {
            (None, _) => Ok(Self {
                host: DirectHostname::parse_exact(input)?,
                port_mode: HostnamePortMode::FollowListener,
            }),
            (Some((idx, _)), None) => {
                let host_part = &input[..idx];
                let port_part = &input[idx + 1..];
                let port = parse_strict_port(port_part)?;
                let host = DirectHostname::parse_exact(host_part)?;
                Ok(Self {
                    host,
                    port_mode: HostnamePortMode::Explicit(DirectPorts::tcp_only(port)),
                })
            }
            (Some(_), Some(_)) => Err(classify_colon_or_bracket_host(input)),
        }
    }

    /// Canonical deduplication key for configured hostnames (`canonical_ascii`
    /// plus `port_mode`), preserving absolute trailing `.` distinction.
    pub fn canonical_key(&self) -> (String, HostnamePortMode) {
        (self.host.canonical_ascii().to_owned(), self.port_mode)
    }

    /// Attaches an explicit external UDP port to an already-explicit TCP
    /// specification. Refuses bare listener-following specs because explicit
    /// forwarding never mixes with implicit listener ports.
    pub fn with_explicit_udp(mut self, udp: NonZeroU16) -> Result<Self, EndpointParseError> {
        match self.port_mode {
            HostnamePortMode::FollowListener => Err(EndpointParseError::InvalidPort),
            HostnamePortMode::Explicit(ports) => {
                self.port_mode = HostnamePortMode::Explicit(DirectPorts::dual(ports.tcp, udp));
                Ok(self)
            }
        }
    }

    /// Resolves effective ports for this specification given the current open
    /// Serving listener's ports (`None` when the listener is closed).
    pub const fn resolve_effective(
        &self,
        listener_ports: Option<DirectPorts>,
    ) -> Option<DirectPorts> {
        self.port_mode.resolve_effective(listener_ports)
    }

    /// Materializes this specification into a concrete [`DirectHostnameEndpoint`]
    /// with `provenance` against `listener_ports`.
    pub fn materialize(
        &self,
        provenance: HostnameProvenance,
        listener_ports: Option<DirectPorts>,
    ) -> Option<DirectHostnameEndpoint> {
        let ports = self.resolve_effective(listener_ports)?;
        Some(DirectHostnameEndpoint {
            host: self.host.clone(),
            ports,
            provenance,
            follows_listener: self.port_mode.follows_listener(),
        })
    }
}

impl fmt::Display for HostnameSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.port_mode {
            HostnamePortMode::FollowListener => formatter.write_str(self.host.display()),
            HostnamePortMode::Explicit(ports) => match ports.udp {
                Some(udp) => write!(
                    formatter,
                    "{}:{} (udp {})",
                    self.host.display(),
                    ports.tcp,
                    udp
                ),
                None => write!(formatter, "{}:{}", self.host.display(), ports.tcp),
            },
        }
    }
}

/// Validates a single `serving.hostnames` setting entry (`HOST[:PORT]`) and
/// returns its trimmed display spelling when valid.
pub fn parse_serving_hostname(entry: &str) -> Result<String, EndpointParseError> {
    let spec = HostnameSpec::parse(entry)?;
    Ok(spec.to_string())
}

/// Whether `entry` is a valid `serving.hostnames` entry.
pub fn holdable_serving_hostname(entry: &str) -> Option<String> {
    parse_serving_hostname(entry).ok()
}

/// Filters `entries` to valid `serving.hostnames` entries, preserving each
/// first entry's display spelling while deduplicating by canonical UTS #46
/// ASCII form + port mode and bounding to [`MAX_DIRECT_HOSTNAMES`] (`16`).
pub fn holdable_serving_hostnames(entries: Vec<String>) -> Vec<String> {
    let mut held = Vec::with_capacity(entries.len().min(MAX_DIRECT_HOSTNAMES));
    let mut seen = HashSet::with_capacity(entries.len().min(MAX_DIRECT_HOSTNAMES));
    for entry in entries {
        if held.len() >= MAX_DIRECT_HOSTNAMES {
            break;
        }
        if let Ok(spec) = HostnameSpec::parse(&entry)
            && seen.insert(spec.canonical_key())
        {
            held.push(spec.to_string());
        }
    }
    held
}

/// An explicit manual IP endpoint (`A.B.C.D:PORT` or `[IPV6]:PORT`), validated
/// against [`DirectAddressPolicy`]. Always TCP-only unless an explicit UDP port
/// is supplied; never infers UDP forwarding.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct ManualIpEndpoint {
    pub ip: IpAddr,
    pub ports: DirectPorts,
}

impl ManualIpEndpoint {
    /// Parses a canonical IPv4 or bracketed IPv6 socket address under `policy`.
    pub fn parse(input: &str, policy: DirectAddressPolicy) -> Result<Self, EndpointParseError> {
        Self::parse_exact(input.trim(), policy)
    }

    /// Parses an exact canonical IPv4 or bracketed IPv6 socket address under
    /// `policy` with no surrounding whitespace.
    pub fn parse_exact(
        input: &str,
        policy: DirectAddressPolicy,
    ) -> Result<Self, EndpointParseError> {
        validate_common_host_chars(input)?;
        if input.contains('%') {
            return Err(EndpointParseError::IneligibleAddress(
                DirectAddressRejection::InterfaceScope,
            ));
        }

        let (host_part, port_part) = if let Some(rest) = input.strip_prefix('[') {
            let (addr, after_bracket) = rest
                .split_once(']')
                .ok_or(EndpointParseError::InvalidHostname)?;
            if after_bracket.is_empty() {
                return Err(EndpointParseError::MissingPortForIp);
            }
            let port_part = after_bracket
                .strip_prefix(':')
                .ok_or(EndpointParseError::InvalidPort)?;
            if addr.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(EndpointParseError::InvalidHostname);
            }
            (format!("[{addr}]"), port_part)
        } else {
            if input.parse::<std::net::Ipv6Addr>().is_ok() {
                return Err(EndpointParseError::MissingPortForIp);
            }
            let Some((host, port)) = input.rsplit_once(':') else {
                if input.parse::<Ipv4Addr>().is_ok() {
                    return Err(EndpointParseError::MissingPortForIp);
                }
                return Err(EndpointParseError::InvalidHostname);
            };
            if host.parse::<Ipv4Addr>().is_err() {
                return Err(EndpointParseError::InvalidHostname);
            }
            (host.to_owned(), port)
        };

        let port = parse_strict_port(port_part)?;
        let raw: SocketAddr = format!("{host_part}:{port}")
            .parse()
            .map_err(|_| EndpointParseError::InvalidHostname)?;
        let normalized = policy
            .normalize_socket_addr(raw)
            .map_err(EndpointParseError::IneligibleAddress)?;
        Ok(Self {
            ip: normalized.ip(),
            ports: DirectPorts::tcp_only(port),
        })
    }

    /// Attaches an explicit external UDP port to this manual IP endpoint.
    pub const fn with_explicit_udp(mut self, udp: NonZeroU16) -> Self {
        self.ports = DirectPorts::dual(self.ports.tcp, udp);
        self
    }

    /// Canonical key for deduplication and overlap detection.
    pub fn key(&self) -> IpEndpointKey {
        IpEndpointKey::new(self.ip, self.ports)
    }

    /// TCP socket address of this endpoint.
    pub fn tcp_socket_addr(&self) -> SocketAddr {
        self.key().tcp_socket_addr()
    }
}

impl fmt::Display for ManualIpEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.ports.udp {
            Some(udp) => write!(formatter, "{} (udp {})", self.tcp_socket_addr(), udp),
            None => write!(formatter, "{}", self.tcp_socket_addr()),
        }
    }
}

/// A manual direct endpoint parsed from a unified user input field that accepts
/// either an explicit IP socket address or a `HOST[:PORT]` hostname, while
/// strictly rejecting URLs, disguised IPs, and ineligible IP addresses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManualEndpoint {
    Ip(ManualIpEndpoint),
    Hostname(HostnameSpec),
}

impl ManualEndpoint {
    /// Parses either a canonical manual IP endpoint or a hostname spec under
    /// `policy`.
    pub fn parse(input: &str, policy: DirectAddressPolicy) -> Result<Self, EndpointParseError> {
        let trimmed = input.trim();
        validate_common_host_chars(trimmed)?;

        if trimmed.starts_with('[') || trimmed.matches(':').count() >= 2 {
            return ManualIpEndpoint::parse_exact(trimmed, policy).map(Self::Ip);
        }

        let host_candidate = trimmed.split_once(':').map_or(trimmed, |(host, _)| host);
        if host_candidate.parse::<Ipv4Addr>().is_ok() {
            return ManualIpEndpoint::parse_exact(trimmed, policy).map(Self::Ip);
        }

        HostnameSpec::parse_exact(trimmed).map(Self::Hostname)
    }
}

/// A materialized hostname direct way with concrete effective ports and
/// provenance, ready for invites, live updates, stored Remotes, previews, and
/// dialling.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DirectHostnameEndpoint {
    pub host: DirectHostname,
    pub ports: DirectPorts,
    pub provenance: HostnameProvenance,
    /// Whether `ports` was resolved from a listener-following bare entry rather
    /// than explicit external forwarding.
    pub follows_listener: bool,
}

impl DirectHostnameEndpoint {
    /// Canonical key (`canonical_ascii` + effective `ports`).
    pub fn key(&self) -> HostnameKey {
        HostnameKey::new(&self.host, self.ports)
    }

    /// Unified canonical direct-endpoint key.
    pub fn direct_key(&self) -> DirectEndpointKey {
        DirectEndpointKey::Hostname(self.key())
    }
}

impl fmt::Display for DirectHostnameEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.ports.udp {
            Some(udp) => write!(
                formatter,
                "{}:{} (udp {})",
                self.host.display(),
                self.ports.tcp,
                udp
            ),
            None => write!(formatter, "{}:{}", self.host.display(), self.ports.tcp),
        }
    }
}

/// A materialized IP direct way with concrete ports and provenance.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DirectIpEndpoint {
    pub ip: IpAddr,
    pub ports: DirectPorts,
    pub provenance: IpProvenance,
}

impl DirectIpEndpoint {
    /// Constructs a normalized IP direct endpoint under `policy`.
    pub fn new(
        address: SocketAddr,
        udp: Option<NonZeroU16>,
        provenance: IpProvenance,
        policy: DirectAddressPolicy,
    ) -> Result<Self, DirectAddressRejection> {
        let normalized = policy.normalize_socket_addr(address)?;
        let tcp = NonZeroU16::new(normalized.port()).ok_or(DirectAddressRejection::ZeroPort)?;
        Ok(Self {
            ip: normalized.ip(),
            ports: DirectPorts { tcp, udp },
            provenance,
        })
    }

    /// Canonical key (`ip` + effective `ports`).
    pub fn key(&self) -> IpEndpointKey {
        IpEndpointKey::new(self.ip, self.ports)
    }

    /// Unified canonical direct-endpoint key.
    pub fn direct_key(&self) -> DirectEndpointKey {
        DirectEndpointKey::Ip(self.key())
    }

    /// TCP socket address of this endpoint.
    pub fn tcp_socket_addr(&self) -> SocketAddr {
        self.key().tcp_socket_addr()
    }
}

impl fmt::Display for DirectIpEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.ports.udp {
            Some(udp) => write!(formatter, "{} (udp {})", self.tcp_socket_addr(), udp),
            None => write!(formatter, "{}", self.tcp_socket_addr()),
        }
    }
}

fn canonical_socket_addr(ip: IpAddr, port: u16) -> SocketAddr {
    match ip.to_canonical() {
        IpAddr::V4(v4) => SocketAddr::V4(SocketAddrV4::new(v4, port)),
        IpAddr::V6(v6) => SocketAddr::V6(SocketAddrV6::new(v6, port, 0, 0)),
    }
}

fn validate_common_host_chars(input: &str) -> Result<(), EndpointParseError> {
    if input.is_empty() {
        return Err(EndpointParseError::Empty);
    }
    if input.len() > MAX_HOSTNAME_INPUT_BYTES {
        return Err(EndpointParseError::TooLong);
    }
    if input.contains("://") {
        return Err(EndpointParseError::UrlNotAllowed);
    }
    if input.contains('@') {
        return Err(EndpointParseError::CredentialsNotAllowed);
    }
    if input.contains('/') || input.contains('\\') || input.contains('?') || input.contains('#') {
        return Err(EndpointParseError::PathNotAllowed);
    }
    for ch in input.chars() {
        if ch.is_whitespace() {
            return Err(EndpointParseError::WhitespaceNotAllowed);
        }
        if ch.is_control() || is_forbidden_format_char(ch) {
            return Err(EndpointParseError::ControlOrBidiCharacter);
        }
    }
    Ok(())
}

fn is_forbidden_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

fn classify_colon_or_bracket_host(input: &str) -> EndpointParseError {
    let stripped = input
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']').map(|(addr, _)| addr))
        .unwrap_or(input);
    let without_zone = stripped.split_once('%').map_or(stripped, |(addr, _)| addr);
    if without_zone.parse::<std::net::Ipv6Addr>().is_ok() {
        return EndpointParseError::IpLiteralNotAllowed;
    }
    if let Some((prefix, _)) = without_zone.rsplit_once(':')
        && prefix.parse::<std::net::Ipv6Addr>().is_ok()
    {
        return EndpointParseError::IpLiteralNotAllowed;
    }
    EndpointParseError::InvalidHostname
}

fn parse_strict_port(port_str: &str) -> Result<NonZeroU16, EndpointParseError> {
    if port_str.is_empty()
        || port_str.len() > 5
        || port_str.starts_with('0')
        || !port_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(EndpointParseError::InvalidPort);
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| EndpointParseError::InvalidPort)?;
    NonZeroU16::new(port).ok_or(EndpointParseError::InvalidPort)
}

fn validate_ascii_hostname(canonical_ascii: &str) -> Result<(), EndpointParseError> {
    if canonical_ascii.is_empty() || canonical_ascii == "." || canonical_ascii.ends_with("..") {
        return Err(EndpointParseError::InvalidHostname);
    }
    let without_root = canonical_ascii.strip_suffix('.').unwrap_or(canonical_ascii);
    if without_root.is_empty() {
        return Err(EndpointParseError::InvalidHostname);
    }

    let mut last_label = "";
    for label in without_root.split('.') {
        if label.is_empty() {
            return Err(EndpointParseError::InvalidHostname);
        }
        if label.len() > MAX_DNS_LABEL_BYTES {
            return Err(EndpointParseError::LabelTooLong);
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(EndpointParseError::InvalidHostname);
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(EndpointParseError::InvalidHostname);
        }
        last_label = label;
    }

    if without_root.len() > MAX_DNS_NAME_ASCII_BYTES {
        return Err(EndpointParseError::TooLong);
    }

    if without_root.parse::<IpAddr>().is_ok() || ends_in_a_number(last_label) {
        return Err(EndpointParseError::IpLiteralNotAllowed);
    }

    Ok(())
}

fn ends_in_a_number(last_label: &str) -> bool {
    if last_label.is_empty() {
        return false;
    }
    if last_label.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(hex) = last_label.strip_prefix("0x") {
        return hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}
