//! Shared hostname and manual direct-endpoint model, parser, canonical keying,
//! and staged offer/display projection (ADR-0119, #506).
//!
//! Staged behind internal interfaces for the Phase 1 invite (`#1172`), live
//! update (`#507`), UI/CLI/settings controls (`#1176`), and coordinated
//! cutover (`#1177`) integrations. Active pairing wire types and floor `147`
//! remain unchanged until cutover.
//!
//! Core invariants:
//! - Accepts single-label names, ordinary DNS names, `.local` names, absolute
//!   names (trailing `.`), and internationalized domain names via UTS #46 IDNA.
//! - Preserves exact display spelling (case and Unicode) for previews, `/serve`,
//!   CLI output, thin-client display, and stored remotes, while keying and
//!   comparing by lowercased canonical ASCII form (preserving trailing `.` for
//!   absolute DNS lookup semantics) plus effective ports.
//! - Validates label syntax and DNS lengths (1–63 bytes per label, <= 253 ASCII
//!   bytes excluding optional trailing root dot) AFTER IDNA conversion.
//! - Rejects URLs, credentials, paths, queries, fragments, control/bidi spoofing
//!   characters, invalid ports (`0` or `> 65535` or leading zeros), IP literals
//!   in name fields, and disguised IPs (decimal integers, hex, octal, shorthand
//!   dotted IPv4, fullwidth digits, numeric TLDs).
//! - Separates listener-following bare names (`HOST`) from explicitly forwarded
//!   endpoints (`HOST:PORT` or manual IP:PORT). An explicit external TCP port is
//!   TCP-only unless an external UDP port is also given; a manual endpoint never
//!   infers UDP forwarding.
//! - Distinguishes persistent (`Persistent` / `Automatic`) from invite-only
//!   (`InviteOnly` / `Manual`) provenance: rejects duplicates within the same
//!   provenance, preserves manual provenance independently on overlap, and
//!   deduplicates by canonical key when building a dial plan.
//! - Emits zero direct ways while the Serving listener is closed (including
//!   manual IPs and explicit `HOST:PORT` extras), while still allowing
//!   relay-only or WSL-only offers.
//! - Never turns a suggested machine display name into a dialable way.

use std::{
    collections::HashSet,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    num::NonZeroU16,
};

use idna::uts46::{AsciiDenyList, DnsLength, Hyphens, Uts46};
use serde::{Deserialize, Serialize};
use shaman_identity::Fingerprint;

use crate::{
    DirectAddressPolicy, DirectAddressRejection, MAX_DIRECT_ADDRESSES,
    invite_v2::shown_invite_hostname,
};

/// Maximum direct hostnames staged in a single Serving offer (Spec #1168,
/// ADR-0119). Offers exceeding this bound are rejected locally without
/// truncation.
pub const MAX_DIRECT_HOSTNAMES: usize = 16;

/// Maximum Relays staged in a single Serving offer (Spec #1168, ADR-0119).
/// Matches [`shaman_protocol::MAX_TOLD_RELAYS`]. Offers exceeding this bound
/// are rejected locally without truncation.
pub const MAX_RELAYS: usize = shaman_protocol::MAX_TOLD_RELAYS;

/// Maximum host-only WSL vsock ways staged in a single Serving offer
/// (Spec #1168, ADR-0103).
pub const MAX_WSL_WAYS: usize = 1;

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

        // Convert via UTS #46 IDNA with STD3 ASCII rules and first/last hyphen
        // checks, delegating DNS label and total-length classification to
        // `validate_ascii_hostname` so `LabelTooLong` and `TooLong` are
        // reported distinctly from syntax errors.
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
            // Two or more colons: either an unbracketed IPv6 literal or malformed.
            (Some(_), Some(_)) => Err(classify_colon_or_bracket_host(input)),
        }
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
            // Unbracketed IPv6 literal without port?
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

        // Bracketed IPv6 or multi-colon input belongs strictly to the IP path.
        if trimmed.starts_with('[') || trimmed.matches(':').count() >= 2 {
            return ManualIpEndpoint::parse_exact(trimmed, policy).map(Self::Ip);
        }

        // Strict dotted-quad IPv4 (with or without port) belongs to the IP path.
        let host_candidate = trimmed.split_once(':').map_or(trimmed, |(host, _)| host);
        if host_candidate.parse::<Ipv4Addr>().is_ok() {
            return ManualIpEndpoint::parse_exact(trimmed, policy).map(Self::Ip);
        }

        // Everything else goes through the strict hostname parser (which rejects
        // disguised IPs like 2130706433, 0x7f000001, 127.1, 0177.0.0.1, etc.).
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

/// One staged direct way (either a literal IP endpoint or a hostname endpoint),
/// carrying provenance and dual-port readiness.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StagedDirectWay {
    Ip(DirectIpEndpoint),
    Hostname(DirectHostnameEndpoint),
}

impl StagedDirectWay {
    /// Canonical key used for overlap detection and dial deduplication.
    pub fn key(&self) -> DirectEndpointKey {
        match self {
            Self::Ip(ip) => ip.direct_key(),
            Self::Hostname(host) => host.direct_key(),
        }
    }

    /// Whether this direct way has manual / invite-only provenance.
    pub const fn is_manual(&self) -> bool {
        match self {
            Self::Ip(ip) => ip.provenance.is_manual(),
            Self::Hostname(host) => host.provenance.is_manual(),
        }
    }

    /// Effective ports of this direct way.
    pub const fn ports(&self) -> DirectPorts {
        match self {
            Self::Ip(ip) => ip.ports,
            Self::Hostname(host) => host.ports,
        }
    }
}

impl fmt::Display for StagedDirectWay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ip(ip) => ip.fmt(formatter),
            Self::Hostname(host) => host.fmt(formatter),
        }
    }
}

/// One staged way across all carriers (direct IP/hostname, WSL vsock, or
/// Relay), staged for `#1172`, `#507`, `#1176`, and `#1177` without altering
/// the live floor-147 [`shaman_protocol::Way`] wire enum.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StagedWay {
    Direct(StagedDirectWay),
    Wsl { port: u32 },
    Relay(String),
}

impl fmt::Display for StagedWay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct(direct) => direct.fmt(formatter),
            Self::Wsl { port } => write!(formatter, "WSL vsock {port}"),
            Self::Relay(address) => write!(formatter, "Relay {address}"),
        }
    }
}

/// Inputs for composing a staged direct + relay + WSL offer shared across
/// `/serve`, CLI `shaman serve invite`, invite preview, and pair-back fixtures.
#[derive(Clone, Debug, Default)]
pub struct StagedOfferInput {
    /// Actual bound port(s) of the open Serving listener, or `None` when the
    /// network listener is closed. In Phase 1 `udp` is `None`.
    pub listener_ports: Option<DirectPorts>,
    /// Live automatic listener IP addresses (from `DirectAddressMonitor`).
    pub automatic_ips: Vec<SocketAddr>,
    /// Persistent configured hostnames (`serving.hostnames` / `/serve`).
    pub persistent_hostnames: Vec<HostnameSpec>,
    /// Whether `--no-addresses` (or its `/serve` equivalent) omits automatic
    /// direct ways from this invite alone while keeping explicit extras,
    /// relays, and WSL.
    pub omit_automatic_direct: bool,
    /// Invite-only manual hostnames (`shaman serve invite --hostname`).
    pub invite_only_hostnames: Vec<HostnameSpec>,
    /// Invite-only manual IP endpoints.
    pub manual_ips: Vec<ManualIpEndpoint>,
    /// Offered Relay addresses (canonical).
    pub relays: Vec<String>,
    /// Optional host-only WSL vsock port.
    pub wsl_port: Option<u32>,
    /// Eligibility policy for IP addresses (`STANDARD` in production).
    pub policy: DirectAddressPolicy,
}

/// Why staging an offer was rejected locally (never silently truncated).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StagedOfferError {
    /// Manual direct ways (manual IP endpoints or invite-only hostnames,
    /// whether bare or with an explicit port) were requested while the Serving
    /// listener is closed. Closed listeners advertise no network direct ways
    /// (Spec #1168, ADR-0119).
    ListenerClosedForManualDirectWays,
    /// Two entries within the same provenance resolved to the same canonical key.
    DuplicateWithinProvenance { display: String },
    /// Direct IP endpoints exceeded [`MAX_DIRECT_ADDRESSES`] (64).
    TooManyDirectAddresses { count: usize, limit: usize },
    /// Direct hostnames exceeded [`MAX_DIRECT_HOSTNAMES`] (16).
    TooManyHostnames { count: usize, limit: usize },
    /// Offered Relays exceeded [`MAX_RELAYS`] (16).
    TooManyRelays { count: usize, limit: usize },
    /// A manual IP endpoint failed eligibility validation under the active
    /// [`DirectAddressPolicy`].
    IneligibleManualAddress {
        address: SocketAddr,
        reason: DirectAddressRejection,
    },
    /// The offer contains no usable direct, WSL, or Relay way.
    NoUsableWay,
}

impl fmt::Display for StagedOfferError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ListenerClosedForManualDirectWays => formatter.write_str(
                "cannot offer direct ways while the serving listener is off; turn the serving \
                 listener on, or offer a relay or WSL way instead",
            ),
            Self::DuplicateWithinProvenance { display } => {
                write!(
                    formatter,
                    "duplicate direct way {display} in the same offer"
                )
            }
            Self::TooManyDirectAddresses { count, limit } => write!(
                formatter,
                "offer has {count} direct addresses, exceeding the {limit}-address limit; omit \
                 automatic addresses with --no-addresses or reduce manual endpoints"
            ),
            Self::TooManyHostnames { count, limit } => write!(
                formatter,
                "offer has {count} direct hostnames, exceeding the {limit}-hostname limit; remove \
                 extra hostnames before issuing"
            ),
            Self::TooManyRelays { count, limit } => write!(
                formatter,
                "offer has {count} relays, exceeding the {limit}-relay limit; remove extra relays \
                 before issuing"
            ),
            Self::IneligibleManualAddress { address, reason } => {
                write!(
                    formatter,
                    "manual address {address} is not eligible: {reason}"
                )
            }
            Self::NoUsableWay => formatter.write_str(
                "offer has no usable way; turn the serving listener on or serve through a relay",
            ),
        }
    }
}

impl std::error::Error for StagedOfferError {}

/// A validated staged offer preserving independent automatic/persistent and
/// manual/invite-only provenances while deduplicating dial targets by canonical
/// key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedOffer {
    pub ways: Vec<StagedWay>,
}

impl StagedOffer {
    /// Builds a staged offer from `input`, enforcing listener opt-out,
    /// provenance-scoped uniqueness, cross-provenance overlap preservation,
    /// 64-IP / 16-hostname limits (never truncating), and non-emptiness.
    ///
    /// When `listener_ports` is `None` (network listener closed), zero direct
    /// ways are emitted: automatic IPs and persistent hostnames are withheld,
    /// explicit manual direct ways fail locally with
    /// [`StagedOfferError::ListenerClosedForManualDirectWays`], and relay-only
    /// or WSL-only offers remain valid.
    pub fn build(input: &StagedOfferInput) -> Result<Self, StagedOfferError> {
        let mut ways = Vec::new();
        let mut auto_ip_keys = HashSet::new();
        let mut manual_ip_keys = HashSet::new();
        let mut persistent_host_keys = HashSet::new();
        let mut invite_host_keys = HashSet::new();
        let mut relay_keys = HashSet::new();

        let mut ip_count = 0usize;
        let mut hostname_count = 0usize;

        match input.listener_ports {
            None => {
                // Closed or failed network listeners advertise no direct ways,
                // including manual IPs or explicit `HOST:PORT` extras (Spec #1168,
                // ADR-0119). Refuse explicit manual direct requests locally rather
                // than silently dropping them.
                if !input.manual_ips.is_empty() || !input.invite_only_hostnames.is_empty() {
                    return Err(StagedOfferError::ListenerClosedForManualDirectWays);
                }
            }
            Some(listener_ports) => {
                // 1. Automatic listener IPs and persistent configured hostnames
                //    (omitted for this invite when `--no-addresses` is set).
                if !input.omit_automatic_direct {
                    for &raw_addr in &input.automatic_ips {
                        let Ok(endpoint) = DirectIpEndpoint::new(
                            raw_addr,
                            listener_ports.udp,
                            IpProvenance::Automatic,
                            input.policy,
                        ) else {
                            continue;
                        };
                        if auto_ip_keys.insert(endpoint.key()) {
                            ip_count += 1;
                            ways.push(StagedWay::Direct(StagedDirectWay::Ip(endpoint)));
                        }
                    }

                    for spec in &input.persistent_hostnames {
                        if let Some(endpoint) =
                            spec.materialize(HostnameProvenance::Persistent, Some(listener_ports))
                        {
                            if !persistent_host_keys.insert(endpoint.key()) {
                                return Err(StagedOfferError::DuplicateWithinProvenance {
                                    display: endpoint.to_string(),
                                });
                            }
                            hostname_count += 1;
                            ways.push(StagedWay::Direct(StagedDirectWay::Hostname(endpoint)));
                        }
                    }
                }

                // 2. Invite-only manual IP endpoints (kept even with --no-addresses
                //    while the network listener is open).
                for manual_ip in &input.manual_ips {
                    let tcp_addr = manual_ip.tcp_socket_addr();
                    let endpoint = DirectIpEndpoint::new(
                        tcp_addr,
                        manual_ip.ports.udp,
                        IpProvenance::Manual,
                        input.policy,
                    )
                    .map_err(|reason| {
                        StagedOfferError::IneligibleManualAddress {
                            address: tcp_addr,
                            reason,
                        }
                    })?;
                    if !manual_ip_keys.insert(endpoint.key()) {
                        return Err(StagedOfferError::DuplicateWithinProvenance {
                            display: endpoint.to_string(),
                        });
                    }
                    ip_count += 1;
                    ways.push(StagedWay::Direct(StagedDirectWay::Ip(endpoint)));
                }

                // 3. Invite-only manual hostnames (kept even with --no-addresses
                //    while the network listener is open). Bare invite-only names
                //    default to the listener's actual bound port(s) at issuance.
                for spec in &input.invite_only_hostnames {
                    let endpoint = spec
                        .materialize(HostnameProvenance::InviteOnly, Some(listener_ports))
                        .expect("open listener_ports always materializes a HostnameSpec");
                    if !invite_host_keys.insert(endpoint.key()) {
                        return Err(StagedOfferError::DuplicateWithinProvenance {
                            display: endpoint.to_string(),
                        });
                    }
                    hostname_count += 1;
                    ways.push(StagedWay::Direct(StagedDirectWay::Hostname(endpoint)));
                }
            }
        }

        // Enforce offer limits locally with remedies, never silently truncating.
        if ip_count > MAX_DIRECT_ADDRESSES {
            return Err(StagedOfferError::TooManyDirectAddresses {
                count: ip_count,
                limit: MAX_DIRECT_ADDRESSES,
            });
        }
        if hostname_count > MAX_DIRECT_HOSTNAMES {
            return Err(StagedOfferError::TooManyHostnames {
                count: hostname_count,
                limit: MAX_DIRECT_HOSTNAMES,
            });
        }

        // 4. Optional host-only WSL way.
        if let Some(port) = input.wsl_port.filter(|&port| port != 0) {
            ways.push(StagedWay::Wsl { port });
        }

        // 5. Offered Relays.
        let mut relay_count = 0usize;
        for relay in &input.relays {
            if relay_keys.insert(relay.clone()) {
                relay_count += 1;
                ways.push(StagedWay::Relay(relay.clone()));
            }
        }
        if relay_count > MAX_RELAYS {
            return Err(StagedOfferError::TooManyRelays {
                count: relay_count,
                limit: MAX_RELAYS,
            });
        }

        if ways.is_empty() {
            return Err(StagedOfferError::NoUsableWay);
        }

        Ok(Self { ways })
    }

    /// Produces the deduplicated dial plan for this offer: WSL first, then
    /// direct ways deduplicated by [`DirectEndpointKey`] (so overlapping
    /// automatic/persistent and manual/invite-only entries are dialled once),
    /// then unique Relays.
    pub fn dial_plan(&self) -> Vec<StagedWay> {
        deduplicate_for_dialling(&self.ways)
    }

    /// Projects this offer into uniform display entries shared by `/serve`,
    /// CLI output, invite previews, and thin-client display fixtures.
    pub fn display_entries(&self) -> Vec<StagedWayDisplay> {
        self.ways.iter().map(StagedWayDisplay::from_way).collect()
    }
}

/// Deduplicates `ways` for dialling: WSL first, then direct ways deduplicated
/// by [`DirectEndpointKey`] (preserving first-seen order), then unique Relays.
///
/// Overlapping automatic/persistent and manual/invite-only endpoints remain
/// distinct in offers and stored Remotes, but are dialled only once.
pub fn deduplicate_for_dialling(ways: &[StagedWay]) -> Vec<StagedWay> {
    let mut wsl = Vec::new();
    let mut direct = Vec::new();
    let mut relays = Vec::new();
    let mut seen_direct = HashSet::new();
    let mut seen_relays = HashSet::new();
    let mut seen_wsl = HashSet::new();

    for way in ways {
        match way {
            StagedWay::Wsl { port } => {
                if seen_wsl.insert(*port) {
                    wsl.push(way.clone());
                }
            }
            StagedWay::Direct(endpoint) => {
                if seen_direct.insert(endpoint.key()) {
                    direct.push(way.clone());
                }
            }
            StagedWay::Relay(relay) => {
                if seen_relays.insert(relay.clone()) {
                    relays.push(way.clone());
                }
            }
        }
    }

    wsl.into_iter().chain(direct).chain(relays).collect()
}

/// Uniform display projection for a [`StagedWay`], exercised across `/serve`,
/// CLI, invite preview, and thin-client display fixtures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedWayDisplay {
    /// Exact user-facing address text preserving hostname spelling (case,
    /// Unicode IDNA, trailing `.`) and formatted ports.
    pub address: String,
    /// Machine-readable kind label (`"direct_ip"`, `"direct_hostname"`,
    /// `"wsl"`, `"relay"`).
    pub kind: &'static str,
    /// Provenance label (`"automatic"`, `"persistent"`, `"manual"`,
    /// `"invite_only"`, `"wsl"`, `"relay"`).
    pub provenance: &'static str,
    /// Port mode description for direct ways (e.g. `"follows listener"`,
    /// `"explicit TCP"`, `"explicit TCP + UDP"`).
    pub port_note: Option<&'static str>,
    /// Whether a thin Client (phone) can dial this way.
    pub dialable_on_thin_client: bool,
}

impl StagedWayDisplay {
    pub fn from_way(way: &StagedWay) -> Self {
        match way {
            StagedWay::Direct(StagedDirectWay::Ip(ip)) => Self {
                address: ip.to_string(),
                kind: "direct_ip",
                provenance: match ip.provenance {
                    IpProvenance::Automatic => "automatic",
                    IpProvenance::Manual => "manual",
                },
                port_note: Some(match (ip.provenance, ip.ports.udp) {
                    (IpProvenance::Automatic, None) => "listener TCP",
                    (IpProvenance::Automatic, Some(_)) => "listener TCP + UDP",
                    (IpProvenance::Manual, None) => "explicit TCP",
                    (IpProvenance::Manual, Some(_)) => "explicit TCP + UDP",
                }),
                dialable_on_thin_client: true,
            },
            StagedWay::Direct(StagedDirectWay::Hostname(host)) => Self {
                address: host.to_string(),
                kind: "direct_hostname",
                provenance: match host.provenance {
                    HostnameProvenance::Persistent => "persistent",
                    HostnameProvenance::InviteOnly => "invite_only",
                },
                port_note: Some(match (host.follows_listener, host.ports.udp) {
                    (true, None) => "follows listener",
                    (true, Some(_)) => "follows listener (TCP + UDP)",
                    (false, None) => "explicit TCP",
                    (false, Some(_)) => "explicit TCP + UDP",
                }),
                dialable_on_thin_client: true,
            },
            StagedWay::Wsl { port } => Self {
                address: format!("WSL vsock {port}"),
                kind: "wsl",
                provenance: "wsl",
                port_note: None,
                dialable_on_thin_client: false,
            },
            StagedWay::Relay(relay) => Self {
                address: relay.clone(),
                kind: "relay",
                provenance: "relay",
                port_note: None,
                dialable_on_thin_client: true,
            },
        }
    }
}

/// Staged preview of an Invite keeping the suggested machine name strictly
/// display-only and separate from dialable ways (ADR-0119, #506).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedInvitePreview {
    /// Sanitised display-only suggested machine name. Never used as a dial
    /// target or resolved via DNS.
    pub suggested_name: String,
    /// Full 32-byte serving identity pin.
    pub server_pin: Fingerprint,
    /// Offered ways in display form, preserving hostname spelling.
    pub ways: Vec<StagedWayDisplay>,
    /// Underlying staged ways that may be dialled (never includes
    /// `suggested_name`).
    dial_ways: Vec<StagedWay>,
}

impl StagedInvitePreview {
    /// Builds a staged preview from an untrusted `raw_suggested_name`, the
    /// serving pin, and an explicit [`StagedOffer`].
    ///
    /// Even if `raw_suggested_name` happens to be a valid DNS name (for example
    /// `workstation.example`), it is kept strictly in `suggested_name` and is
    /// never added to `dial_ways`.
    pub fn from_offer(
        raw_suggested_name: &str,
        server_pin: Fingerprint,
        offer: &StagedOffer,
    ) -> Self {
        Self::from_ways(raw_suggested_name, server_pin, &offer.ways)
    }

    /// Builds a staged preview directly from sanitized staged ways while
    /// keeping `raw_suggested_name` display-only and never adding it to
    /// `dial_ways`.
    pub fn from_ways(
        raw_suggested_name: &str,
        server_pin: Fingerprint,
        ways: &[StagedWay],
    ) -> Self {
        Self {
            suggested_name: shown_invite_hostname(raw_suggested_name, &server_pin),
            server_pin,
            ways: ways.iter().map(StagedWayDisplay::from_way).collect(),
            dial_ways: deduplicate_for_dialling(ways),
        }
    }

    /// Dialable ways carried by this preview (never derived from
    /// `suggested_name`).
    pub fn dial_ways(&self) -> &[StagedWay] {
        &self.dial_ways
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

/// Rejects Unicode invisible / bidi spoofing / formatting code points so they
/// cannot survive into preserved display spelling or alter visual presentation.
fn is_forbidden_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}' // soft hyphen
            | '\u{034F}' // combining grapheme joiner
            | '\u{061C}' // arabic letter mark
            | '\u{180E}' // mongolian vowel separator
            | '\u{200B}'..='\u{200F}' // ZWSP, ZWNJ, ZWJ, LRM, RLM
            | '\u{202A}'..='\u{202E}' // bidi embedding / override
            | '\u{2060}'..='\u{206F}' // word joiner, bidi isolates
            | '\u{FEFF}' // BOM / ZWNBSP
    )
}

fn classify_colon_or_bracket_host(input: &str) -> EndpointParseError {
    // Strip optional outer brackets and optional `:port` to check whether the
    // user supplied an IPv6 literal in a hostname field.
    let stripped = input
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']').map(|(addr, _)| addr))
        .unwrap_or(input);
    let without_zone = stripped.split_once('%').map_or(stripped, |(addr, _)| addr);
    if without_zone.parse::<std::net::Ipv6Addr>().is_ok() {
        return EndpointParseError::IpLiteralNotAllowed;
    }
    // Also detect unbracketed `ipv6:port` like `::1:7777` if the prefix before
    // the last colon is a valid IPv6 address.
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

    // Check syntax, empty labels, and the 63-byte DNS label limit after IDNA
    // conversion before checking the 253-byte total DNS name length limit.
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

    // Reject IP literals and disguised IPv4 forms AFTER IDNA conversion (so
    // fullwidth digits such as `１２７．０．０．１` or `０ｘ７ｆ０００００１`
    // are caught alongside ASCII `127.0.0.1`, `127.1`, `0177.0.0.1`,
    // `2130706433`, `0x7f000001`, and numeric TLDs).
    if without_root.parse::<IpAddr>().is_ok() || ends_in_a_number(last_label) {
        return Err(EndpointParseError::IpLiteralNotAllowed);
    }

    Ok(())
}

/// WHATWG URL "ends in a number" check (RFC 3696 / RFC 1123 / `inet_aton`
/// disguised IPv4 defense): rejects any hostname whose final label is all ASCII
/// digits or a `0x` hexadecimal literal.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_label_idna_local_and_absolute_names_preserving_spelling() {
        let cases = [
            // (input, expected_display, expected_ascii, is_single, is_local, is_abs)
            (
                "workstation",
                "workstation",
                "workstation",
                true,
                false,
                false,
            ),
            ("Mac-Mini", "Mac-Mini", "mac-mini", true, false, false),
            ("42box", "42box", "42box", true, false, false),
            ("0xhost", "0xhost", "0xhost", true, false, false),
            (
                "workstation.",
                "workstation.",
                "workstation.",
                true,
                false,
                true,
            ),
            (
                "Workstation.Local",
                "Workstation.Local",
                "workstation.local",
                false,
                true,
                false,
            ),
            (
                "workstation.local.",
                "workstation.local.",
                "workstation.local.",
                false,
                true,
                true,
            ),
            (
                "Box.Example.COM",
                "Box.Example.COM",
                "box.example.com",
                false,
                false,
                false,
            ),
            (
                "Box.Example.COM.",
                "Box.Example.COM.",
                "box.example.com.",
                false,
                false,
                true,
            ),
            (
                "Büro.Example",
                "Büro.Example",
                "xn--bro-hoa.example",
                false,
                false,
                false,
            ),
            (
                "Büro.Example.",
                "Büro.Example.",
                "xn--bro-hoa.example.",
                false,
                false,
                true,
            ),
            (
                "日本語.example",
                "日本語.example",
                "xn--wgv71a119e.example",
                false,
                false,
                false,
            ),
            (
                "127.0.0.1.example",
                "127.0.0.1.example",
                "127.0.0.1.example",
                false,
                false,
                false,
            ),
        ];

        for (input, display, ascii, single, local, abs) in cases {
            let parsed = DirectHostname::parse(input)
                .unwrap_or_else(|err| panic!("expected {input:?} to parse: {err}"));
            assert_eq!(parsed.display(), display, "display for {input:?}");
            assert_eq!(parsed.canonical_ascii(), ascii, "ascii for {input:?}");
            assert_eq!(parsed.lookup_name(), ascii, "lookup_name for {input:?}");
            assert_eq!(parsed.is_single_label(), single, "single for {input:?}");
            assert_eq!(parsed.is_local(), local, "local for {input:?}");
            assert_eq!(parsed.is_absolute(), abs, "absolute for {input:?}");

            // JSON round-trip preserves exact spelling and restores canonical ASCII.
            let json = serde_json::to_string(&parsed).unwrap();
            let round_tripped: DirectHostname = serde_json::from_str(&json).unwrap();
            assert_eq!(round_tripped, parsed, "serde round-trip for {input:?}");
        }
    }

    #[test]
    fn rejects_urls_credentials_paths_invalid_labels_lengths_ports_and_disguised_ips() {
        let invalid_hostnames = [
            // Empty / whitespace / control / bidi
            ("", EndpointParseError::Empty),
            ("   ", EndpointParseError::Empty),
            (
                "host name.example",
                EndpointParseError::WhitespaceNotAllowed,
            ),
            ("host\t.example", EndpointParseError::WhitespaceNotAllowed),
            (
                "host\u{202e}.example",
                EndpointParseError::ControlOrBidiCharacter,
            ),
            (
                "host\u{200b}.example",
                EndpointParseError::ControlOrBidiCharacter,
            ),
            (
                "host\u{0000}.example",
                EndpointParseError::ControlOrBidiCharacter,
            ),
            // URLs, credentials, paths, queries, fragments
            ("https://box.example", EndpointParseError::UrlNotAllowed),
            ("http://box.example", EndpointParseError::UrlNotAllowed),
            ("shaman://box.example", EndpointParseError::UrlNotAllowed),
            (
                "user@box.example",
                EndpointParseError::CredentialsNotAllowed,
            ),
            (
                "user:pass@box.example",
                EndpointParseError::CredentialsNotAllowed,
            ),
            ("box.example/path", EndpointParseError::PathNotAllowed),
            ("box.example?a=1", EndpointParseError::PathNotAllowed),
            ("box.example#frag", EndpointParseError::PathNotAllowed),
            ("box.example\\path", EndpointParseError::PathNotAllowed),
            // Syntax / invalid labels
            (".", EndpointParseError::InvalidHostname),
            ("..", EndpointParseError::InvalidHostname),
            (".box.example", EndpointParseError::InvalidHostname),
            ("box..example", EndpointParseError::InvalidHostname),
            ("box.example..", EndpointParseError::InvalidHostname),
            ("-box.example", EndpointParseError::InvalidHostname),
            ("box-.example", EndpointParseError::InvalidHostname),
            ("bad_label.example", EndpointParseError::InvalidHostname),
            ("xn---.example", EndpointParseError::InvalidHostname),
            ("box%20.example", EndpointParseError::InvalidHostname),
            // IP literals & disguised IPs (ASCII + fullwidth + trailing dot)
            ("192.168.1.20", EndpointParseError::IpLiteralNotAllowed),
            ("192.168.1.20.", EndpointParseError::IpLiteralNotAllowed),
            ("127.0.0.1", EndpointParseError::IpLiteralNotAllowed),
            ("::1", EndpointParseError::IpLiteralNotAllowed),
            ("[::1]", EndpointParseError::IpLiteralNotAllowed),
            ("2001:db8::1", EndpointParseError::IpLiteralNotAllowed),
            ("[2001:db8::1]", EndpointParseError::IpLiteralNotAllowed),
            ("fe80::1%en0", EndpointParseError::IpLiteralNotAllowed),
            ("2130706433", EndpointParseError::IpLiteralNotAllowed),
            ("2130706433.", EndpointParseError::IpLiteralNotAllowed),
            ("0", EndpointParseError::IpLiteralNotAllowed),
            ("0x7f000001", EndpointParseError::IpLiteralNotAllowed),
            ("0X7F000001", EndpointParseError::IpLiteralNotAllowed),
            ("0x7f000001.", EndpointParseError::IpLiteralNotAllowed),
            ("0x7f.0.0.1", EndpointParseError::IpLiteralNotAllowed),
            ("0x7f.0x0.0x0.0x1", EndpointParseError::IpLiteralNotAllowed),
            ("0177.0.0.1", EndpointParseError::IpLiteralNotAllowed),
            ("017700000001", EndpointParseError::IpLiteralNotAllowed),
            ("127.1", EndpointParseError::IpLiteralNotAllowed),
            ("127.0.1", EndpointParseError::IpLiteralNotAllowed),
            ("127.1.", EndpointParseError::IpLiteralNotAllowed),
            ("host.123", EndpointParseError::IpLiteralNotAllowed),
            (
                "１２７．０．０．１",
                EndpointParseError::IpLiteralNotAllowed,
            ),
            (
                "０ｘ７ｆ０００００１",
                EndpointParseError::IpLiteralNotAllowed,
            ),
        ];

        for (input, expected) in invalid_hostnames {
            assert_eq!(
                DirectHostname::parse(input),
                Err(expected.clone()),
                "DirectHostname::parse({input:?}) should fail with {expected:?}"
            );
        }

        // Exact DNS label and total length limits AFTER IDNA conversion:
        let label_63 = "a".repeat(63);
        let label_64 = "a".repeat(64);
        assert!(DirectHostname::parse(&label_63).is_ok());
        assert_eq!(
            DirectHostname::parse(&label_64),
            Err(EndpointParseError::LabelTooLong)
        );

        // 253 ASCII bytes without trailing dot (63 + 1 + 63 + 1 + 63 + 1 + 61 = 253) succeeds,
        // and with trailing root dot (254 bytes) also succeeds; 254 without dot fails with TooLong.
        let max_253 = format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61)
        );
        assert_eq!(max_253.len(), 253);
        assert!(DirectHostname::parse(&max_253).is_ok());
        assert!(DirectHostname::parse(&format!("{max_253}.")).is_ok());
        let over_254 = format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(62)
        );
        assert_eq!(over_254.len(), 254);
        assert_eq!(
            DirectHostname::parse(&over_254),
            Err(EndpointParseError::TooLong)
        );

        // An IDNA label that fits in UTF-8 characters (< 63 chars) but expands
        // past 63 ASCII bytes after punycode conversion must be rejected with
        // LabelTooLong.
        let long_idn = format!("{}.example", "ü".repeat(60));
        assert_eq!(
            DirectHostname::parse(&long_idn),
            Err(EndpointParseError::LabelTooLong)
        );

        // HostnameSpec port validation:
        for bad_spec in [
            "box.example:",
            "box.example:0",
            "box.example:07777",
            "box.example:+7777",
            "box.example:-1",
            "box.example:65536",
            "box.example:99999",
            "box.example:abc",
            "box.example:7777:8888",
            "192.168.1.20:7777",
            "[2001:db8::1]:7777",
            "2130706433:7777",
            "0x7f000001:7777",
            "https://box.example:7777",
        ] {
            assert!(
                HostnameSpec::parse(bad_spec).is_err(),
                "HostnameSpec::parse({bad_spec:?}) must fail"
            );
        }
    }

    #[test]
    fn canonical_key_matches_case_and_idna_while_preserving_absolute_and_ports() {
        let p7777 = DirectPorts::from_tcp(7777).unwrap();
        let p8443 = DirectPorts::from_tcp(8443).unwrap();
        let dual_7777 = DirectPorts::from_dual(7777, 7777).unwrap();

        let unicode = DirectHostname::parse("Büro.Example").unwrap();
        let upper = DirectHostname::parse("BÜRO.EXAMPLE").unwrap();
        let punycode = DirectHostname::parse("xn--bro-hoa.example").unwrap();
        let absolute = DirectHostname::parse("Büro.Example.").unwrap();

        assert_eq!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&upper, p7777)
        );
        assert_eq!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&punycode, p7777)
        );
        // Preserves preserved spelling separately on each DirectHostname.
        assert_eq!(unicode.display(), "Büro.Example");
        assert_eq!(punycode.display(), "xn--bro-hoa.example");

        // Absolute vs relative keep distinct lookup semantics & keys.
        assert_ne!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&absolute, p7777)
        );
        assert_eq!(absolute.lookup_name(), "xn--bro-hoa.example.");
        assert_eq!(absolute.proxy_match_host(), "xn--bro-hoa.example");

        // Effective TCP and UDP ports are part of the canonical key.
        assert_ne!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&unicode, p8443)
        );
        assert_ne!(
            HostnameKey::new(&unicode, p7777),
            HostnameKey::new(&unicode, dual_7777)
        );
    }

    #[test]
    fn listener_following_rebinds_while_explicit_forwarding_stays_tcp_only_unless_udp_given() {
        let bare = HostnameSpec::parse("home.example").unwrap();
        assert_eq!(bare.port_mode, HostnamePortMode::FollowListener);

        // Closed listener yields no effective port for a bare name.
        assert_eq!(bare.resolve_effective(None), None);

        // Listener opens on TCP 7777 (Phase 1 TCP-only), then rebinds to 9001,
        // then in Phase 2 opens TCP 9001 + UDP 9002: bare name follows each.
        let tcp_7777 = DirectPorts::from_tcp(7777).unwrap();
        let tcp_9001 = DirectPorts::from_tcp(9001).unwrap();
        let dual_9001 = DirectPorts::from_dual(9001, 9002).unwrap();
        assert_eq!(bare.resolve_effective(Some(tcp_7777)), Some(tcp_7777));
        assert_eq!(bare.resolve_effective(Some(tcp_9001)), Some(tcp_9001));
        assert_eq!(bare.resolve_effective(Some(dual_9001)), Some(dual_9001));

        // Explicit external TCP port NEVER follows listener rebinds and NEVER
        // infers UDP forwarding even when the listener has UDP open.
        let forwarded = HostnameSpec::parse("edge.example:443").unwrap();
        assert_eq!(
            forwarded.resolve_effective(Some(dual_9001)),
            Some(DirectPorts::from_tcp(443).unwrap())
        );
        assert!(
            !forwarded
                .resolve_effective(Some(dual_9001))
                .unwrap()
                .has_udp()
        );

        // Only explicit UDP supplies UDP on a forwarded hostname.
        let forwarded_dual = forwarded
            .with_explicit_udp(NonZeroU16::new(8443).unwrap())
            .unwrap();
        assert_eq!(
            forwarded_dual.resolve_effective(Some(dual_9001)),
            Some(DirectPorts::from_dual(443, 8443).unwrap())
        );

        // Manual IP endpoint never infers UDP forwarding unless explicit.
        let manual_ip =
            ManualIpEndpoint::parse("198.51.100.10:443", DirectAddressPolicy::STANDARD).unwrap();
        assert_eq!(manual_ip.ports, DirectPorts::from_tcp(443).unwrap());
        assert!(!manual_ip.ports.has_udp());
        let manual_ip_dual = manual_ip.with_explicit_udp(NonZeroU16::new(443).unwrap());
        assert_eq!(
            manual_ip_dual.ports,
            DirectPorts::from_dual(443, 443).unwrap()
        );
    }

    #[test]
    fn manual_endpoint_parses_eligible_ips_and_hostnames_while_rejecting_disguised_ips() {
        let policy = DirectAddressPolicy::STANDARD;
        assert!(matches!(
            ManualEndpoint::parse("198.51.100.10:443", policy),
            Ok(ManualEndpoint::Ip(ep)) if ep.tcp_socket_addr() == "198.51.100.10:443".parse().unwrap()
        ));
        assert!(matches!(
            ManualEndpoint::parse("[::ffff:198.51.100.10]:443", policy),
            Ok(ManualEndpoint::Ip(ep)) if ep.tcp_socket_addr() == "198.51.100.10:443".parse().unwrap()
        ));
        assert!(matches!(
            ManualEndpoint::parse("[2001:db8::1]:8443", policy),
            Ok(ManualEndpoint::Ip(ep)) if ep.tcp_socket_addr() == "[2001:db8::1]:8443".parse().unwrap()
        ));
        assert!(matches!(
            ManualEndpoint::parse("Büro.Example:7777", policy),
            Ok(ManualEndpoint::Hostname(spec)) if spec.host.display() == "Büro.Example"
        ));

        // Bare IP without port requires an explicit port.
        assert_eq!(
            ManualEndpoint::parse("198.51.100.10", policy),
            Err(EndpointParseError::MissingPortForIp)
        );
        assert_eq!(
            ManualEndpoint::parse("[2001:db8::1]", policy),
            Err(EndpointParseError::MissingPortForIp)
        );

        // Ineligible IPs (link-local, loopback, scoped) fail with IneligibleAddress.
        assert_eq!(
            ManualEndpoint::parse("169.254.1.2:7777", policy),
            Err(EndpointParseError::IneligibleAddress(
                DirectAddressRejection::LinkLocal
            ))
        );
        assert_eq!(
            ManualEndpoint::parse("[fe80::1%en0]:7777", policy),
            Err(EndpointParseError::IneligibleAddress(
                DirectAddressRejection::InterfaceScope
            ))
        );
        assert_eq!(
            ManualEndpoint::parse("127.0.0.1:7777", policy),
            Err(EndpointParseError::IneligibleAddress(
                DirectAddressRejection::Loopback
            ))
        );

        // Disguised IPs must NEVER parse as either IP or Hostname.
        for disguised in [
            "2130706433:7777",
            "0x7f000001:7777",
            "0177.0.0.1:7777",
            "127.1:7777",
            "１２７．０．０．１:7777",
        ] {
            assert!(
                ManualEndpoint::parse(disguised, policy).is_err(),
                "{disguised:?} must be rejected"
            );
        }
    }

    #[test]
    fn staged_offer_preserves_overlap_across_origins_dials_once_and_never_uses_suggested_name() {
        let listener_ports = DirectPorts::from_tcp(7777).unwrap();
        let offer = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(listener_ports),
            automatic_ips: vec!["192.168.1.20:7777".parse().unwrap()],
            persistent_hostnames: vec![HostnameSpec::parse("Büro.Example").unwrap()],
            omit_automatic_direct: false,
            invite_only_hostnames: vec![HostnameSpec::parse("xn--bro-hoa.example:7777").unwrap()],
            manual_ips: vec![
                ManualIpEndpoint::parse("192.168.1.20:7777", DirectAddressPolicy::STANDARD)
                    .unwrap(),
            ],
            relays: vec!["https://relay.example".to_owned()],
            wsl_port: Some(4096),
            policy: DirectAddressPolicy::STANDARD,
        })
        .unwrap();

        // Both automatic/persistent and manual/invite-only origins are preserved
        // independently in the staged offer.
        assert_eq!(offer.ways.len(), 6);

        // Dial plan puts WSL first, deduplicates the overlapping IP and
        // overlapping IDNA/punycode hostname to one dial target each, and keeps
        // the Relay.
        let dial_plan = offer.dial_plan();
        assert_eq!(dial_plan.len(), 4);
        assert!(matches!(dial_plan[0], StagedWay::Wsl { port: 4096 }));
        assert!(matches!(
            dial_plan[1],
            StagedWay::Direct(StagedDirectWay::Ip(_))
        ));
        assert!(matches!(
            dial_plan[2],
            StagedWay::Direct(StagedDirectWay::Hostname(ref ep)) if ep.host.display() == "Büro.Example"
        ));
        assert!(matches!(dial_plan[3], StagedWay::Relay(_)));

        // Suggested display name (even when it looks like a resolvable FQDN) is
        // strictly display-only and NEVER becomes a dialable way.
        let pin = Fingerprint::from_bytes([0x42; 32]);
        let preview = StagedInvitePreview::from_offer("resolvable.example", pin, &offer);
        assert_eq!(preview.suggested_name, "resolvable.example");
        assert!(
            !preview.dial_ways().iter().any(|way| {
                matches!(
                    way,
                    StagedWay::Direct(StagedDirectWay::Hostname(ep))
                        if ep.host.canonical_ascii() == "resolvable.example"
                )
            }),
            "suggested display name must never enter dial_ways"
        );
    }

    #[test]
    fn staged_offer_enforces_origin_duplicates_bounds_no_addresses_and_closed_listener() {
        let listener_ports = DirectPorts::from_tcp(7777).unwrap();

        // Duplicate within the same provenance (case/IDNA canonical match) is rejected.
        let dup = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(listener_ports),
            persistent_hostnames: vec![
                HostnameSpec::parse("Büro.Example").unwrap(),
                HostnameSpec::parse("xn--bro-hoa.example:7777").unwrap(),
            ],
            ..Default::default()
        });
        assert!(matches!(
            dup,
            Err(StagedOfferError::DuplicateWithinProvenance { .. })
        ));

        // > 16 hostnames is rejected locally without truncation.
        let too_many_hosts: Vec<HostnameSpec> = (0..=MAX_DIRECT_HOSTNAMES)
            .map(|i| HostnameSpec::parse(&format!("host-{i}.example")).unwrap())
            .collect();
        let overflow = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(listener_ports),
            persistent_hostnames: too_many_hosts,
            ..Default::default()
        });
        assert_eq!(
            overflow,
            Err(StagedOfferError::TooManyHostnames {
                count: MAX_DIRECT_HOSTNAMES + 1,
                limit: MAX_DIRECT_HOSTNAMES,
            })
        );

        // --no-addresses omits automatic IPs and persistent hostnames while
        // keeping explicit invite-only extras and relays (when listener is open).
        let omitted = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(listener_ports),
            automatic_ips: vec!["192.168.1.20:7777".parse().unwrap()],
            persistent_hostnames: vec![HostnameSpec::parse("persistent.example").unwrap()],
            omit_automatic_direct: true,
            invite_only_hostnames: vec![HostnameSpec::parse("invite-only.example").unwrap()],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(omitted.ways.len(), 1);
        assert!(matches!(
            &omitted.ways[0],
            StagedWay::Direct(StagedDirectWay::Hostname(ep))
                if ep.host.display() == "invite-only.example"
                    && ep.provenance == HostnameProvenance::InviteOnly
                    && ep.ports == listener_ports
                    && ep.follows_listener
        ));

        // Closed listener (`listener_ports: None`) advertises ZERO direct ways:
        // bare hostnames, explicit `HOST:PORT` hostnames, AND manual IPs are
        // all refused with ListenerClosedForManualDirectWays (and the message
        // never tells the user to add an explicit port).
        for closed_input in [
            StagedOfferInput {
                listener_ports: None,
                invite_only_hostnames: vec![HostnameSpec::parse("bare.example").unwrap()],
                ..Default::default()
            },
            StagedOfferInput {
                listener_ports: None,
                invite_only_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
                ..Default::default()
            },
            StagedOfferInput {
                listener_ports: None,
                manual_ips: vec![
                    ManualIpEndpoint::parse("198.51.100.10:443", DirectAddressPolicy::STANDARD)
                        .unwrap(),
                ],
                ..Default::default()
            },
            StagedOfferInput {
                listener_ports: None,
                invite_only_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
                relays: vec!["https://relay.example".to_owned()],
                ..Default::default()
            },
        ] {
            let err = StagedOffer::build(&closed_input).unwrap_err();
            assert_eq!(err, StagedOfferError::ListenerClosedForManualDirectWays);
            assert!(
                !err.to_string().contains("explicit port"),
                "closed-listener error must not suggest specifying an explicit port: {err}"
            );
        }

        // Closed listener with configured automatic/persistent ways withheld
        // still permits relay-only and WSL-only offers with zero direct ways.
        let closed_relay_only = StagedOffer::build(&StagedOfferInput {
            listener_ports: None,
            automatic_ips: vec!["192.168.1.20:7777".parse().unwrap()],
            persistent_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
            relays: vec!["https://relay.example".to_owned()],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            closed_relay_only.ways,
            vec![StagedWay::Relay("https://relay.example".to_owned())]
        );

        let closed_wsl_only = StagedOffer::build(&StagedOfferInput {
            listener_ports: None,
            wsl_port: Some(4096),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(closed_wsl_only.ways, vec![StagedWay::Wsl { port: 4096 }]);

        // Unicode ideographic full stop (U+3002) normalizes to `.` under UTS #46
        // while preserving original display spelling and absolute semantics.
        let ideographic_abs = DirectHostname::parse("büro。example。").unwrap();
        assert_eq!(ideographic_abs.display(), "büro。example。");
        assert_eq!(ideographic_abs.canonical_ascii(), "xn--bro-hoa.example.");
        assert!(ideographic_abs.is_absolute());

        // Punycode-encoded fullwidth digits (`１２７` -> `xn--wsh6a5b`) must be
        // rejected under UTS #46 STD3 verification.
        assert!(DirectHostname::parse("xn--wsh6a5b").is_err());

        // > 64 IPs is rejected locally without truncation, and empty offer fails
        // with NoUsableWay.
        let too_many_ips: Vec<SocketAddr> = (1..=65u16)
            .map(|i| {
                format!("198.51.100.{}:{}", (i % 200) + 1, 7000 + i)
                    .parse()
                    .unwrap()
            })
            .collect();
        assert_eq!(
            StagedOffer::build(&StagedOfferInput {
                listener_ports: Some(listener_ports),
                automatic_ips: too_many_ips,
                ..Default::default()
            }),
            Err(StagedOfferError::TooManyDirectAddresses {
                count: MAX_DIRECT_ADDRESSES + 1,
                limit: MAX_DIRECT_ADDRESSES,
            })
        );
        assert_eq!(
            StagedOffer::build(&StagedOfferInput::default()),
            Err(StagedOfferError::NoUsableWay)
        );

        // Exactly MAX_RELAYS (16) relays succeeds; 17 relays fails explicitly
        // without truncating.
        let exact_relays: Vec<String> = (1..=MAX_RELAYS)
            .map(|i| format!("https://relay-{i}.example"))
            .collect();
        let ok_relays = StagedOffer::build(&StagedOfferInput {
            relays: exact_relays.clone(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(ok_relays.ways.len(), MAX_RELAYS);

        let mut too_many_relays = exact_relays;
        too_many_relays.push("https://relay-17.example".to_owned());
        assert_eq!(
            StagedOffer::build(&StagedOfferInput {
                relays: too_many_relays,
                ..Default::default()
            }),
            Err(StagedOfferError::TooManyRelays {
                count: MAX_RELAYS + 1,
                limit: MAX_RELAYS,
            })
        );
    }
}
