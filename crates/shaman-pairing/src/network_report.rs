//! Passive local evidence for connection details. Observations cannot be
//! turned back into dial candidates and never affect route permissions.
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use shaman_identity::Fingerprint;
use shaman_protocol::connectivity::{DirectProbe, NetworkReport, UdpFamilyReport};
use tokio::time::Instant;

/// Concrete local source of a relay exchange. The socket identity is unique
/// for the lifetime of the process, even when a local port is reused.
#[derive(Clone, Copy, Hash)]
pub struct UdpSource {
    pub socket: u64,
    pub local: IpAddr,
    pub interface: Option<u32>,
}

#[derive(Default, Clone)]
pub struct NetworkObservations(Arc<Mutex<Network>>);

const LIMIT: usize = 32;
const COMPARISON_WINDOW: Duration = Duration::from_secs(5);
const PROBE_WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Network {
    generation: u64,
    keys: RandomState,
    ipv4: Family,
    ipv6: Family,
}

#[derive(Default)]
struct Family {
    latest: Option<Instant>,
    full_size: Option<Instant>,
    mappings: VecDeque<Mapping>,
    peers: VecDeque<PeerProbe>,
}

struct PeerProbe {
    peer: u64,
    outcome: DirectProbe,
    at: Instant,
}

// Only compare equality within this process and network generation.
struct Mapping {
    source: u64,
    destination: u64,
    observed: u64,
    at: Instant,
}

impl Family {
    fn snapshot(&self, now: Instant, peer: u64) -> UdpFamilyReport {
        let fresh = |t| now.saturating_duration_since(t) < COMPARISON_WINDOW;
        let mut varies = None;
        for (i, a) in self
            .mappings
            .iter()
            .enumerate()
            .filter(|(_, m)| fresh(m.at))
        {
            for b in self.mappings.iter().skip(i + 1) {
                if a.source == b.source && a.destination != b.destination && fresh(b.at) {
                    varies = Some(varies.unwrap_or(false) || a.observed != b.observed);
                }
            }
        }
        UdpFamilyReport {
            reflected: self.latest.is_some_and(fresh),
            full_size: self.full_size.is_some_and(fresh),
            mapping_varies: varies,
            direct: self
                .peers
                .iter()
                .find(|p| p.peer == peer && now.saturating_duration_since(p.at) < PROBE_WINDOW)
                .map(|p| p.outcome),
        }
    }
}

impl NetworkObservations {
    pub fn network_changed(&self, generation: u64) {
        let mut network = self.0.lock().unwrap();
        if generation > network.generation {
            *network = Network {
                generation,
                ..Network::default()
            };
        }
    }

    /// Called only for an authenticated echo on an approved destination.
    /// Unknown or wildcard sources still give evidence of UDP reachability.
    pub fn reflected(
        &self,
        generation: u64,
        source: Option<UdpSource>,
        relay: SocketAddr,
        observed: SocketAddr,
        full_size: bool,
    ) {
        let mut network = self.0.lock().unwrap();
        if generation != network.generation || relay.is_ipv4() != observed.is_ipv4() {
            return;
        }
        let now = Instant::now();
        let Network {
            keys, ipv4, ipv6, ..
        } = &mut *network;
        let family = if relay.is_ipv4() { ipv4 } else { ipv6 };
        family.latest = Some(now);
        if full_size {
            family.full_size = Some(now);
        }
        let Some(source) =
            source.filter(|s| !s.local.is_unspecified() && s.local.is_ipv4() == relay.is_ipv4())
        else {
            return;
        };
        let source = keys.hash_one(source);
        let destination = keys.hash_one(relay);
        family.mappings.retain(|m| {
            (m.source != source || m.destination != destination)
                && now.saturating_duration_since(m.at) < COMPARISON_WINDOW
        });
        if family.mappings.len() == LIMIT {
            family.mappings.pop_front();
        }
        family.mappings.push_back(Mapping {
            source,
            destination,
            observed: keys.hash_one(observed),
            at: now,
        });
    }

    /// Only the family of the destination survives this call. Return
    /// whether a subscriber needs to refresh its displayed details.
    pub fn probe_result(
        &self,
        generation: u64,
        peer: Fingerprint,
        target: IpAddr,
        outcome: DirectProbe,
    ) -> bool {
        let mut network = self.0.lock().unwrap();
        if generation != network.generation {
            return false;
        }
        let now = Instant::now();
        let peer = network.keys.hash_one(peer);
        let family = if target.is_ipv4() {
            &mut network.ipv4
        } else {
            &mut network.ipv6
        };
        let mut changed = true;
        family.peers.retain(|p| {
            if now.saturating_duration_since(p.at) >= PROBE_WINDOW {
                return false;
            }
            if p.peer == peer {
                changed = p.outcome != outcome;
                return false;
            }
            true
        });
        if family.peers.len() == LIMIT {
            family.peers.pop_front();
        }
        family.peers.push_back(PeerProbe {
            peer,
            outcome,
            at: now,
        });
        changed
    }

    pub(crate) fn forget(&self, peer: Fingerprint) {
        let mut network = self.0.lock().unwrap();
        let key = network.keys.hash_one(peer);
        network.ipv4.peers.retain(|p| p.peer != key);
        network.ipv6.peers.retain(|p| p.peer != key);
    }

    pub fn snapshot(&self, peer: Fingerprint) -> NetworkReport {
        let network = self.0.lock().unwrap();
        let now = Instant::now();
        let peer = network.keys.hash_one(peer);
        NetworkReport {
            ipv4: network.ipv4.snapshot(now, peer),
            ipv6: network.ipv6.snapshot(now, peer),
        }
    }
}
