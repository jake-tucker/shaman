//! A choice names a source. Only its current endpoints change on refresh.
use crate::client::ClientModel;
use shaman_protocol::{
    DirectAddressPolicy, InviteSources, ListenerState, Relay, RelayState, ReviewedNetwork, Way,
};
use std::{collections::BTreeSet, net::SocketAddr};

pub const HOST_ONLY: &str =
    "Only Windows and WSL on this computer can use this way. A phone or another computer cannot.";
pub const UNREACHABLE: &str =
    "The only selected relay is unreachable. Pairing may have to wait until it reconnects.";
pub const NO_WAYS: &str = "Open a network listener and configure a hostname, or log in and enable serving through a relay.";
pub const CHOOSE: &str = "Choose at least one way to offer";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Network,
    Wsl,
    Relay(String),
}

#[derive(Clone, Debug, Default)]
pub struct Choices {
    pub network: bool,
    pending_listener: bool,
    pub wsl: bool,
    pub relays: BTreeSet<String>,
}

pub fn eligible(r: &Relay) -> bool {
    r.serve_through
        && r.state != RelayState::LoginNeeded
        && shaman_protocol::holdable_relay_address(&r.address).as_deref() == Some(&r.address)
}

pub fn addresses(
    listener: &ListenerState,
    ips: impl Iterator<Item = SocketAddr>,
) -> Vec<SocketAddr> {
    let ListenerState::Open { address } = listener else {
        return vec![];
    };
    if !listener.reachable_by_others() {
        return vec![];
    }
    let mut all = ips
        .filter_map(|mut a| {
            a.set_port(address.port());
            DirectAddressPolicy::STANDARD.normalize_socket_addr(a).ok()
        })
        .collect::<Vec<_>>();
    all.sort_unstable();
    all.dedup();
    all
}

impl Choices {
    pub fn empty() -> &'static Self {
        static EMPTY: Choices = Choices {
            network: false,
            pending_listener: false,
            wsl: false,
            relays: BTreeSet::new(),
        };
        &EMPTY
    }

    pub fn enter(network: bool, host: bool, held: &[Relay]) -> Self {
        let relays: BTreeSet<_> = held
            .iter()
            .filter(|r| eligible(r))
            .map(|r| r.address.clone())
            .collect();
        Self {
            network,
            pending_listener: false,
            wsl: host && !network && relays.is_empty(),
            relays,
        }
    }
    /// Preparation can arrive before the activation's listener event.
    pub fn awaiting_listener(mut self, pending: bool) -> Self {
        self.pending_listener = pending;
        self
    }
    pub(crate) fn listener_opened(&mut self) {
        if std::mem::take(&mut self.pending_listener) {
            self.network = true;
        }
    }
    pub fn toggle(&mut self, source: Source) {
        match source {
            Source::Network => self.network = !self.network,
            Source::Wsl => self.wsl = !self.wsl,
            Source::Relay(a) => {
                if !self.relays.remove(&a) {
                    self.relays.insert(a);
                }
            }
        }
    }
    pub fn warning(&self, held: &[Relay], extra: bool) -> Option<&'static str> {
        (!extra
            && !self.network
            && !self.wsl
            && self.relays.len() == 1
            && held
                .iter()
                .any(|r| self.relays.contains(&r.address) && r.state == RelayState::Unreachable))
        .then_some(UNREACHABLE)
    }
    pub fn unavailable(&self, network: bool, host: bool, held: &[Relay]) -> Option<String> {
        if self.network && !network {
            return Some("Network addresses are unavailable. Restore the listener or omit network addresses.".into());
        }
        if self.wsl && !host {
            return Some("Restore WSL serving or clear the Windows and WSL choice.".into());
        }
        self.relays
            .iter()
            .find(|a| !held.iter().any(|r| r.address == **a && eligible(r)))
            .map(|a| format!("Restore login and serving through {a}, or clear that relay."))
    }
    /// Resolve just the selected sources. Keep display and issuance in lockstep,
    /// including the distinction between configured and invite-only names.
    pub fn request(
        &self,
        listener: &ListenerState,
        sources: &InviteSources,
        names: &[String],
        held: &[Relay],
        extras: &Extras,
    ) -> Result<shaman_protocol::IssueInviteRequest, String> {
        let ips = addresses(listener, sources.addresses.iter().copied());
        let network = listener.reachable_by_others() && (!ips.is_empty() || !names.is_empty());
        if let Some(problem) = self.unavailable(network, sources.wsl_port.is_some(), held) {
            return Err(problem);
        }
        let extra = !extras.names.is_empty() || !extras.manual.is_empty();
        if extra && !listener.reachable_by_others() {
            return Err("Restore the network listener or remove the added addresses.".into());
        }
        let mut request = shaman_protocol::IssueInviteRequest::offering(vec![]);
        if self.network {
            request.ways.extend(ips.into_iter().map(Way::Direct));
            request.configured_hostnames = names.to_vec();
        }
        if self.wsl
            && let Some(port) = sources.wsl_port
        {
            request.ways.push(Way::Wsl { port });
        }
        request.ways.extend(
            held.iter()
                .filter(|r| self.relays.contains(&r.address))
                .map(|r| Way::Relay(r.address.clone())),
        );
        request.reviewed_network = self.review(listener, sources, extra);
        request.invite_only_hostnames = extras.names.iter().map(ToString::to_string).collect();
        request.manual_addresses = extras.manual.iter().map(ToString::to_string).collect();
        if request.ways.is_empty() && request.configured_hostnames.is_empty() && !extra {
            return Err(
                if !network && sources.wsl_port.is_none() && !held.iter().any(eligible) {
                    NO_WAYS
                } else {
                    CHOOSE
                }
                .into(),
            );
        }
        let draft = crate::connectivity::StagedInviteDraft {
            listener: listener.clone(),
            automatic_ips: sources.addresses.clone(),
            configured_hostnames: request
                .configured_hostnames
                .iter()
                .map(|s| shaman_protocol::HostnameSpec::parse(s).map_err(|e| e.to_string()))
                .collect::<Result<_, _>>()?,
            omit_automatic_direct: !self.network,
            invite_only_hostnames: extras.names.clone(),
            manual_ips: extras.manual.clone(),
            relays: self.relays.iter().cloned().collect(),
            wsl_port: sources.wsl_port,
            wsl_choice: Some(self.wsl),
        };
        draft.build_offer().map_err(|e| e.to_string())?;
        Ok(request)
    }

    pub fn review(
        &self,
        listener: &ListenerState,
        sources: &InviteSources,
        extra: bool,
    ) -> Option<ReviewedNetwork> {
        match listener {
            ListenerState::Open { address } if self.network || extra => Some(ReviewedNetwork {
                listener: *address,
                udp: sources.udp,
                automatic: self.network,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Extras {
    pub names: Vec<shaman_protocol::HostnameSpec>,
    pub manual: Vec<shaman_protocol::ManualIpEndpoint>,
}

pub struct Review {
    pub rows: Vec<(Source, bool, String)>,
    pub notices: Vec<(&'static str, String)>,
    pub request: Option<shaman_protocol::IssueInviteRequest>,
}

impl ClientModel {
    fn invite_relays(&self) -> &[Relay] {
        self.access_reading()
            .relays
            .as_ref()
            .map_or(&[], |l| &l.relays)
    }
    fn network_group(&self) -> (Vec<SocketAddr>, Vec<String>) {
        let l = self.serving_listener();
        (
            addresses(l, self.serving_direct_addresses().iter().copied()),
            if l.reachable_by_others() {
                self.settings().serving.hostnames.clone()
            } else {
                vec![]
            },
        )
    }
    pub fn invite_way_command(
        &mut self,
        command: crate::commands::SemanticCommandId,
        source: Option<Source>,
    ) {
        use crate::commands::SemanticCommandId as Id;
        match command {
            Id::ServeClose => self.invite_choices = None,
            Id::ServeIssueInvite
                if self.access_reading().ready && self.access_reading().running == Some(true) =>
            {
                self.begin_invite_ways()
            }
            Id::ServeToggleAddress if self.access_reading().ready => {
                if let (Some(c), Some(s)) = (&mut self.invite_choices, source) {
                    c.toggle(s)
                }
            }
            _ => {}
        }
    }
    pub fn begin_invite_ways(&mut self) {
        let (ips, names) = self.network_group();
        self.invite_choices = Some(Choices::enter(
            !ips.is_empty() || !names.is_empty(),
            self.invite_sources.wsl_port.is_some(),
            self.invite_relays(),
        ));
    }
    pub fn invite_ways(&self) -> Option<Review> {
        let c = self.invite_choices.as_ref()?;
        let (ips, names) = self.network_group();
        let network = !ips.is_empty() || !names.is_empty();
        let held = self.invite_relays();
        let host = self.invite_sources.wsl_port;
        let mut rows = vec![];
        let mut notices = vec![];
        if network || c.network {
            rows.push((
                Source::Network,
                c.network,
                "Include network addresses".into(),
            ));
            if network {
                let details = ips
                    .iter()
                    .map(ToString::to_string)
                    .chain(names.iter().cloned())
                    .collect::<Vec<_>>()
                    .join(", ");
                notices.push(("addresses", details));
                if let Some((udp, _)) = self.invite_sources.udp {
                    notices.push(("udp", format!("UDP listener · {udp}")));
                }
            }
        }
        if let Some(e) = &self.invite_sources.scan_error {
            notices.push(("scan", format!("Address scan failed. {e}")))
        }
        if host.is_some() || c.wsl {
            rows.push((
                Source::Wsl,
                c.wsl,
                "Windows and WSL on this computer".into(),
            ));
            notices.push(("host", HOST_ONLY.into()));
        }
        for a in held
            .iter()
            .filter(|r| eligible(r))
            .map(|r| &r.address)
            .chain(&c.relays)
            .collect::<BTreeSet<_>>()
        {
            let selected = c.relays.contains(a);
            let status = if held
                .iter()
                .any(|r| r.address == *a && r.state == RelayState::Unreachable)
            {
                " · Unreachable"
            } else {
                ""
            };
            rows.push((Source::Relay(a.clone()), selected, format!("{a}{status}")));
        }
        if let Some(w) = c.warning(held, false) {
            notices.push(("relay", w.into()))
        }
        let request = match c.request(
            self.serving_listener(),
            &self.invite_sources,
            &names,
            held,
            &Extras::default(),
        ) {
            Ok(r) if self.access_reading().ready && self.access_reading().running == Some(true) => {
                Some(r)
            }
            Ok(_) => None,
            Err(reason) => {
                notices.push(("problem", reason));
                None
            }
        };
        Some(Review {
            rows,
            notices,
            request,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relay_lapse_blocks_only_a_selected_relay_and_recovery_preserves_choices() {
        let mut relay = Relay {
            address: "https://relay.example".into(),
            state: RelayState::Unreachable,
            serve_through: true,
            unreachable: None,
            account: None,
            login: None,
            login_needed_notice: None,
            pinned_in: None,
        };
        let mut choice = Choices::enter(false, true, std::slice::from_ref(&relay));
        assert!(!choice.wsl);
        assert_eq!(
            choice.warning(std::slice::from_ref(&relay), false),
            Some(UNREACHABLE)
        );
        assert!(
            choice
                .unavailable(false, true, std::slice::from_ref(&relay))
                .is_none()
        );
        relay.state = RelayState::LoginNeeded;
        assert!(
            choice
                .unavailable(false, true, std::slice::from_ref(&relay))
                .is_some()
        );
        choice.toggle(Source::Relay(relay.address.clone()));
        relay.state = RelayState::LoggedIn;
        assert!(choice.unavailable(false, true, &[relay]).is_none());
        assert!(choice.relays.is_empty() && !choice.wsl);
    }
    #[test]
    fn changing_network_does_not_opt_in_to_host_only() {
        let mut c = Choices::enter(true, true, &[]);
        assert!(c.unavailable(false, true, &[]).is_some());
        c.toggle(Source::Network);
        assert!(!c.wsl);
        assert!(Choices::enter(false, true, &[]).wsl);
        let l = ListenerState::Open {
            address: "0.0.0.0:42".parse().unwrap(),
        };
        assert_eq!(
            addresses(
                &l,
                ["127.0.0.1:1", "169.254.1.2:1", "[fe80::1]:1", "10.0.0.1:1"]
                    .into_iter()
                    .map(|a| a.parse().unwrap())
            ),
            vec!["10.0.0.1:42".parse::<SocketAddr>().unwrap()]
        );
    }
}
