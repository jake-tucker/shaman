//! Shared direct-address normalization and eligibility rules (ADR-0119, #648).
//!
//! One policy governs every direct-way surface across the Server, `shaman-pairing`,
//! `shaman-thin-client`, and Clients: listener enumeration, manual invite offers,
//! incoming invites, stored Remote records, and dial candidates.
//!
//! Rules:
//! - Normalize IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) to IPv4 before
//!   filtering and deduplication.
//! - Reject port `0` and any IPv6 interface scope (`scope_id != 0`), and strip
//!   IPv6 `flowinfo` so no machine-local interface scope is ever exported or
//!   dialled as a direct way.
//! - Exclude both link-local ranges (IPv4 `169.254.0.0/16` and IPv6 `fe80::/10`),
//!   loopback (`127.0.0.0/8`, `::1`), unspecified (`0.0.0.0`, `::`), multicast
//!   (`224.0.0.0/4`, `ff00::/8`), and broadcast (`255.255.255.255`).
//! - Preserve private LAN, VPN/CGNAT (such as `100.64.0.0/10`), IPv6 ULA
//!   (`fc00::/7`), and global unicast addresses.
//! - Leave host-only WSL (`Way::Wsl`) and loopback HTTP Relays (`Way::Relay`)
//!   untouched.

use std::{
    collections::HashSet,
    fmt,
    net::{IpAddr, SocketAddr, SocketAddrV4, SocketAddrV6},
};

use crate::Way;

/// Maximum automatic direct IP addresses staged for a single Serving listener
/// offer (Spec #1168, ADR-0119).
pub const MAX_DIRECT_ADDRESSES: usize = 64;

/// Why a direct IP or socket address is ineligible for pairing offers or dialling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectAddressRejection {
    ZeroPort,
    InterfaceScope,
    Unspecified,
    Loopback,
    LinkLocal,
    Multicast,
    Broadcast,
}

impl fmt::Display for DirectAddressRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self {
            Self::ZeroPort => "direct address port must be nonzero",
            Self::InterfaceScope => "direct address must not carry an interface scope",
            Self::Unspecified => "unspecified address cannot be used as a direct way",
            Self::Loopback => "loopback address cannot be used as a direct way",
            Self::LinkLocal => "link-local address cannot be used as a direct way",
            Self::Multicast => "multicast address cannot be used as a direct way",
            Self::Broadcast => "broadcast address cannot be used as a direct way",
        };
        formatter.write_str(reason)
    }
}

/// Eligibility policy for direct `SocketAddr` ways.
///
/// Production code always uses [`DirectAddressPolicy::STANDARD`]. Single-machine
/// test harnesses that connect in-process Servers over loopback opt in
/// explicitly with [`DirectAddressPolicy::ALLOWING_LOOPBACK`]; even then,
/// link-local, unspecified, multicast, broadcast, zero-port, and scoped
/// addresses remain rejected and mapped IPv4 is normalized.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DirectAddressPolicy {
    allow_loopback: bool,
}

impl DirectAddressPolicy {
    /// Standard production policy: excludes loopback alongside link-local,
    /// unspecified, multicast, broadcast, zero-port, and scoped addresses.
    pub const STANDARD: Self = Self {
        allow_loopback: false,
    };

    /// Test-harness policy admitting loopback (`127.0.0.0/8`, `::1`, normalized
    /// `::ffff:127.0.0.0/104`) while enforcing every other eligibility rule.
    pub const ALLOWING_LOOPBACK: Self = Self {
        allow_loopback: true,
    };

    /// Normalizes IPv4-mapped IPv6 addresses to IPv4 and checks whether `ip`
    /// is eligible as a direct way under this policy.
    pub fn normalize_ip(self, ip: IpAddr) -> Result<IpAddr, DirectAddressRejection> {
        let canonical = ip.to_canonical();
        match canonical {
            IpAddr::V4(v4) => {
                if v4.is_unspecified() {
                    return Err(DirectAddressRejection::Unspecified);
                }
                if v4.is_loopback() && !self.allow_loopback {
                    return Err(DirectAddressRejection::Loopback);
                }
                if v4.is_link_local() {
                    return Err(DirectAddressRejection::LinkLocal);
                }
                if v4.is_multicast() {
                    return Err(DirectAddressRejection::Multicast);
                }
                if v4.is_broadcast() {
                    return Err(DirectAddressRejection::Broadcast);
                }
                Ok(IpAddr::V4(v4))
            }
            IpAddr::V6(v6) => {
                if v6.is_unspecified() {
                    return Err(DirectAddressRejection::Unspecified);
                }
                if v6.is_loopback() && !self.allow_loopback {
                    return Err(DirectAddressRejection::Loopback);
                }
                if v6.is_unicast_link_local() {
                    return Err(DirectAddressRejection::LinkLocal);
                }
                if v6.is_multicast() {
                    return Err(DirectAddressRejection::Multicast);
                }
                Ok(IpAddr::V6(v6))
            }
        }
    }

    /// Normalizes `address` (mapped IPv4 -> IPv4, zero IPv6 `flowinfo`) and
    /// checks whether it is eligible as a direct way under this policy.
    pub fn normalize_socket_addr(
        self,
        address: SocketAddr,
    ) -> Result<SocketAddr, DirectAddressRejection> {
        if address.port() == 0 {
            return Err(DirectAddressRejection::ZeroPort);
        }
        if let SocketAddr::V6(v6) = address
            && v6.scope_id() != 0
        {
            return Err(DirectAddressRejection::InterfaceScope);
        }
        let ip = self.normalize_ip(address.ip())?;
        Ok(match ip {
            IpAddr::V4(v4) => SocketAddr::V4(SocketAddrV4::new(v4, address.port())),
            IpAddr::V6(v6) => SocketAddr::V6(SocketAddrV6::new(v6, address.port(), 0, 0)),
        })
    }

    /// Whether `address` is eligible under this policy.
    pub fn is_eligible_socket_addr(self, address: SocketAddr) -> bool {
        self.normalize_socket_addr(address).is_ok()
    }

    /// Normalizes a direct way or skips it when ineligible, leaving valid
    /// hostname, Relay, and WSL ways intact (preserving local WSL and relay
    /// loopback exceptions).
    pub fn sanitize_way(self, way: &Way) -> Option<Way> {
        match way {
            Way::Direct(address) => self.normalize_socket_addr(*address).ok().map(Way::Direct),
            Way::Hostname { host, port } => {
                if *port == 0 {
                    return None;
                }
                crate::DirectHostname::parse_exact(host)
                    .ok()
                    .map(|valid| Way::Hostname {
                        host: valid.display().to_owned(),
                        port: *port,
                    })
            }
            Way::Relay(_) | Way::Wsl { .. } => Some(way.clone()),
            Way::Unknown => None,
        }
    }

    /// Normalizes direct ways, skips ineligible direct entries without
    /// discarding other ways, and deduplicates in first-seen order.
    pub fn sanitize_ways(self, ways: &[Way]) -> Vec<Way> {
        let mut seen = HashSet::with_capacity(ways.len());
        let mut seen_hostnames = HashSet::new();
        let mut kept = Vec::with_capacity(ways.len());
        for way in ways {
            if let Some(clean) = self.sanitize_way(way) {
                if let Way::Hostname { host, port } = &clean {
                    if let Ok(valid) = crate::DirectHostname::parse_exact(host)
                        && seen_hostnames.insert((valid.canonical_ascii().to_owned(), *port))
                    {
                        kept.push(clean);
                    }
                } else if seen.insert(clean.clone()) {
                    kept.push(clean);
                }
            }
        }
        kept
    }
}

/// Whether `ip` is a local-network address governed by iOS local-network
/// permission (RFC 1918 private IPv4 or IPv6 ULA after mapped-IPv4
/// normalization). Excludes ineligible ranges (including both link-local
/// ranges), loopback, VPN/CGNAT `100.64.0.0/10`, and global addresses.
pub fn is_local_network_direct_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => v6.is_unique_local(),
    }
}
