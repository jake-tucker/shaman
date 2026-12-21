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
pub const OPEN_EMPTY: &str = "No usable network addresses. Add an address or configure a hostname, or serve through a relay.";
pub const CHOOSE: &str = "Choose at least one way to offer";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Network,
    Wsl,
    Relay(String),
    Added(String),
}

#[derive(Clone, Debug, Default)]
pub struct Choices {
    pub network: bool,
    pending_listener: bool,
    pub mapping_changed: bool,
    last_tcp: Option<u16>,
    last_udp: Option<u16>,
    pub extras: Extras,
    pub expanded: bool,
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
            mapping_changed: false,
            last_tcp: None,
            last_udp: None,
            extras: Extras {
                names: Vec::new(),
                manual: Vec::new(),
            },
            expanded: false,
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
            mapping_changed: false,
            last_tcp: None,
            last_udp: None,
            extras: Extras {
                names: Vec::new(),
                manual: Vec::new(),
            },
            expanded: false,
            wsl: host && !network && relays.is_empty(),
            relays,
        }
    }
    /// Preparation can arrive before the activation's listener event.
    pub fn awaiting_listener(mut self, pending: bool) -> Self {
        self.pending_listener = pending;
        // Only a prepared network candidate can be waiting on the listener.
        if pending {
            self.wsl = false;
        }
        self
    }
    pub(crate) fn listener_observed(&mut self, open: bool) {
        if std::mem::take(&mut self.pending_listener) && open {
            self.network = true;
        }
    }
    pub(crate) fn observe_ports(&mut self, listener: &ListenerState, sources: &InviteSources) {
        if let ListenerState::Open { address } = listener
            && listener.reachable_by_others()
        {
            let tcp = address.port();
            self.mapping_changed |= self.last_tcp.replace(tcp).is_some_and(|p| p != tcp);
        }
        if let Some(u) = sources.udp {
            let udp = u.address.port();
            self.mapping_changed |= self.last_udp.replace(udp).is_some_and(|p| p != udp);
        }
    }
    pub fn includes_direct(&self) -> bool {
        self.network || !self.extras.is_empty()
    }
    pub fn toggle(&mut self, source: Source) {
        self.pending_listener = false;
        match source {
            Source::Added(entry) => self.extras.remove(&entry),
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
            && held.iter().any(|r| {
                eligible(r)
                    && self.relays.contains(&r.address)
                    && r.state == RelayState::Unreachable
            }))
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
        if self.network && sources.scan_overflow {
            return Err(sources.scan_error.clone().unwrap_or_else(|| {
                "Too many addresses. Omit network addresses or bind a specific address.".into()
            }));
        }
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
        request.reviewed_invite = Some(0);
        request.reviewed_network = self.review(listener, sources, extra);
        request.invite_only_hostnames = extras.names.iter().map(ToString::to_string).collect();
        request.manual_addresses = extras.manual.iter().map(ToString::to_string).collect();
        if request.ways.is_empty() && request.configured_hostnames.is_empty() && !extra {
            return Err(
                if !network && sources.wsl_port.is_none() && !held.iter().any(eligible) {
                    if listener.reachable_by_others() {
                        OPEN_EMPTY
                    } else {
                        NO_WAYS
                    }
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

    fn review(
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

pub fn issued_details(invite: &shaman_protocol::IssuedInvite) -> String {
    invite
        .direct
        .iter()
        .map(|way| {
            let origin = match way {
                shaman_protocol::StagedDirectWay::Hostname(_) if way.is_manual() => {
                    "Invite-only hostname"
                }
                shaman_protocol::StagedDirectWay::Hostname(_) => "Configured hostname",
                shaman_protocol::StagedDirectWay::Ip(_) if way.is_manual() => "Manual address",
                shaman_protocol::StagedDirectWay::Ip(_) => "Network address",
            };
            format!("{origin} · {way}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub const MAPPING_CHANGED: &str =
    "Local listener ports changed. External ports stay as entered. Check your router forwarding.";

pub fn port_details(
    listener: &ListenerState,
    sources: &InviteSources,
    explicit: Option<shaman_protocol::DirectPorts>,
) -> String {
    if !listener.reachable_by_others() {
        return "Listener unavailable · direct address suspended".into();
    }
    let ListenerState::Open { address } = listener else {
        return "Listener closed · direct address suspended".into();
    };
    let local_udp = sources.udp.map(|u| u.address.port());
    let tcp = explicit.map_or(address.port(), |p| p.tcp.get());
    let udp = local_udp.and_then(|u| match explicit {
        None => Some(u),
        Some(p) => p.udp.map(|n| n.get()),
    });
    let offered = udp.map_or_else(
        || format!("TCP {tcp} only"),
        |u| format!("TCP {tcp} · UDP {u}"),
    );
    let local = local_udp.map_or_else(|| "UDP unavailable".to_owned(), |u| format!("UDP {u}"));
    format!("{offered} · Local TCP {address} · {local}")
}

pub const FORWARDING: &str = "Port forwarding · A bare hostname follows the listener. For external TCP use host:443, 192.0.2.1:443 or [2001:db8::1]:443. For UDP too, use host:443 (udp 8443). If local ports change, check your router forwarding. Shaman cannot verify it.";

pub fn configured_details(name: &str, listener: &ListenerState, sources: &InviteSources) -> String {
    let ports = shaman_protocol::HostnameSpec::parse(name)
        .ok()
        .and_then(|s| s.resolve_effective(None));
    let mut detail = format!("{name} · {}", port_details(listener, sources, ports));
    if ports.is_some() {
        detail.push_str(" · Check router forwarding for these ports.");
    }
    detail
}

/// The terminal can constrain entry to one kind. The desktop accepts either.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectExtraKind {
    Hostname,
    ManualIp,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectExtraPrompt {
    pub original: Option<String>,
    pub sharing: bool,
    pub kind: DirectExtraKind,
    pub buffer: String,
}

impl Extras {
    /// Start an edit only for the address the reader selected.
    pub fn review(
        &self,
        command: crate::commands::SemanticCommandId,
        entry: &str,
    ) -> Result<DirectExtraPrompt, String> {
        use crate::commands::SemanticCommandId as Id;
        let kind = if self.names.iter().any(|n| n.to_string() == entry) {
            DirectExtraKind::Hostname
        } else if self.manual.iter().any(|ip| ip.to_string() == entry) {
            DirectExtraKind::ManualIp
        } else {
            return Err("Review the address again.".into());
        };
        let sharing = match command {
            Id::ServeEditAddress => false,
            Id::ServeShareHostname if kind == DirectExtraKind::Hostname => true,
            _ => return Err("Only hostnames can be shared with all paired devices.".into()),
        };
        Ok(DirectExtraPrompt {
            original: Some(entry.into()),
            sharing,
            kind,
            buffer: entry.into(),
        })
    }
    pub fn save_as(
        &mut self,
        original: Option<&str>,
        input: &str,
        kind: DirectExtraKind,
    ) -> Result<(), String> {
        use shaman_protocol::{HostnameSpec, ManualEndpoint, ManualIpEndpoint};
        let endpoint = match kind {
            DirectExtraKind::Hostname => HostnameSpec::parse(input).map(ManualEndpoint::Hostname),
            DirectExtraKind::ManualIp => {
                ManualIpEndpoint::parse(input, DirectAddressPolicy::STANDARD)
                    .map(ManualEndpoint::Ip)
            }
        }
        .map_err(|e| e.to_string())?;
        self.save_parsed(original, endpoint)
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.manual.is_empty()
    }
    pub fn entries(&self) -> impl Iterator<Item = String> + '_ {
        self.names
            .iter()
            .map(ToString::to_string)
            .chain(self.manual.iter().map(ToString::to_string))
    }
    pub fn remove(&mut self, entry: &str) {
        self.names.retain(|x| x.to_string() != entry);
        self.manual.retain(|x| x.to_string() != entry);
    }
    pub fn save_endpoint(&mut self, original: Option<&str>, input: &str) -> Result<(), String> {
        let endpoint = shaman_protocol::ManualEndpoint::parse(input, DirectAddressPolicy::STANDARD)
            .map_err(|e| e.to_string())?;
        self.save_parsed(original, endpoint)
    }
    fn save_parsed(
        &mut self,
        original: Option<&str>,
        endpoint: shaman_protocol::ManualEndpoint,
    ) -> Result<(), String> {
        let mut next = self.clone();
        if let Some(old) = original {
            if !next.entries().any(|e| e == old) {
                return Err("Review the address again.".into());
            }
            next.remove(old);
        }
        let mut draft = crate::connectivity::StagedInviteDraft {
            invite_only_hostnames: next.names,
            manual_ips: next.manual,
            ..Default::default()
        };
        match endpoint {
            shaman_protocol::ManualEndpoint::Hostname(spec) => draft.insert_hostname(spec)?,
            shaman_protocol::ManualEndpoint::Ip(ip) => draft.insert_ip(ip)?,
        }
        self.names = draft.invite_only_hostnames;
        self.manual = draft.manual_ips;
        Ok(())
    }
}

pub struct Row {
    pub source: Source,
    pub selected: bool,
    pub name: String,
    pub recovery: Option<Recovery>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    Listener,
    Hostname,
    AddRelay,
    Login(String),
    Serve(String),
    Restore(String),
}
impl Recovery {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Listener => "Review listener settings",
            Self::Hostname => "Configure a hostname",
            Self::AddRelay => "Add a relay",
            Self::Login(_) => "Log in",
            Self::Serve(_) => "Enable serving through this relay",
            Self::Restore(_) => "Add this relay again",
        }
    }
}
pub struct Notice {
    pub key: &'static str,
    pub text: String,
}
pub struct Review {
    pub rows: Vec<Row>,
    pub notices: Vec<Notice>,
    pub remedies: Vec<Recovery>,
    pub network_details: Option<&'static str>,
    pub request: Option<shaman_protocol::IssueInviteRequest>,
}

impl ClientModel {
    pub fn invite_sources(&self) -> &InviteSources {
        &self.invite_sources
    }
    pub fn invite_choices(&self) -> Option<&Choices> {
        self.invite_choices.as_ref()
    }
    /// A stopped listener invalidates the ways, but it can also be the initial
    /// reading while the user is setting up identity or turning on serving.
    pub(crate) fn reset_listener_draft(&mut self) {
        let phone = self.issuance.phone;
        self.cancel_invite_ways();
        self.issuance.stop();
        self.issuance.phone = phone;
    }
    pub fn cancel_invite_ways(&mut self) {
        self.invite_choices = None;
        // Leaving a form abandons its edits, never the reply to a confirmed issue.
        self.issuance = Issuance {
            private: self.issuance.private.take(),
            attachment: self.issuance.attachment,
            saved: self.issuance.saved.take(),
            pending: self.issuance.pending.take(),
            ended: self.issuance.ended.take(),
            ..Default::default()
        };
    }
    pub fn prepare_invite_ways(
        &mut self,
        ways: Vec<Way>,
        scan_error: Option<String>,
        held: &[Relay],
    ) {
        let mut sources = InviteSources {
            udp: self.invite_sources.udp,
            scan_error,
            ..Default::default()
        };
        for way in ways {
            match way {
                Way::Direct(a) => {
                    if let Ok(ip) = DirectAddressPolicy::STANDARD.normalize_socket_addr(a) {
                        sources.addresses.push(ip)
                    }
                }
                Way::Wsl { port } => sources.wsl_port = Some(port),
                _ => {}
            }
        }
        sources.addresses.sort_unstable();
        sources.addresses.dedup();
        sources.scan_overflow = self.invite_sources.scan_overflow;
        self.hear_serving_direct_addresses(sources);
        let pending = !self.invite_sources.addresses.is_empty()
            && !matches!(self.serving_listener(), ListenerState::Open { .. });
        self.invite_choices = Some(self.initial_choices(held).awaiting_listener(pending));
        self.restore_invite_draft();
    }
    pub fn begin_with_relays(&mut self, held: &[Relay]) {
        self.invite_choices = Some(self.initial_choices(held));
    }
    fn invite_relays(&self) -> &[Relay] {
        self.access_reading()
            .relays
            .as_ref()
            .map_or(&[], |l| &l.relays)
    }
    pub fn offer_availability(&self, ways: &[Way]) -> crate::invite::ReverseAccess {
        use crate::invite::ReverseAccess::*;
        if self.access_reading().running != Some(true) {
            return ServingOff;
        }
        if self.invite_sources().scan_overflow {
            return Overflow;
        }
        let (addresses, names) = self.network_group();
        if !addresses.is_empty()
            || !names.is_empty()
            || self.invite_relays().iter().any(eligible)
            || (self.invite_sources().wsl_port.is_some()
                && ways.iter().any(|w| matches!(w, Way::Wsl { .. })))
        {
            Available
        } else {
            NoWay
        }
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
    pub fn invite_extras_mut(&mut self) -> Result<&mut Extras, String> {
        if self.issuance.pending() {
            return Err("Wait for invite creation to finish.".into());
        }
        self.invite_choices
            .as_mut()
            .map(|c| &mut c.extras)
            .ok_or_else(|| "Review invite ways first.".into())
    }
    pub fn hear_invite_udp(&mut self, status: shaman_protocol::UdpBindStatus) {
        if matches!(status, shaman_protocol::UdpBindStatus::Failed { .. }) {
            self.invite_sources.udp = None;
        }
        self.invite_udp = status;
    }
    pub fn invite_udp_failure(&self) -> Option<String> {
        if let shaman_protocol::UdpBindStatus::Failed {
            requested_port,
            reason,
        } = &self.invite_udp
            && self.serving_listener().reachable_by_others()
            && self.invite_sources.udp.is_none()
        {
            let port = requested_port.map_or_else(String::new, |p| format!(" on port {p}"));
            return Some(format!("TCP available · UDP unavailable{port} · {reason}"));
        }
        None
    }
    pub fn invite_way_command(
        &mut self,
        command: crate::commands::SemanticCommandId,
        source: Option<Source>,
    ) {
        use crate::commands::SemanticCommandId as Id;
        match command {
            Id::ServeClose => self.cancel_invite_ways(),
            Id::ServeIssueInvite | Id::ServeInvitePhone
                if self.access_reading().ready && self.access_reading().running == Some(true) =>
            {
                if self.invite_choices.is_none() {
                    self.choose_delivery(command);
                    self.begin_invite_ways();
                } else {
                    // Keep the grant, ways and reviewed serial when changing delivery.
                    self.issuance.phone = command == Id::ServeInvitePhone;
                }
            }
            Id::ServeNetworkDetails | Id::SettingsRowOpen if source == Some(Source::Network) => {
                if let Some(c) = &mut self.invite_choices {
                    c.expanded = !c.expanded
                }
            }
            Id::ServeToggleAddress => {
                if let (Some(c), Some(s)) = (&mut self.invite_choices, source) {
                    c.toggle(s)
                }
            }
            _ => {}
        }
    }
    fn initial_choices(&self, held: &[Relay]) -> Choices {
        let (ips, names) = self.network_group();
        let mut choices = Choices::enter(
            !ips.is_empty() || !names.is_empty(),
            self.invite_sources.wsl_port.is_some(),
            held,
        );
        choices.observe_ports(self.serving_listener(), &self.invite_sources);
        choices
    }
    pub fn begin_invite_ways(&mut self) {
        self.invite_choices = Some(self.initial_choices(self.invite_relays()));
        self.restore_invite_draft();
    }
    fn restore_invite_draft(&mut self) {
        self.issuance.revealed = false;
        self.issuance.reviewing = self
            .access_reading
            .invite
            .is_standing()
            .then_some(self.access_reading.invite.serial);
        if let Some(saved) = &self.issuance.saved {
            let mut choices = saved.choices.clone();
            choices.observe_ports(self.serving_listener(), &self.invite_sources);
            self.invite_choices = Some(choices);
            self.issuance.grant = saved.grant.clone();
            self.issuance.sharing = saved.sharing;
            self.issuance.read_explicit = saved.read_explicit;
        }
    }
    pub fn has_saved_invite_draft(&self) -> bool {
        self.issuance.saved.is_some()
    }
    pub fn invite_ways(&self) -> Option<Review> {
        let c = self.invite_choices.as_ref()?;
        let (ips, names) = self.network_group();
        let network = !ips.is_empty() || !names.is_empty();
        let held = self.invite_relays();
        let host = self.invite_sources.wsl_port;
        let mut rows = vec![];
        let mut notices = vec![];
        let mut remedies = vec![];
        let mut notice = |key, text| notices.push(Notice { key, text });
        if network || c.network {
            rows.push(Row {
                source: Source::Network,
                selected: c.network,
                name: if network {
                    "Network addresses"
                } else {
                    "Network addresses unavailable"
                }
                .into(),
                recovery: None,
            });
            if !c.network {
                notice(
                    "omitted",
                    crate::connectivity::OMIT_AUTOMATIC_DIRECT_NOTE.into(),
                );
            } else if network && c.expanded {
                notice(
                    "addresses",
                    ips.iter()
                        .map(ToString::to_string)
                        .chain(names.iter().map(|n| {
                            configured_details(n, self.serving_listener(), &self.invite_sources)
                        }))
                        .collect::<Vec<_>>()
                        .join(", "),
                );
                if let Some(udp) = self.invite_sources.udp {
                    notice("udp", format!("UDP listener · {}", udp.address));
                }
            }
        }
        if let Some(e) = &self.invite_sources.scan_error {
            notice("scan", format!("Address scan failed. {e}"))
        }
        if host.is_some() || c.wsl {
            rows.push(Row {
                source: Source::Wsl,
                selected: c.wsl,
                name: "Windows and WSL on this computer".into(),
                recovery: None,
            });
            notice("host", HOST_ONLY.into());
        }
        let none = !network && host.is_none() && !held.iter().any(eligible);
        if none || (c.network && !network) {
            remedies.push(if self.serving_listener().reachable_by_others() {
                Recovery::Hostname
            } else {
                Recovery::Listener
            });
            remedies.push(Recovery::AddRelay);
        }
        for a in held
            .iter()
            .filter(|r| eligible(r) || none)
            .map(|r| &r.address)
            .chain(&c.relays)
            .collect::<BTreeSet<_>>()
        {
            let selected = c.relays.contains(a);
            let (status, recovery) = match held.iter().find(|r| r.address == *a) {
                None => (" · Removed", Some(Recovery::Restore(a.clone()))),
                Some(r) if r.state == RelayState::LoginNeeded => {
                    (" · Login needed", Some(Recovery::Login(a.clone())))
                }
                Some(r) if !r.serve_through => (
                    " · Serving through this relay is off",
                    Some(Recovery::Serve(a.clone())),
                ),
                Some(r) if !eligible(r) => (" · Unusable address", Some(Recovery::AddRelay)),
                Some(r) if r.state == RelayState::Unreachable => (" · Unreachable", None),
                Some(_) => ("", None),
            };
            rows.push(Row {
                source: Source::Relay(a.clone()),
                selected,
                name: format!("{a}{status}"),
                recovery,
            });
        }
        let extras = &c.extras;
        let added = !extras.is_empty();
        if let Some(reason) = self.invite_udp_failure() {
            notice("udp-failed", reason);
        }
        if c.mapping_changed && (added || c.network) {
            notice("mapping", MAPPING_CHANGED.into());
        }
        if added && let ListenerState::Open { address } = self.serving_listener() {
            let udp = self.invite_sources.udp.map_or_else(
                || "UDP unavailable · offering TCP only".to_owned(),
                |u| format!("UDP {}", u.address),
            );
            notice("forwarding", format!("Local TCP {address} · {udp}"));
        }
        if let Some(w) = c.warning(held, added) {
            notice("relay", w.into())
        }
        let request = match c.request(
            self.serving_listener(),
            &self.invite_sources,
            &names,
            held,
            extras,
        ) {
            Ok(r) if self.access_reading().ready && self.access_reading().running == Some(true) => {
                let mut r = r;
                r.reviewed_invite = Some(self.issuance.reviewing.unwrap_or_default());
                Some(review_grant(
                    r,
                    &self.issuance.grant,
                    Some(self.issuance.sharing.unwrap_or(true)),
                    self.issuance.sharing.is_some(),
                    self.issuance.read_explicit,
                ))
            }
            Ok(_) => None,
            Err(reason) => {
                notice("problem", reason);
                None
            }
        };
        Some(Review {
            rows,
            notices,
            remedies,
            network_details: (network && c.network).then_some(if c.expanded {
                "Hide network addresses"
            } else {
                "Show network addresses"
            }),
            request,
        })
    }
}

use crate::paired_peers::GrantDraft;
use shaman_protocol::{IssueInviteRequest, IssuedInvite, PeerGrantPreset};
use std::time::SystemTime;

/// A terminal too small for the network disclosure must stay private.
pub fn review_grant(
    offer: IssueInviteRequest,
    draft: &GrantDraft,
    sharing: Option<bool>,
    share_explicit: bool,
    read_explicit: bool,
) -> IssueInviteRequest {
    let grant = draft.grant();
    if let Some(share) = sharing {
        return offer
            .granting(grant)
            .with_reviewed_sharing(share, share_explicit, read_explicit);
    }
    offer.granting(shaman_protocol::PeerGrant::new(
        grant
            .capabilities()
            .iter()
            .copied()
            .filter(|c| *c != shaman_protocol::PeerCapability::NetworkRead),
        grant.posture_ceiling(),
    ))
}

pub fn grant_summary(grant: &shaman_protocol::PeerGrant) -> String {
    let mut summary = grant.summary();
    let details = permissions(grant);
    if !details.is_empty() {
        summary.push_str(" · ");
        summary.push_str(&details);
    }
    summary
}

pub const ALL_UNAVAILABLE: &str =
    "All offered ways are unavailable. Create a replacement with current ways.";

fn hostname_endpoints(names: &[String], listener: Option<u16>) -> BTreeSet<(String, u16)> {
    let ports = listener.and_then(|p| shaman_protocol::DirectPorts::from_tcp(p).ok());
    names
        .iter()
        .filter_map(|name| {
            let spec = shaman_protocol::HostnameSpec::parse(name).ok()?;
            Some((
                spec.canonical_key().0,
                spec.resolve_effective(ports)?.tcp.get(),
            ))
        })
        .collect()
}

pub fn permissions(grant: &shaman_protocol::PeerGrant) -> String {
    grant
        .capabilities()
        .iter()
        .map(|cap| crate::paired_peers::capability_words(*cap).label)
        .collect::<Vec<_>>()
        .join(", ")
}

pub const TERMS: &str = "The first device gets access here, replacing its entire previous grant.";
pub const PRESETS: &str = "Observe / ask reads sessions. Operate / routine (default) also runs sessions, browses directories, reads usage and reads and changes GitHub as this machine is signed in to GitHub. Full / unrestricted includes autonomous work. Choose individual permissions for custom access or paused for none.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IssueFailure {
    Refused(Box<shaman_protocol::SessionError>),
    Unconfirmed,
}
impl IssueFailure {
    pub fn message(&self) -> String {
        match self{
            Self::Refused(error)=>error.message.clone(),
            Self::Unconfirmed=>"Could not confirm creation. Check serving, current invites and selected ways before trying again.".into(),
        }
    }
}
pub type IssueResult = Result<IssuedInvite, IssueFailure>;

pub const INVITE_USED: &str = "Your invite was used.";

/// Non-secret outcome kept for the issuing view after its copy is withdrawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InviteEnd {
    Replaced,
    Expired,
    Spent,
    Discarded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Attachment {
    Current,
    Disconnected,
    AwaitingStanding,
}

#[derive(Clone, Debug)]
struct SavedDraft {
    choices: Choices,
    grant: GrantDraft,
    sharing: Option<bool>,
    read_explicit: bool,
}

#[derive(Clone, Debug)]
struct PendingInvite {
    id: uuid::Uuid,
    grant: shaman_protocol::PeerGrant,
    draft: Option<SavedDraft>,
    request: IssueInviteRequest,
}

#[derive(Clone, Debug)]
pub struct Issuance {
    saved: Option<SavedDraft>,
    reviewing: Option<u64>,
    attachment: Attachment,
    phone: bool,
    pub showing_qr: bool,
    pub grant: GrantDraft,
    pub expanded: bool,
    pub sharing: Option<bool>,
    pub read_explicit: bool,
    pending: Option<Box<PendingInvite>>,
    private: Option<IssuedInvite>,
    pub revealed: bool,
    pub message: Option<String>,
    ended: Option<(u64, InviteEnd)>,
}

impl Default for Issuance {
    fn default() -> Self {
        Self {
            phone: false,
            showing_qr: false,
            grant: GrantDraft::new(PeerGrantPreset::Operate.grant()),
            expanded: false,
            sharing: None,
            read_explicit: false,
            saved: None,
            reviewing: None,
            attachment: Attachment::Current,
            pending: None,
            private: None,
            revealed: false,
            message: None,
            ended: None,
        }
    }
}
impl Issuance {
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    // The ordered attach snapshot includes an empty standing. Only a matching
    // snapshot from the original run may unlock a retained copy.
    pub(crate) fn detach(
        &mut self,
        previous: Option<uuid::Uuid>,
        event: &crate::events::ManagedEvent,
    ) {
        use crate::events::ManagedEvent::*;
        let retain = match event {
            Connected(health) => previous == Some(health.instance_id),
            Recovering(_) | Connecting => previous.is_some(),
            _ => false,
        };
        if !retain {
            *self = Self::default();
            return;
        }
        *self = Self {
            private: self.private.take(),
            saved: self.saved.take(),
            attachment: if matches!(event, Connected(_)) {
                Attachment::AwaitingStanding
            } else {
                Attachment::Disconnected
            },
            ..Default::default()
        };
    }
    pub(crate) fn stop(&mut self) {
        let ended = self
            .private
            .as_ref()
            .map(|i| (i.serial, InviteEnd::Discarded))
            .or(self.ended);
        *self = Self {
            message: ended
                .filter(|(_, reason)| *reason == InviteEnd::Discarded)
                .map(|_| "Serving stopped and discarded your invite.".into()),
            ended,
            ..Default::default()
        };
    }
    pub(crate) fn observe(&mut self, standing: &shaman_protocol::InviteStanding) {
        if self.attachment == Attachment::Disconnected {
            return;
        }
        let reconciling = self.attachment == Attachment::AwaitingStanding;
        self.attachment = Attachment::Current;
        let Some(i) = self.private.as_ref() else {
            return;
        };
        if reconciling && standing.serial < i.serial {
            self.stop();
            return;
        }
        if standing.serial < i.serial {
            return;
        }
        let reason = if standing.serial > i.serial {
            InviteEnd::Replaced
        } else {
            use shaman_protocol::InviteState;
            match standing.state {
                InviteState::Standing => return,
                InviteState::Expired => InviteEnd::Expired,
                InviteState::Discarded => InviteEnd::Discarded,
                InviteState::Spent => InviteEnd::Spent,
            }
        };
        self.ended = Some((i.serial, reason));
        self.private = None;
        self.saved = None;
        self.showing_qr = false;
        self.revealed = false;
        self.message = Some(
            match reason {
                InviteEnd::Replaced => "Your invite was replaced.",
                InviteEnd::Expired => "Your invite expired.",
                InviteEnd::Discarded => "Your invite was cancelled.",
                InviteEnd::Spent => INVITE_USED,
            }
            .into(),
        );
    }
    pub fn ended(&self, serial: u64) -> Option<InviteEnd> {
        self.ended.filter(|(s, _)| *s == serial).map(|(_, end)| end)
    }
    pub fn copy_result(&mut self, serial: u64, ok: bool) {
        if self.private.as_ref().is_some_and(|i| i.serial == serial) {
            self.message = Some(
                (if ok {
                    "Invite copied"
                } else {
                    "Copy failed. Show the invite, select all its text and copy manually."
                })
                .into(),
            );
        }
    }
}
impl ClientModel {
    pub fn choose_delivery(&mut self, command: crate::commands::SemanticCommandId) {
        self.cancel_invite_ways();
        self.issuance.phone = command == crate::commands::SemanticCommandId::ServeInvitePhone;
    }
    pub fn show_invite_qr(&mut self, show: bool, now: SystemTime) {
        self.issuance.showing_qr = show && self.private_invite(now).is_some();
    }
    pub fn issuance(&self) -> &Issuance {
        &self.issuance
    }
    pub fn edit_issuance(&mut self, edit: impl FnOnce(&mut Issuance)) {
        if self.invite_choices.is_some() && !self.issuance.pending() {
            edit(&mut self.issuance)
        }
    }
    pub fn reveal_invite(&mut self, reveal: bool) {
        self.issuance.revealed = reveal
            && self.issuance.attachment == Attachment::Current
            && self.issuance.private.is_some()
    }
    pub fn invite_copied(&mut self, serial: u64, ok: bool) {
        self.issuance.copy_result(serial, ok)
    }
    /// The direct reply is authoritative even when the standing stream lags.
    /// A reconnect requires fresh standing before the copy is available.
    pub fn private_invite(&self, now: SystemTime) -> Option<&IssuedInvite> {
        self.issuance
            .private
            .as_ref()
            .filter(|i| self.issuance.attachment == Attachment::Current && now < i.expires_at)
    }
    pub fn acknowledge_invite(&mut self, now: SystemTime, seen: Option<u64>) {
        if self.invite_choices.is_some()
            && !self.issuance.pending()
            && self.live_serial(now) == seen
        {
            self.issuance.reviewing = seen;
            self.issuance.message = None;
        }
    }

    pub fn live_terms(&self, now: SystemTime) -> Option<String> {
        self.live_serial(now)?;
        let live = self.access_reading.invite.live.as_ref()?;
        let ways = live
            .ways
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!("{} · {ways}", grant_summary(&live.grant)))
    }

    pub fn invite_warning(&self, now: SystemTime) -> Option<&'static str> {
        self.live_serial(now)?;
        let live = self.access_reading.invite.live.as_ref()?;
        let (ips, names) = self.network_group();
        let sources = self.invite_sources();
        let open = self.serving_listener().reachable_by_others();
        let reliable = sources.scan_error.is_none() && !sources.scan_overflow;
        let current = hostname_endpoints(
            &names,
            match self.serving_listener() {
                ListenerState::Open { address } => Some(address.port()),
                _ => None,
            },
        );
        let original = hostname_endpoints(
            &live.configured_hostnames,
            live.network.as_ref().map(|n| n.listener.port()),
        );
        let addresses = |ips: &[SocketAddr]| ips.iter().copied().collect::<BTreeSet<_>>();
        let mut changed = live.network.as_ref().is_some_and(|network| {
            self.serving_listener()
                != &ListenerState::Open {
                    address: network.listener,
                }
                || sources.udp != network.udp
                || network.automatic
                    && ((reliable && addresses(&ips) != addresses(&live.automatic_addresses))
                        || current != original)
        });
        let mut unavailable = 0;
        for way in &live.ways {
            let gone = match way {
                Way::Direct(a) => {
                    !open || reliable && live.automatic_addresses.contains(a) && !ips.contains(a)
                }
                Way::Hostname { host, port } => {
                    let endpoint = (host.to_ascii_lowercase(), *port);
                    !open || original.contains(&endpoint) && !current.contains(&endpoint)
                }
                Way::Relay(a) => {
                    self.access_reading.relays.is_some()
                        && !self.invite_relays().iter().any(|r| {
                            &r.address == a && eligible(r) && r.state != RelayState::Unreachable
                        })
                }
                Way::Wsl { port } => sources.wsl_port != Some(*port),
                Way::Unknown => false,
            };
            changed |= gone;
            unavailable += usize::from(gone);
        }
        if unavailable > 0 && unavailable == live.ways.len() {
            Some(ALL_UNAVAILABLE)
        } else {
            changed.then_some("Some ways changed. The original invite is unchanged and other ways may still work.")
        }
    }

    pub fn live_serial(&self, now: SystemTime) -> Option<u64> {
        let s = &self.access_reading.invite;
        (self.issuance.attachment == Attachment::Current
            && s.is_standing()
            && s.live.as_ref().is_none_or(|live| live.expires_at > now)
            && self
                .issuance
                .private
                .as_ref()
                .is_none_or(|i| i.expires_at > now))
        .then_some(s.serial)
    }
    /// Register either renderer's confirmed request before dispatch.
    pub fn track_issuance(&mut self, id: uuid::Uuid, request: &IssueInviteRequest) -> bool {
        if self.issuance.pending() {
            return false;
        }
        let grant = request
            .grant
            .grant()
            .unwrap_or_else(|| PeerGrantPreset::Operate.unreviewed_grant());
        let draft = self.invite_choices.clone().map(|choices| SavedDraft {
            choices,
            grant: GrantDraft::new(grant.clone()),
            sharing: request
                .network_sharing
                .filter(|_| request.network_sharing_explicit),
            read_explicit: request.network_read_explicit,
        });
        self.issuance.pending = Some(Box::new(PendingInvite {
            id,
            grant,
            draft,
            request: request.clone(),
        }));
        self.issuance.message = None;
        true
    }
    pub fn start_issuance(
        &mut self,
        reviewed: &IssueInviteRequest,
        now: SystemTime,
    ) -> Option<(uuid::Uuid, IssueInviteRequest)> {
        if self.issuance.pending()
            || self.issuance.attachment != Attachment::Current
            || self.issuance.reviewing != self.live_serial(now)
        {
            return None;
        }
        let request = self.invite_ways()?.request?;
        if &request != reviewed {
            self.issuance.message = Some("The invite or ways changed. Review them again.".into());
            return None;
        }
        let id = uuid::Uuid::new_v4();
        self.track_issuance(id, &request);
        Some((id, request))
    }
    pub fn pending_grant(&self, id: uuid::Uuid) -> Option<&shaman_protocol::PeerGrant> {
        self.issuance
            .pending
            .as_ref()
            .filter(|pending| pending.id == id)
            .map(|pending| &pending.grant)
    }
    pub fn finish_issuance(&mut self, id: uuid::Uuid, result: IssueResult) -> bool {
        if self.pending_grant(id).is_none() {
            return false;
        }
        let pending = self.issuance.pending.take().expect("matching issuance");
        let i = match result {
            Err(reason) => {
                self.issuance.message = Some(reason.message());
                return false;
            }
            Ok(invite) => invite,
        };
        // The direct reply can overtake the ordered stream. Advance the whole
        // ordinary standing together, leaving independent bound invites alone.
        let standing = &mut self.access_reading.invite;
        if standing.serial < i.serial {
            let request = pending.request;
            standing.serial = i.serial;
            standing.state = shaman_protocol::InviteState::Standing;
            standing.redeemed_by = None;
            standing.live = Some(Box::new(shaman_protocol::LiveInvite {
                expires_at: i.expires_at,
                grant: pending.grant,
                ways: i.ways.clone(),
                network: request.reviewed_network,
                configured_hostnames: request.configured_hostnames,
                automatic_addresses: request
                    .ways
                    .iter()
                    .filter_map(|w| {
                        if let Way::Direct(a) = w {
                            Some(*a)
                        } else {
                            None
                        }
                    })
                    .collect(),
            }));
        }
        self.issuance.saved = pending.draft;
        let phone = self.issuance.phone;
        self.cancel_invite_ways();
        self.issuance.showing_qr = phone;
        self.issuance.ended = None;
        self.issuance.private = Some(i);
        self.issuance.observe(&self.access_reading.invite);
        self.issuance.private.is_some()
    }
}
pub fn lifetime(invite: &shaman_protocol::IssuedInvite, now: std::time::SystemTime) -> String {
    remaining(invite.expires_at, now)
}
pub fn remaining(expires_at: SystemTime, now: SystemTime) -> String {
    let seconds = expires_at.duration_since(now).unwrap_or_default().as_secs();
    format!(
        "Anyone can use this once · {}:{:02} left of ten minutes",
        seconds / 60,
        seconds % 60
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    fn model() -> ClientModel {
        let mut model =
            ClientModel::new(shaman_protocol::Workspace::directory(std::env::temp_dir()));
        model.access_reading.ready = true;
        model.access_reading.running = Some(true);
        model
    }
    fn event(m: &mut ClientModel, event: crate::events::ManagedEvent) {
        let _ = m.take_lifecycle_event(&event, std::time::Instant::now());
    }
    #[test]
    fn only_a_matching_reattachment_unlocks_the_original_bytes() {
        use crate::events::{ManagedEvent::*, RecoveryStatus};
        use shaman_protocol::SessionId;
        let run = SessionId::new();
        let now = SystemTime::UNIX_EPOCH;
        for (instance, serial, restored) in [
            (run, 7, true),
            (run, 0, false),
            (run, 8, false),
            (SessionId::new(), 7, false),
        ] {
            let mut m = model();
            event(&mut m, Connected(crate::fixtures::health(run)));
            let request = IssueInviteRequest::offering(vec![Way::Wsl { port: 123 }]);
            let id = uuid::Uuid::new_v4();
            let issued = IssuedInvite {
                direct: vec![],
                serial: 7,
                expires_at: now + std::time::Duration::from_secs(60),
                ways: request.ways.clone(),
                invite: "original".into(),
            };
            assert!(m.track_issuance(id, &request));
            assert!(m.finish_issuance(id, Ok(issued.clone())));
            m.reveal_invite(true);
            let lost = uuid::Uuid::new_v4();
            assert!(m.track_issuance(lost, &request));
            event(
                &mut m,
                Recovering(RecoveryStatus {
                    attempt: 1,
                    retry_in: std::time::Duration::from_millis(1),
                    unreachable: None,
                }),
            );
            assert!(m.private_invite(now).is_none());
            event(
                &mut m,
                InviteStanding(shaman_protocol::InviteStanding {
                    serial: 7,
                    ..Default::default()
                }),
            );
            assert!(m.private_invite(now).is_none());
            event(&mut m, Connected(crate::fixtures::health(instance)));
            assert!(m.private_invite(now).is_none());
            assert!(!m.finish_issuance(lost, Ok(issued.clone())));
            event(
                &mut m,
                InviteStanding(shaman_protocol::InviteStanding {
                    serial,
                    ..Default::default()
                }),
            );
            assert!(!m.issuance.revealed);
            assert_eq!(m.private_invite(now), restored.then_some(&issued));
            assert!(!m.issuance.pending());
        }
    }

    #[test]
    fn warning_compares_sets_and_effective_hostname_ports() {
        let mut m = model();
        let now = SystemTime::UNIX_EPOCH;
        let listener = "0.0.0.0:7443".parse().unwrap();
        let ips = vec![
            "10.0.0.1:7443".parse().unwrap(),
            "10.0.0.2:7443".parse().unwrap(),
        ];
        m.hear_serving_listener(ListenerState::Open { address: listener });
        m.invite_sources.addresses = ips.clone();
        m.settings.serving.hostnames = vec!["desk.example:8443".into(), "desk.example".into()];
        let relay = "https://relay.example";
        m.access_reading.relays = Some(shaman_protocol::RelayListing {
            instance: uuid::Uuid::new_v4(),
            revision: 1,
            relays: vec![Relay {
                address: relay.into(),
                state: RelayState::LoggedIn,
                serve_through: true,
                unreachable: None,
                account: None,
                login: None,
                login_needed_notice: None,
                pinned_in: None,
            }],
        });
        let live = shaman_protocol::LiveInvite {
            expires_at: now + std::time::Duration::from_secs(1),
            grant: PeerGrantPreset::Observe.grant(),
            network: Some(ReviewedNetwork {
                listener,
                udp: None,
                automatic: true,
            }),
            configured_hostnames: vec!["Desk.EXAMPLE".into(), "desk.example:8443".into()],
            automatic_addresses: ips.iter().rev().copied().collect(),
            ways: vec![
                Way::Direct(ips[0]),
                Way::Direct(ips[1]),
                Way::Relay(relay.into()),
                Way::Hostname {
                    host: "desk.example".into(),
                    port: 7443,
                },
                Way::Hostname {
                    host: "desk.example".into(),
                    port: 8443,
                },
            ],
        };
        m.access_reading.invite = shaman_protocol::InviteStanding {
            serial: 1,
            live: Some(Box::new(live)),
            ..Default::default()
        };
        assert_eq!(m.invite_warning(now), None);
        m.invite_sources.addresses.clear();
        assert!(m.invite_warning(now).unwrap().contains("Some ways changed"));
        m.access_reading.relays.as_mut().unwrap().relays.clear();
        m.hear_serving_listener(ListenerState::Open {
            address: "0.0.0.0:9443".parse().unwrap(),
        });
        assert_ne!(m.invite_warning(now), Some(ALL_UNAVAILABLE));
        m.settings.serving.hostnames.remove(0);
        assert_eq!(m.invite_warning(now), Some(ALL_UNAVAILABLE));
        assert!(
            m.live_serial(now + std::time::Duration::from_secs(1))
                .is_none()
        );
    }

    #[test]
    fn direct_replacement_overtakes_standing_and_shutdown_explains_discard() {
        use crate::events::ManagedEvent;
        let mut m = model();
        let now = SystemTime::UNIX_EPOCH;
        let old = shaman_protocol::InviteStanding {
            serial: 7,
            ..Default::default()
        };
        event(&mut m, ManagedEvent::InviteStanding(old.clone()));
        m.prepare_invite_ways(vec![Way::Wsl { port: 42 }], None, &[]);
        let (id, request) = m
            .start_issuance(&m.invite_ways().unwrap().request.unwrap(), now)
            .unwrap();
        assert!(m.finish_issuance(
            id,
            Ok(IssuedInvite {
                direct: vec![],
                serial: 8,
                ways: request.ways,
                invite: "replacement".into(),
                expires_at: now + std::time::Duration::from_secs(2)
            })
        ));
        event(&mut m, ManagedEvent::InviteStanding(old));
        assert_eq!(m.live_serial(now), Some(8));
        assert!(m.live_terms(now).unwrap().contains("42"));
        event(
            &mut m,
            ManagedEvent::ServingListener(ListenerState::Off, false),
        );
        event(
            &mut m,
            ManagedEvent::InviteStanding(shaman_protocol::InviteStanding {
                serial: 8,
                state: shaman_protocol::InviteState::Discarded,
                ..Default::default()
            }),
        );
        assert!(m.private_invite(now).is_none() && m.live_serial(now).is_none());
        assert!(m.issuance.message.as_ref().unwrap().contains("discarded"));
    }

    #[test]
    fn replacement_restores_invite_addresses_and_rechecks_listener_ports() {
        let mut m = model();
        let now = SystemTime::UNIX_EPOCH;
        let open = |port| ListenerState::Open {
            address: format!("10.0.0.1:{port}").parse().unwrap(),
        };
        m.hear_serving_listener(open(7443));
        m.begin_invite_ways();
        let extras = m.invite_extras_mut().unwrap();
        extras
            .save_endpoint(None, "edge.example:443 (udp 444)")
            .unwrap();
        extras.save_endpoint(None, "[2001:db8::1]:443").unwrap();
        let review = m.invite_ways().unwrap().request.unwrap();
        let (id, _) = m.start_issuance(&review, now).unwrap();
        assert!(m.finish_issuance(
            id,
            Ok(IssuedInvite {
                direct: vec![],
                serial: 1,
                ways: vec![],
                invite: "first".into(),
                expires_at: now + std::time::Duration::from_secs(60),
            })
        ));
        m.cancel_invite_ways();
        m.hear_serving_listener(open(8443));
        m.begin_invite_ways();
        let replacement = m.invite_ways().unwrap();
        assert!(
            replacement
                .notices
                .iter()
                .any(|n| n.text == MAPPING_CHANGED)
        );
        let request = replacement.request.unwrap();
        assert_eq!(request.invite_only_hostnames, review.invite_only_hostnames);
        assert_eq!(request.manual_addresses, review.manual_addresses);
        assert_eq!(request.reviewed_network.unwrap().listener.port(), 8443);
    }

    #[test]
    fn changed_ways_and_failed_replacement_leave_the_original_copy_alone() {
        use crate::events::ManagedEvent;
        let mut m = model();
        let now = SystemTime::UNIX_EPOCH;
        let expires_at = now + std::time::Duration::from_secs(60);
        let ways = vec![Way::Wsl { port: 123 }];
        m.prepare_invite_ways(ways.clone(), None, &[]);
        let (id, request) = m
            .start_issuance(&m.invite_ways().unwrap().request.unwrap(), now)
            .unwrap();
        let issued = IssuedInvite {
            direct: vec![],
            serial: 7,
            expires_at,
            ways: ways.clone(),
            invite: "unchanged".into(),
        };
        assert!(m.finish_issuance(id, Ok(issued.clone())));
        let live = shaman_protocol::LiveInvite {
            ways,
            grant: request.grant.grant().unwrap(),
            expires_at,
            network: None,
            configured_hostnames: vec![],
            automatic_addresses: vec![],
        };
        event(
            &mut m,
            ManagedEvent::InviteStanding(shaman_protocol::InviteStanding {
                serial: 7,
                live: Some(Box::new(live)),
                ..Default::default()
            }),
        );
        assert_eq!(m.invite_warning(now), None);
        m.invite_sources.wsl_port = Some(124);
        assert!(m.invite_warning(now).unwrap().contains("All offered ways"));
        m.begin_invite_ways();
        let review = m.invite_ways().unwrap().request.unwrap();
        assert_eq!(review.reviewed_invite, Some(7));
        let (id, _) = m.start_issuance(&review, SystemTime::UNIX_EPOCH).unwrap();
        assert!(!m.finish_issuance(id, Err(IssueFailure::Unconfirmed)));
        assert_eq!(m.private_invite(now), Some(&issued));
        event(
            &mut m,
            ManagedEvent::InviteStanding(shaman_protocol::InviteStanding {
                serial: 8,
                ..Default::default()
            }),
        );
        assert!(m.start_issuance(&review, SystemTime::UNIX_EPOCH).is_none());
        assert!(m.private_invite(now).is_none());
    }

    #[test]
    fn direct_reply_precedes_standing_and_only_the_issuer_can_copy_before_expiry() {
        let mut issuer = model();
        let mut observer = model();
        let now = SystemTime::UNIX_EPOCH;
        let expires_at = now + std::time::Duration::from_secs(600);
        issuer.prepare_invite_ways(vec![Way::Wsl { port: 1234 }], None, &[]);
        let review = issuer.invite_ways().unwrap().request.unwrap();
        let (id, _) = issuer
            .start_issuance(&review, SystemTime::UNIX_EPOCH)
            .unwrap();
        let issued = IssuedInvite {
            direct: vec![],
            invite: "private-value".into(),
            serial: 1,
            expires_at,
            ways: review.ways,
        };
        assert!(!issuer.finish_issuance(uuid::Uuid::new_v4(), Ok(issued.clone())));
        assert!(issuer.finish_issuance(id, Ok(issued)));
        assert!(issuer.private_invite(now).is_some());
        for client in [&mut issuer, &mut observer] {
            event(
                client,
                crate::events::ManagedEvent::InviteStanding(shaman_protocol::InviteStanding {
                    serial: 1,
                    state: shaman_protocol::InviteState::Standing,
                    ..Default::default()
                }),
            );
            assert!(!format!("{client:?}").contains("private-value"));
        }
        observer.show_invite_qr(true, now);
        assert!(!observer.issuance().showing_qr);
        assert!(observer.private_invite(now).is_none());
        assert!(lifetime(issuer.private_invite(now).unwrap(), now).contains("10:00"));
        assert!(issuer.private_invite(expires_at).is_none());
    }
    #[test]
    fn phone_replacement_requires_the_reviewed_serial_and_cancel_keeps_the_original() {
        use crate::commands::SemanticCommandId as Id;
        let mut m = model();
        let now = SystemTime::UNIX_EPOCH;
        let ways = vec![Way::Wsl { port: 1234 }];
        m.prepare_invite_ways(ways.clone(), None, &[]);
        m.invite_way_command(Id::ServeInvitePhone, None);
        let initial = m.invite_ways().unwrap().request.unwrap();
        let (id, _) = m.start_issuance(&initial, now).unwrap();
        assert!(m.finish_issuance(
            id,
            Ok(IssuedInvite {
                direct: vec![],
                invite: "original".into(),
                serial: 7,
                ways,
                expires_at: now + std::time::Duration::from_secs(60)
            })
        ));
        assert!(m.issuance().showing_qr);
        m.invite_way_command(Id::ServeInvitePhone, None);
        assert!(!m.issuance().showing_qr);
        let replacement = m.invite_ways().unwrap().request.unwrap();
        assert_eq!(replacement.reviewed_invite, Some(7));
        assert!(m.start_issuance(&initial, now).is_none());
        m.invite_way_command(Id::ServeClose, None);
        assert_eq!(m.private_invite(now).unwrap().serial, 7);
        m.invite_way_command(Id::ServeInvitePhone, None);
        event(
            &mut m,
            crate::events::ManagedEvent::InviteStanding(shaman_protocol::InviteStanding {
                serial: 8,
                state: shaman_protocol::InviteState::Standing,
                ..Default::default()
            }),
        );
        assert!(m.start_issuance(&replacement, now).is_none());
        assert!(m.private_invite(now).is_none());
        m.acknowledge_invite(now, Some(8));
        let current = m.invite_ways().unwrap().request.unwrap();
        assert_eq!(current.reviewed_invite, Some(8));
        assert!(m.start_issuance(&current, now).is_some());
    }
    #[test]
    fn an_older_invite_ending_preserves_a_new_review_and_request() {
        let mut m = model();
        m.prepare_invite_ways(vec![Way::Wsl { port: 1234 }], None, &[]);
        let review = m.invite_ways().unwrap().request.unwrap();
        let (id, _) = m.start_issuance(&review, SystemTime::UNIX_EPOCH).unwrap();
        assert!(m.finish_issuance(
            id,
            Ok(IssuedInvite {
                direct: vec![],
                invite: "old".into(),
                serial: 1,
                expires_at: SystemTime::UNIX_EPOCH,
                ways: review.ways.clone()
            })
        ));
        m.prepare_invite_ways(review.ways.clone(), None, &[]);
        m.edit_issuance(|draft| {
            draft.expanded = true;
            draft.sharing = Some(false)
        });
        let id = uuid::Uuid::new_v4();
        assert!(m.track_issuance(id, &review));
        event(
            &mut m,
            crate::events::ManagedEvent::InviteStanding(shaman_protocol::InviteStanding {
                serial: 1,
                state: shaman_protocol::InviteState::Expired,
                ..Default::default()
            }),
        );
        assert!(m.issuance().expanded);
        assert_eq!(m.issuance().sharing, Some(false));
        assert!(m.pending_grant(id).is_some());
        assert!(m.issuance().private.is_none());
    }
    #[test]
    fn forwarding_changes_only_implicit_ports_and_warns_on_rebind() {
        let mut m = model();
        let listener = |port| ListenerState::Open {
            address: format!("10.0.0.1:{port}").parse().unwrap(),
        };
        m.hear_serving_listener(listener(443));
        m.begin_invite_ways();
        m.invite_extras_mut()
            .unwrap()
            .save_endpoint(None, "edge.example:80 (udp 81)")
            .unwrap();
        let external = shaman_protocol::DirectPorts::from_dual(80, 81).unwrap();
        assert!(
            port_details(m.serving_listener(), m.invite_sources(), Some(external))
                .starts_with("TCP 80 only")
        );
        m.hear_serving_listener(listener(444));
        m.hear_serving_direct_addresses(InviteSources {
            udp: Some(shaman_protocol::InviteUdp {
                address: "10.0.0.1:445".parse().unwrap(),
                dual_stack: false,
            }),
            ..Default::default()
        });
        assert!(
            m.invite_ways()
                .unwrap()
                .notices
                .iter()
                .any(|n| n.text == MAPPING_CHANGED)
        );
        for (ports, expected) in [
            (None, "TCP 444 · UDP 445"),
            (Some(external), "TCP 80 · UDP 81"),
            (
                Some(shaman_protocol::DirectPorts::from_tcp(80).unwrap()),
                "TCP 80 only",
            ),
        ] {
            assert!(
                port_details(m.serving_listener(), m.invite_sources(), ports).starts_with(expected)
            );
        }
    }

    #[test]
    fn added_addresses_and_names_share_the_automatic_limits() {
        let mut c = Choices::enter(true, false, &[]);
        let listener = ListenerState::Open {
            address: "10.0.0.1:443".parse().unwrap(),
        };
        let mut e = Extras::default();
        for i in 1..=shaman_protocol::MAX_DIRECT_ADDRESSES {
            e.save_endpoint(None, &format!("192.0.2.{i}:443")).unwrap();
        }
        assert!(e.save_endpoint(None, "192.0.2.100:443").is_err());
        let sources = InviteSources {
            addresses: vec!["10.0.0.1:443".parse().unwrap()],
            ..Default::default()
        };
        assert!(c.request(&listener, &sources, &[], &[], &e).is_err());
        c.network = false;
        assert!(c.request(&listener, &sources, &[], &[], &e).is_ok());
        c.network = true;
        e = Extras::default();
        for i in 0..shaman_protocol::MAX_DIRECT_HOSTNAMES {
            e.save_endpoint(None, &format!("host{i}.test")).unwrap();
        }
        assert!(
            c.request(&listener, &sources, &["persistent.test".into()], &[], &e)
                .is_err()
        );
    }

    #[test]
    fn observed_ports_survive_gaps_and_ignore_initial_arrivals() {
        let mut c = Choices::default();
        let open = |port| ListenerState::Open {
            address: format!("10.0.0.1:{port}").parse().unwrap(),
        };
        let udp = |port| InviteSources {
            udp: Some(shaman_protocol::InviteUdp {
                address: format!("10.0.0.1:{port}").parse().unwrap(),
                dual_stack: false,
            }),
            ..Default::default()
        };
        c.observe_ports(&open(443), &udp(444));
        c.observe_ports(&ListenerState::Off, &InviteSources::default());
        c.observe_ports(&open(443), &udp(444));
        assert!(!c.mapping_changed);
        c.observe_ports(&ListenerState::Off, &InviteSources::default());
        let mut changed = c.clone();
        changed.observe_ports(&open(445), &udp(444));
        assert!(changed.mapping_changed);
        c.observe_ports(&open(443), &udp(445));
        assert!(c.mapping_changed);
        let local = ListenerState::Open {
            address: "127.0.0.1:443".parse().unwrap(),
        };
        assert!(port_details(&local, &udp(444), None).contains("suspended"));
    }

    #[test]
    fn extras_round_trip_and_survive_listener_changes() {
        let mut e = Extras::default();
        for bad in [
            "example.org (udp 80)",
            "host:0",
            "host:80 (udp 0)",
            "host:80 (udp 65536)",
            "host:80 (udp 1) (udp 2)",
        ] {
            assert!(e.save_endpoint(None, bad).is_err(), "{bad}");
        }
        for bad in [
            "192.0.2.1",
            "192.0.2.1:0",
            "2001:db8::1:443",
            "[2001:db8::1]",
            "192.0.2.1:1 (udp 0)",
        ] {
            assert!(e.save_endpoint(None, bad).is_err(), "{bad}");
        }
        e.save_endpoint(None, "desk.example").unwrap();
        e.save_endpoint(None, "edge.example:443 (udp 443)").unwrap();
        e.save_endpoint(None, "[2001:db8::1]:443 (udp 444)")
            .unwrap();
        assert!(e.save_endpoint(Some("desk.example"), "bad:0").is_err());
        let c = Choices::default();
        let sources = InviteSources::default();
        for port in [1234, 5678] {
            let listener = ListenerState::Open {
                address: format!("10.0.0.1:{port}").parse().unwrap(),
            };
            let r = c.request(&listener, &sources, &[], &[], &e).unwrap();
            assert_eq!(r.reviewed_network.unwrap().listener.port(), port);
            assert_eq!(
                r.invite_only_hostnames,
                ["desk.example", "edge.example:443 (udp 443)"]
            );
            assert_eq!(r.manual_addresses, ["[2001:db8::1]:443 (udp 444)"]);
        }
        assert!(
            c.request(&ListenerState::Off, &sources, &[], &[], &e)
                .is_err()
        );
        e.remove("desk.example");
        for i in 1..shaman_protocol::MAX_DIRECT_HOSTNAMES {
            e.save_endpoint(None, &format!("host{i}.example")).unwrap();
        }
        assert!(e.save_endpoint(None, "overflow.example").is_err());
        e.save_endpoint(Some("host1.example"), "new.example")
            .unwrap();
    }
    #[test]
    fn preparation_before_listener_never_adds_host_only_to_a_network_invite() {
        use crate::commands::SemanticCommandId as Id;
        let mut m = model();
        let address = "10.1.1.2:7443".parse().unwrap();
        let open = ListenerState::Open { address };
        let mixed = vec![Way::Direct(address), Way::Wsl { port: 1234 }];
        m.prepare_invite_ways(mixed.clone(), None, &[]);
        assert!(!m.invite_choices().unwrap().wsl);
        m.hear_serving_listener(open.clone());
        assert_eq!(
            m.invite_ways().unwrap().request.unwrap().ways,
            [Way::Direct(address)]
        );
        m.hear_serving_listener(ListenerState::Off);
        m.prepare_invite_ways(mixed, None, &[]);
        m.invite_way_command(Id::ServeToggleAddress, Some(Source::Wsl));
        m.hear_serving_listener(open.clone());
        assert_eq!(
            m.invite_ways().unwrap().request.unwrap().ways,
            [Way::Wsl { port: 1234 }]
        );
        m.hear_serving_listener(ListenerState::Open {
            address: "127.0.0.1:7443".parse().unwrap(),
        });
        m.settings.serving.hostnames = vec!["home.example".into()];
        m.prepare_invite_ways(vec![Way::Wsl { port: 1234 }], None, &[]);
        m.hear_serving_listener(open);
        assert!(!m.invite_choices().unwrap().network);
        assert!(m.invite_choices().unwrap().wsl);
    }

    #[test]
    fn review_distinguishes_empty_failed_and_oversized_scans_and_resets_on_shutdown() {
        use crate::{commands::SemanticCommandId as Id, events::ManagedEvent as Event};
        let mut m = model();
        m.invite_way_command(Id::ServeIssueInvite, None);
        assert!(
            m.invite_ways()
                .unwrap()
                .notices
                .iter()
                .any(|n| n.text == NO_WAYS)
        );
        let address = "10.1.1.2:7443".parse().unwrap();
        let open = ListenerState::Open { address };
        event(&mut m, Event::ServingListener(open.clone(), true));
        m.begin_invite_ways();
        assert!(
            m.invite_ways()
                .unwrap()
                .notices
                .iter()
                .any(|n| n.text == OPEN_EMPTY)
        );
        m.settings.serving.hostnames = vec!["home.example".into()];
        let mut sources = InviteSources {
            addresses: vec![address],
            wsl_port: Some(1234),
            ..Default::default()
        };
        event(&mut m, Event::ServingDirectAddresses(sources.clone()));
        m.begin_invite_ways();
        let request = m.invite_ways().unwrap().request.unwrap();
        assert!(request.reviewed_network.unwrap().automatic);
        assert_eq!(request.configured_hostnames, ["home.example"]);
        sources.scan_error = Some("Scan failed".into());
        event(&mut m, Event::ServingDirectAddresses(sources.clone()));
        let review = m.invite_ways().unwrap();
        assert!(review.notices.iter().any(|n| n.key == "scan"));
        assert_eq!(review.request.unwrap().ways, [Way::Direct(address)]);
        sources.scan_overflow = true;
        event(&mut m, Event::ServingDirectAddresses(sources.clone()));
        assert!(m.invite_ways().unwrap().request.is_none());
        m.invite_way_command(Id::ServeToggleAddress, Some(Source::Network));
        assert!(
            m.invite_ways()
                .unwrap()
                .notices
                .iter()
                .any(|n| n.text == CHOOSE)
        );
        m.invite_way_command(Id::ServeToggleAddress, Some(Source::Wsl));
        assert!(
            m.invite_ways()
                .unwrap()
                .request
                .unwrap()
                .reviewed_network
                .is_none()
        );
        event(&mut m, Event::ServingDirectAddresses(Default::default()));
        m.begin_invite_ways();
        let request = m.invite_ways().unwrap().request.unwrap();
        assert!(request.ways.is_empty());
        assert_eq!(request.configured_hostnames, ["home.example"]);
        event(&mut m, Event::ServingListener(ListenerState::Off, false));
        assert!(m.invite_choices().is_none());
        event(&mut m, Event::ServingListener(open, true));
        m.begin_invite_ways();
        event(&mut m, Event::Connecting);
        assert!(m.invite_ways().is_none());
    }
    #[test]
    fn excess_ips_never_produce_a_partial_request() {
        let sources = InviteSources {
            addresses: (1..=65)
                .map(|i| SocketAddr::from(([10, 1, 1, i], 7443)))
                .collect(),
            ..Default::default()
        };
        assert!(
            Choices::enter(true, false, &[])
                .request(
                    &ListenerState::Open {
                        address: "0.0.0.0:7443".parse().unwrap()
                    },
                    &sources,
                    &[],
                    &[],
                    &Extras::default()
                )
                .is_err()
        );
    }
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
