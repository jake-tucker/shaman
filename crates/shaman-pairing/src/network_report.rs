//! Passive local evidence for connection details. Observations cannot be
//! turned back into dial candidates and never affect route permissions.
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    net::{IpAddr, SocketAddr},
    sync::{Arc, LazyLock, Mutex},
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

// Process-local equality tags let a port redact its first echo even
// before a pairing claims the leg. They never leave this module.
static KEYS: LazyLock<RandomState> = LazyLock::new(RandomState::new);
#[derive(Clone, Copy, PartialEq, Eq)]
struct Source(u64);
#[derive(Clone, Copy, PartialEq, Eq)]
struct Destination(u64);
#[derive(Clone, Copy, PartialEq, Eq)]
struct MappedAddress(u64);
#[derive(Clone, Copy, PartialEq, Eq)]
struct Peer(u64);

const LIMIT: usize = 32;
const COMPARISON_WINDOW: Duration = Duration::from_secs(5);
const PROBE_WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Network {
    generation: u64,
    changed_at: Option<Instant>,
    ipv4: Family,
    ipv6: Family,
}

#[derive(Clone, Copy)]
enum IpFamily {
    V4,
    V6,
}

impl From<IpAddr> for IpFamily {
    fn from(address: IpAddr) -> Self {
        match address {
            IpAddr::V4(_) => Self::V4,
            IpAddr::V6(_) => Self::V6,
        }
    }
}

impl Network {
    fn family_mut(&mut self, family: IpFamily) -> &mut Family {
        match family {
            IpFamily::V4 => &mut self.ipv4,
            IpFamily::V6 => &mut self.ipv6,
        }
    }
}

#[derive(Default)]
struct Family {
    last_reflection: Option<Instant>,
    last_miss: Option<Instant>,
    full_size: Option<Instant>,
    mappings: VecDeque<Mapping>,
    peers: VecDeque<PeerProbe>,
}

struct PeerProbe {
    peer: Peer,
    outcome: DirectProbe,
    at: Instant,
}

// Only compare equality within this process and network generation.
struct Mapping {
    source: Source,
    destination: Destination,
    observed: MappedAddress,
    at: Instant,
}

impl Family {
    fn snapshot(&self, now: Instant, peer: Peer) -> UdpFamilyReport {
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
        let recent = |t| now.saturating_duration_since(t) < PROBE_WINDOW;
        UdpFamilyReport {
            no_echo: self.last_miss.is_some_and(recent) && self.last_miss > self.last_reflection,
            reflected: self.last_reflection.is_some_and(recent),
            full_size: self.full_size.is_some_and(recent),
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
                changed_at: Some(Instant::now()),
                ..Network::default()
            };
        }
    }

    pub fn recorder(&self, generation: u64) -> NetworkRecorder {
        NetworkRecorder {
            observations: self.clone(),
            generation,
        }
    }

    pub(crate) fn forget(&self, peer: Fingerprint) {
        let mut network = self.0.lock().unwrap();
        let key = Peer(KEYS.hash_one(peer));
        network.ipv4.peers.retain(|p| p.peer != key);
        network.ipv6.peers.retain(|p| p.peer != key);
    }

    pub fn snapshot(&self, peer: Fingerprint) -> NetworkReport {
        let network = self.0.lock().unwrap();
        let now = Instant::now();
        let peer = Peer(KEYS.hash_one(peer));
        NetworkReport {
            ipv4: network.ipv4.snapshot(now, peer),
            ipv6: network.ipv6.snapshot(now, peer),
        }
    }
}

/// Bound once to an attempt. Delayed results cannot follow a network change.
#[derive(Clone)]
pub struct NetworkRecorder {
    observations: NetworkObservations,
    generation: u64,
}

impl NetworkRecorder {
    fn replay(&self, pending: impl Iterator<Item = RelayCheck>) {
        // Checks buffered before the port knew its generation must be
        // strictly newer than the change. A shared clock tick is ambiguous.
        let changed_at = {
            let network = self.observations.0.lock().unwrap();
            if network.generation != self.generation {
                return;
            }
            network.changed_at
        };
        for check in pending {
            if changed_at.is_none_or(|change| check.at > change) {
                self.relay_check(check);
            }
        }
    }

    fn relay_check(&self, check: RelayCheck) {
        let mut network = self.observations.0.lock().unwrap();
        let now = Instant::now();
        if self.generation != network.generation
            || now.saturating_duration_since(check.at) >= PROBE_WINDOW
        {
            return;
        }
        let family = network.family_mut(check.family);
        let RelayOutcome::Echo { full_size, mapping } = check.outcome else {
            family.last_miss = family.last_miss.max(Some(check.at));
            return;
        };
        family.last_reflection = family.last_reflection.max(Some(check.at));
        if full_size {
            family.full_size = family.full_size.max(Some(check.at));
        }
        let Some(mapping) = mapping else {
            return;
        };
        if now.saturating_duration_since(check.at) >= COMPARISON_WINDOW {
            return;
        }
        let same = |m: &Mapping| m.source == mapping.source && m.destination == mapping.destination;
        if family.mappings.iter().any(|m| same(m) && m.at > check.at) {
            return;
        }
        family
            .mappings
            .retain(|m| !same(m) && now.saturating_duration_since(m.at) < COMPARISON_WINDOW);
        if family.mappings.len() == LIMIT {
            family.mappings.pop_front();
        }
        family.mappings.push_back(mapping);
    }

    /// Only the family of the destination survives this call. Return
    /// whether a subscriber needs to refresh its displayed details.
    pub fn probe_result(&self, peer: Fingerprint, target: IpAddr, outcome: DirectProbe) -> bool {
        let mut network = self.observations.0.lock().unwrap();
        if self.generation != network.generation {
            return false;
        }
        let now = Instant::now();
        let peer = Peer(KEYS.hash_one(peer));
        let family = network.family_mut(target.into());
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
}

/// A port can finish its initial size check before its connection has
/// authenticated. Keep just a few redacted results until the first demand.
#[derive(Default)]
pub struct RelayChecks {
    recorder: Option<NetworkRecorder>,
    pending: VecDeque<RelayCheck>,
}

struct RelayCheck {
    family: IpFamily,
    at: Instant,
    outcome: RelayOutcome,
}

enum RelayOutcome {
    Unanswered,
    Echo {
        full_size: bool,
        mapping: Option<Mapping>,
    },
}

impl RelayChecks {
    pub fn attach(&mut self, recorder: NetworkRecorder) {
        if self.recorder.is_none() {
            recorder.replay(self.pending.drain(..));
            self.recorder = Some(recorder);
        }
    }

    /// A new grant on the same network inherits only the reporting target.
    pub fn restarted(&self) -> Self {
        Self {
            recorder: self.recorder.clone(),
            pending: VecDeque::new(),
        }
    }

    fn record(&mut self, check: RelayCheck) {
        if let Some(recorder) = &self.recorder {
            recorder.relay_check(check);
        } else {
            if self.pending.len() == 8 {
                self.pending.pop_front();
            }
            self.pending.push_back(check);
        }
    }

    pub fn unanswered(&mut self, relay: SocketAddr) {
        self.record(RelayCheck {
            family: relay.ip().into(),
            at: Instant::now(),
            outcome: RelayOutcome::Unanswered,
        });
    }

    /// Only authenticated replies from approved destinations reach here.
    /// When the kernel cannot identify a source, record reachability alone.
    pub fn reflected(
        &mut self,
        source: Option<UdpSource>,
        relay: SocketAddr,
        observed: SocketAddr,
        full_size: bool,
    ) {
        if relay.is_ipv4() != observed.is_ipv4() {
            return;
        }
        let at = Instant::now();
        let mapping = source
            .filter(|s| !s.local.is_unspecified() && s.local.is_ipv4() == relay.is_ipv4())
            .map(|source| Mapping {
                source: Source(KEYS.hash_one(source)),
                destination: Destination(KEYS.hash_one(relay)),
                observed: MappedAddress(KEYS.hash_one(observed)),
                at,
            });
        self.record(RelayCheck {
            family: relay.ip().into(),
            at,
            outcome: RelayOutcome::Echo { full_size, mapping },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn mapping_comparisons_expire_before_the_recent_attempt() {
        let reports = NetworkObservations::default();
        let mut checks = RelayChecks::default();
        checks.attach(reports.recorder(0));
        let peer = Fingerprint::compute(b"one");
        let local = "192.0.2.1".parse().unwrap();
        let source = UdpSource {
            socket: 1,
            local,
            interface: Some(1),
        };
        for port in [4000, 4001] {
            checks.reflected(
                Some(source),
                SocketAddr::new(local, port),
                "198.51.100.1:9000".parse().unwrap(),
                true,
            );
        }
        reports
            .recorder(0)
            .probe_result(peer, local, DirectProbe::NoReply);
        assert_eq!(reports.snapshot(peer).ipv4.mapping_varies, Some(false));
        tokio::time::advance(COMPARISON_WINDOW).await;
        let current = reports.snapshot(peer).ipv4;
        assert_eq!(current.mapping_varies, None);
        assert!(current.reflected && current.full_size);
        assert_eq!(current.direct, Some(DirectProbe::NoReply));
        tokio::time::advance(PROBE_WINDOW - COMPARISON_WINDOW).await;
        assert_eq!(reports.snapshot(peer), NetworkReport::default());
    }

    #[tokio::test(start_paused = true)]
    async fn checks_buffered_before_a_roam_cannot_describe_the_new_network() {
        let observations = NetworkObservations::default();
        let peer = Fingerprint::compute(b"client");
        let mut checks = RelayChecks::default();
        let relay = "192.0.2.2:443".parse().unwrap();
        let mapping = "192.0.2.3:456".parse().unwrap();
        checks.reflected(None, relay, mapping, true);
        // A change and the previous reply can share the same clock tick.
        observations.network_changed(1);
        checks.attach(observations.recorder(1));
        assert_eq!(observations.snapshot(peer), NetworkReport::default());
        checks.reflected(None, relay, mapping, true);
        assert!(observations.snapshot(peer).ipv4.full_size);

        observations.network_changed(2);
        tokio::time::advance(Duration::from_millis(1)).await;
        let mut fresh = RelayChecks::default();
        fresh.reflected(None, relay, mapping, true);
        fresh.attach(observations.recorder(2));
        assert!(observations.snapshot(peer).ipv4.full_size);
    }

    #[tokio::test(start_paused = true)]
    async fn early_echo_and_restarted_leg_keep_the_original_generation() {
        let observations = NetworkObservations::default();
        let peer = Fingerprint::compute(b"client");
        let relay = "192.0.2.2:443".parse().unwrap();
        let mut checks = RelayChecks::default();
        checks.reflected(None, relay, "192.0.2.3:456".parse().unwrap(), true);
        assert!(!observations.snapshot(peer).ipv4.reflected);
        checks.attach(observations.recorder(0));
        assert!(observations.snapshot(peer).ipv4.full_size);
        tokio::time::advance(Duration::from_secs(1)).await;
        let mut next = checks.restarted();
        next.unanswered(relay);
        assert!(observations.snapshot(peer).ipv4.no_echo);
        observations.network_changed(1);
        next.attach(observations.recorder(1));
        next.unanswered(relay);
        assert_eq!(observations.snapshot(peer), NetworkReport::default());
    }

    #[test]
    fn reports_evict_the_oldest_peer_and_forget_a_removed_peer() {
        let reports = NetworkObservations::default();
        let recorder = reports.recorder(0);
        let target = "192.0.2.1".parse().unwrap();
        let peer = |i: usize| Fingerprint::compute(&i.to_ne_bytes());
        for i in 0..=LIMIT {
            recorder.probe_result(peer(i), target, DirectProbe::NoReply);
        }
        assert_eq!(reports.snapshot(peer(0)), NetworkReport::default());
        assert_eq!(
            reports.snapshot(peer(1)).ipv4.direct,
            Some(DirectProbe::NoReply)
        );
        reports.forget(peer(1));
        assert_eq!(reports.snapshot(peer(1)), NetworkReport::default());
    }
}
