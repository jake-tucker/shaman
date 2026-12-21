//! Unverified relay reports, grouped and selected by full fingerprint.
use std::collections::{HashMap, HashSet};

use shaman_protocol::{RelayMachine, RelayMachines, RelayMachinesAnswer};
use shaman_text::shown_text::{fingerprint_prefixes, folded};
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ConnectRequest(pub u64);

/// What is shown of the machines found, and what Row Focus stands on.
#[derive(Clone, Debug, Default)]
pub struct FoundMachines {
    /// The asking whose answers are taken, while one is.
    asked: Option<ConnectRequest>,
    listing: Option<LoginSnapshot>,
    offline: bool,
    /// The Relays asked, as the Server holds them, once they are known.
    relays: Vec<String>,
    /// What each answered, last. A Relay asked again goes on showing this
    /// until it answers.
    answers: HashMap<String, RelayMachinesAnswer>,
    /// Whether the Relays the asking in hand goes to have yet to be known.
    relays_awaited: bool,
    /// The Relays yet to answer the asking in hand.
    awaited: HashSet<String>,
    /// All of that as it is shown.
    groups: Vec<MachineGroup>,
    /// The machine Row Focus stands on, by its fingerprint; on the Invite field
    /// where there is none.
    selected: Option<String>,

    /// What choosing the selected machine said, until the next key.
    note: Option<String>,
}

/// One Relay's part of what is shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MachineGroup {
    pub address: String,
    pub state: GroupState,
    pub machines: Vec<FoundMachine>,
    /// Whether the Relay holds more than it listed.
    pub cut_short: bool,
}

/// How a Relay's group stands beside whatever machines it shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GroupState {
    /// It has yet to answer for the first time.
    Asking,
    /// It listed what it listed: of those, `elsewhere` are shown in another
    /// Relay's group.
    Listed {
        elsewhere: usize,
    },
    NotListed,
    LoginNeeded,
    Unreachable(String),
}

/// A machine as a row shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FoundMachine {
    pub fingerprint: String,
    /// What it goes by here: the Remote's name, or the hostname its group's
    /// Relay was told.
    pub name: String,
    /// The first characters of its fingerprint, where another row goes by
    /// that name however it is cased or composed.
    pub told_apart: Option<String>,
    pub state: MachineState,
    /// The Relays it waits at now, which are the ways a short Invite could
    /// reach it by.
    pub waiting_at: Vec<String>,
    /// The other Relays that list it, not waiting there.
    pub also_at: Vec<String>,
    /// What else it was named, as another Relay was told.
    pub also_named: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MachineState {
    Serving,
    NotServing,
    /// A Pairing this Server holds, with the Remote so named, has its key.
    RemoteAlready(String),
}

impl MachineState {
    /// Where it comes among a Relay's rows: what can be chosen first.
    fn rank(&self) -> u8 {
        match self {
            Self::Serving => 0,
            Self::RemoteAlready(_) => 1,
            Self::NotServing => 2,
        }
    }
}

impl FoundMachines {
    /// Begins finding machines afresh, as the overlay opens on them: what was
    /// shown before goes, and only answers to `asked` are taken.
    pub fn begin(&mut self, asked: ConnectRequest) {
        *self = Self {
            asked: Some(asked),
            relays_awaited: true,
            ..Self::default()
        };
    }

    /// Stops taking answers and shows nothing, as the overlay leaves `/pair`.
    pub fn end(&mut self) {
        *self = Self::default();
    }

    /// Asks every Relay again as `asked`, what each said last standing until
    /// it answers, and Row Focus where it is.
    pub fn look_again(&mut self, asked: ConnectRequest) {
        self.offline = false;
        self.asked = Some(asked);
        self.awaited.clear();
        self.relays_awaited = true;
        self.note = None;
    }

    /// Whether the asking in hand has yet to be answered, so that asking again
    /// would only ask each Relay over it: a key held down is not a reader
    /// asking. It ends, since the Server answers for each Relay within a bound.
    pub fn is_looking(&self) -> bool {
        self.relays_awaited || !self.awaited.is_empty()
    }

    /// The Relays to be asked as `asked` are `relays`, where that is the asking
    /// in hand.
    pub fn relays_known(&mut self, asked: ConnectRequest, relays: Vec<String>) {
        if self.asked != Some(asked) || !self.relays_awaited {
            return;
        }
        self.relays_awaited = false;
        self.answers.retain(|address, _| relays.contains(address));
        self.awaited = relays.iter().cloned().collect();
        self.relays = relays;
        self.settle();
    }

    /// Takes what a Relay answered `asked`, where that is the asking in hand:
    /// any other is from before this one and says nothing of it.
    pub fn answered(&mut self, asked: ConnectRequest, machines: RelayMachines) {
        if self.asked != Some(asked)
            || self.relays_awaited
            || !self.awaited.remove(&machines.address)
        {
            return;
        }
        self.answers.insert(machines.address, machines.answer);
        self.settle();
    }

    /// Works out what is shown from what has been answered, keeping Row Focus
    /// on its machine wherever that has come to stand.
    fn settle(&mut self) {
        self.groups = groups(&self.relays, &self.answers);
        if self.missing().is_some() {
            self.note = None;
        }
    }

    pub fn select(&mut self, pin: &str) {
        if self.machines().any(|m| m.fingerprint == pin) {
            self.selected = Some(pin.into());
            self.note = None;
        }
    }
    pub fn missing(&self) -> Option<&str> {
        self.selected_fingerprint()
            .filter(|_| self.selected().is_none())
    }
    pub fn request(&self) -> Option<ConnectRequest> {
        self.asked
    }
    pub fn refreshing(&self, address: &str) -> bool {
        self.answers.contains_key(address)
            && (self.relays_awaited || self.awaited.contains(address))
    }

    pub fn groups(&self) -> &[MachineGroup] {
        &self.groups
    }

    /// Every machine shown, in the order its rows are drawn.
    pub fn machines(&self) -> impl Iterator<Item = &FoundMachine> {
        self.groups.iter().flat_map(|group| &group.machines)
    }

    /// Whether any machine is shown.
    pub fn any(&self) -> bool {
        self.machines().next().is_some()
    }

    /// Whether any Relay is asked, and so whether looking again means
    /// anything.
    pub fn any_relays(&self) -> bool {
        !self.relays.is_empty()
    }

    /// The machine Row Focus stands on, by fingerprint, where it stands on one.
    pub fn selected_fingerprint(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// The machine Row Focus stands on, where it stands on one.
    pub fn selected(&self) -> Option<&FoundMachine> {
        let selected = self.selected.as_ref()?;
        self.machines()
            .find(|machine| machine.fingerprint == *selected)
    }

    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// The reader did something on the Invite field: Row Focus stands there.
    pub fn focus_invite(&mut self) {
        self.selected = None;
        self.note = None;
    }

    /// Row Focus moves between the Invite field and the machines.
    pub fn focus_next(&mut self) {
        if self.selected.is_some() {
            self.focus_invite();
        } else {
            self.walk(true);
        }
    }

    /// Row Focus moves one place back or on along the machines and the Invite
    /// field, which is the one place between the last machine and the first.
    pub fn walk(&mut self, forward: bool) {
        self.note = None;
        let rows: Vec<&str> = self
            .machines()
            .map(|machine| machine.fingerprint.as_str())
            .collect();
        let next = match (&self.selected, forward) {
            (None, true) => rows.first().copied(),
            (None, false) => rows.last().copied(),
            (Some(selected), _) => {
                let at = rows.iter().position(|row| row == selected);
                at.and_then(|at| {
                    if forward {
                        rows.get(at + 1).copied()
                    } else {
                        at.checked_sub(1).and_then(|at| rows.get(at).copied())
                    }
                })
            }
        }
        .map(str::to_owned);
        self.selected = next;
    }

    /// Chooses the machine Row Focus stands on. One waiting to be reached is
    /// asked for its code; of any other, the reader is only told what to do
    /// there. No machine listed is trusted, or asked anything, on the strength
    /// of being chosen.
    pub fn choose(&mut self) -> MachineChoice {
        let Some(machine) = self.selected() else {
            return MachineChoice::Nothing;
        };
        let name = machine.shown_name();
        self.note = Some(match &machine.state {
            MachineState::Serving => {
                let mut current = machine.clone();
                current.waiting_at.retain(|r| !self.refreshing(r));
                if !current.waiting_at.is_empty() {
                    return MachineChoice::AsksForItsCode(current);
                }
                "Refreshing…".into()
            }
            MachineState::NotServing => format!(
                "{name} isn’t waiting for connections through these relays. It may be offline or only connect to other machines."
            ),
            MachineState::RemoteAlready(remote) => {
                format!("Possible match · Already a remote ({remote})")
            }
        });
        MachineChoice::Told
    }
}

/// What came of choosing the machine Row Focus stands on.
#[derive(Debug, Eq, PartialEq)]
pub enum MachineChoice {
    /// Row Focus stands on no machine.
    Nothing,
    /// The reader was told what to do there.
    Told,
    /// It waits to be reached, so typing its code is what comes next.
    AsksForItsCode(FoundMachine),
}

impl FoundMachine {
    /// What it goes by, told apart from any other going by that.
    pub fn shown_name(&self) -> String {
        match &self.told_apart {
            Some(told_apart) => format!("{} ({told_apart})", self.name),
            None => self.name.clone(),
        }
    }
}

/// What every Relay's answer comes to, one key one row.
fn groups(relays: &[String], answers: &HashMap<String, RelayMachinesAnswer>) -> Vec<MachineGroup> {
    /// One key as the Relays list it, in the order the Server holds them.
    struct Sighting<'a> {
        relay: &'a str,
        machine: &'a RelayMachine,
    }
    let mut order: Vec<&str> = Vec::new();
    let mut sightings: HashMap<&str, Vec<Sighting<'_>>> = HashMap::new();
    for relay in relays {
        let Some(RelayMachinesAnswer::Listed { machines, .. }) = answers.get(relay) else {
            continue;
        };
        for machine in machines {
            let seen = sightings.entry(machine.fingerprint.as_str()).or_default();
            if seen.is_empty() {
                order.push(machine.fingerprint.as_str());
            }
            seen.push(Sighting { relay, machine });
        }
    }
    let mut placed: HashMap<&str, Vec<FoundMachine>> = HashMap::new();
    for fingerprint in order {
        let seen = &sightings[fingerprint];
        let at = seen
            .iter()
            .find(|sighting| sighting.machine.waiting)
            .unwrap_or(&seen[0]);
        let remote = seen
            .iter()
            .find_map(|sighting| sighting.machine.remote.clone());
        let name = remote
            .clone()
            .unwrap_or_else(|| at.machine.hostname.clone());
        let mut also_named: Vec<String> = Vec::new();
        for sighting in seen {
            let hostname = &sighting.machine.hostname;
            if *hostname != name && !also_named.contains(hostname) {
                also_named.push(hostname.clone());
            }
        }
        let waiting_at: Vec<String> = seen
            .iter()
            .filter(|sighting| sighting.machine.waiting)
            .map(|sighting| sighting.relay.to_owned())
            .collect();
        placed.entry(at.relay).or_default().push(FoundMachine {
            fingerprint: fingerprint.to_owned(),
            name,
            told_apart: None,
            state: match remote {
                Some(remote) => MachineState::RemoteAlready(remote),
                None if waiting_at.is_empty() => MachineState::NotServing,
                None => MachineState::Serving,
            },
            also_at: seen
                .iter()
                .filter(|sighting| !sighting.machine.waiting)
                .map(|sighting| sighting.relay.to_owned())
                .collect(),
            waiting_at,
            also_named,
        });
    }
    let mut groups: Vec<MachineGroup> = relays
        .iter()
        .map(|relay| {
            let mut machines = placed.remove(relay.as_str()).unwrap_or_default();
            machines.sort_by_cached_key(|machine| {
                (
                    machine.state.rank(),
                    folded(&machine.name),
                    machine.fingerprint.clone(),
                )
            });
            let (state, cut_short) = match answers.get(relay) {
                None => (GroupState::Asking, false),
                Some(RelayMachinesAnswer::Listed {
                    machines: listed,
                    cut_short,
                }) => (
                    GroupState::Listed {
                        elsewhere: listed.len() - machines.len(),
                    },
                    *cut_short,
                ),
                Some(RelayMachinesAnswer::NotListed) => (GroupState::NotListed, false),
                Some(RelayMachinesAnswer::LoginNeeded) => (GroupState::LoginNeeded, false),
                Some(RelayMachinesAnswer::Unreachable { message }) => {
                    (GroupState::Unreachable(message.clone()), false)
                }
            };
            MachineGroup {
                address: relay.clone(),
                state,
                machines,
                cut_short,
            }
        })
        .collect();
    tell_apart(&mut groups);
    groups
}

/// Gives each machine going by a name another also goes by, however it is
/// cased or composed, as many of the first characters of its fingerprint as
/// tell it from those others, as a Peer's name does.
fn tell_apart(groups: &mut [MachineGroup]) {
    let mut named: HashMap<String, Vec<String>> = HashMap::new();
    for machine in groups.iter().flat_map(|group| &group.machines) {
        named
            .entry(folded(&machine.name))
            .or_default()
            .push(machine.fingerprint.clone());
    }
    for machine in groups.iter_mut().flat_map(|group| &mut group.machines) {
        let fingerprints = &named[&folded(&machine.name)];
        if fingerprints.len() < 2 {
            continue;
        }
        let shown = fingerprint_prefixes(&machine.fingerprint)
            .find(|shown| {
                fingerprints
                    .iter()
                    .filter(|other| other.starts_with(shown))
                    .count()
                    == 1
            })
            .unwrap_or(&machine.fingerprint);
        machine.told_apart = Some(shown.to_owned());
    }
}

/// Keep only the login identity, never the browser instructions or user code.
#[derive(Clone, Debug)]
pub struct LoginSnapshot {
    instance: uuid::Uuid,
    revision: u64,
    accounts: Vec<(String, Option<shaman_protocol::RelayAccount>, bool)>,
}
impl From<&shaman_protocol::RelayListing> for LoginSnapshot {
    fn from(list: &shaman_protocol::RelayListing) -> Self {
        Self {
            instance: list.instance,
            revision: list.revision,
            accounts: list
                .relays
                .iter()
                .map(|r| {
                    (
                        r.address.clone(),
                        r.account.clone(),
                        r.state == shaman_protocol::RelayState::LoginNeeded,
                    )
                })
                .collect(),
        }
    }
}
#[derive(Clone, Debug)]
pub enum Answer {
    Offline,
    Listing(LoginSnapshot),
    Report(RelayMachines),
}

impl FoundMachines {
    pub fn receive(&mut self, request: ConnectRequest, answer: Answer) {
        if self.asked != Some(request) {
            return;
        }
        match answer {
            Answer::Offline if self.relays_awaited => {
                self.relays_known(request, vec![]);
                self.offline = true;
            }
            Answer::Listing(list) if self.relays_awaited => {
                if self.listing.as_ref().is_some_and(|old| {
                    old.instance != list.instance
                        || old.revision > list.revision && old.accounts != list.accounts
                }) {
                    self.invalidate();
                    return;
                }
                self.observe_snapshot(&list);
                self.relays_known(
                    request,
                    list.accounts
                        .iter()
                        .map(|(address, ..)| address.clone())
                        .collect(),
                );
                for (address, _, needed) in list.accounts {
                    if needed {
                        self.answered(
                            request,
                            RelayMachines {
                                address,
                                answer: RelayMachinesAnswer::LoginNeeded,
                            },
                        );
                    }
                }
            }
            Answer::Offline | Answer::Listing(_) => {}
            Answer::Report(report) => self.answered(request, report),
        }
    }
    pub fn observe(&mut self, list: &shaman_protocol::RelayListing) {
        if self.asked.is_some() {
            self.observe_snapshot(&list.into());
        }
    }
    fn observe_snapshot(&mut self, list: &LoginSnapshot) {
        if let Some(old) = &self.listing {
            if old.instance == list.instance && old.revision > list.revision {
                return;
            }
            if old.instance != list.instance || old.accounts != list.accounts {
                if !self.relays_awaited || old.instance != list.instance {
                    self.invalidate();
                } else {
                    self.answers.clear();
                }
            }
        }
        self.listing = Some(list.clone());
    }
    pub(crate) fn invalidate(&mut self) {
        if self.asked.is_none() {
            return;
        }
        self.answers.clear();
        self.awaited.clear();
        self.groups.clear();
        self.relays.clear();
        self.relays_awaited = false;
        self.listing = None;
        self.note = None;
        self.offline = true;
    }
    pub fn can_refresh(&self) -> bool {
        !self.is_looking() && (self.any_relays() || self.offline || self.missing().is_some())
    }
    pub fn status(&self) -> Option<&'static str> {
        if self.offline {
            Some("Search unavailable · Refresh")
        } else if self.is_looking() {
            Some(if self.relays.iter().any(|r| self.refreshing(r)) {
                "Refreshing…"
            } else {
                "Looking for machines…"
            })
        } else if !self.any_relays() {
            Some("Paste an invite or add a relay to find machines.")
        } else {
            None
        }
    }
}
impl crate::client::ClientModel {
    pub fn start_discovery(&mut self, refresh: bool) -> ConnectRequest {
        self.discovery_serial += 1;
        let request = ConnectRequest(self.discovery_serial);
        if refresh {
            self.discovery.look_again(request)
        } else {
            self.discovery.begin(request)
        }
        request
    }
}
impl FoundMachine {
    pub fn access(&self, saved: &[crate::access::MachineAccess<'_>]) -> String {
        let mut labels = vec![];
        if let Some(saved) = saved.iter().find(|s| s.fingerprint == self.fingerprint) {
            if !saved.remotes.is_empty() {
                labels.push(format!(
                    "Already a remote · Outbound · {}",
                    saved.outbound()
                ));
            }
            if saved.peer.is_some() {
                labels.push(format!("Inbound · {}", saved.inbound()));
            }
        }
        if labels.is_empty() && matches!(self.state, MachineState::RemoteAlready(_)) {
            labels.push("Already a remote".into());
        }
        if labels.is_empty() {
            String::new()
        } else {
            format!("Possible match · {}", labels.join(" · "))
        }
    }
}

pub fn waiting_label(waiting: bool) -> &'static str {
    if waiting {
        "Waiting for connections"
    } else {
        "Not waiting for connections"
    }
}
impl MachineGroup {
    pub fn status(&self) -> &'static str {
        match self.state {
            GroupState::Asking => "Looking for machines…",
            GroupState::Listed { .. } if self.cut_short => "Some devices aren’t shown",
            GroupState::Listed { elsewhere: 0 } if self.machines.is_empty() => {
                "No other devices found"
            }
            GroupState::Listed { .. } => "Unverified",
            GroupState::NotListed => "This relay doesn’t support discovery · Paste an invite",
            GroupState::LoginNeeded => "Log in to search this relay",
            GroupState::Unreachable(_) => "Couldn’t search this relay · Retry with Refresh",
        }
    }
}
impl FoundMachine {
    pub fn details(&self) -> String {
        let mut lines = vec![format!("Unverified · Fingerprint {}", self.fingerprint)];
        for (waiting, relays) in [(true, &self.waiting_at), (false, &self.also_at)] {
            for relay in relays {
                lines.push(format!("{} · {relay}", waiting_label(waiting)));
            }
        }
        if !self.also_named.is_empty() {
            lines.push(format!("Also named {}", self.also_named.join(", ")));
        }
        let instruction = if self.waiting_at.is_empty() {
            "This device isn’t waiting for connections through these relays. It may be offline or only connect to other machines."
        } else {
            "On the other machine, create an invite and paste it here."
        };
        lines.push(instruction.into());
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = "https://one.example";
    const TWO: &str = "https://two.example";

    #[test]
    fn account_changes_discard_pending_and_completed_reports() {
        let mut found = FoundMachines::default();
        let snapshot = |revision, user: &str| LoginSnapshot {
            instance: uuid::Uuid::nil(),
            revision,
            accounts: vec![
                (
                    ONE.into(),
                    Some(shaman_protocol::RelayAccount {
                        provider: "git".into(),
                        username: user.into(),
                    }),
                    false,
                ),
                (TWO.into(), None, true),
            ],
        };
        found.begin(asking(1));
        found.receive(asking(1), Answer::Listing(snapshot(1, "a")));
        assert_eq!(found.groups()[1].state, GroupState::LoginNeeded);
        found.receive(
            asking(1),
            Answer::Report(listed(ONE, vec![machine("pin", "desk", true)])),
        );
        found.walk(true);
        found.look_again(asking(2));
        assert_eq!(found.choose(), MachineChoice::Told);
        found.observe_snapshot(&snapshot(2, "b"));
        found.receive(asking(2), Answer::Listing(snapshot(1, "a")));
        found.receive(
            asking(2),
            Answer::Report(listed(ONE, vec![machine("pin", "desk", true)])),
        );
        assert_eq!(found.missing(), Some("pin"));
        assert!(found.can_refresh());
    }
    fn asking(number: u64) -> ConnectRequest {
        ConnectRequest(number)
    }

    fn machine(fingerprint: &str, hostname: &str, waiting: bool) -> RelayMachine {
        RelayMachine {
            fingerprint: fingerprint.to_owned(),
            hostname: hostname.to_owned(),
            waiting,
            remote: None,
        }
    }

    fn listed(address: &str, machines: Vec<RelayMachine>) -> RelayMachines {
        RelayMachines {
            address: address.to_owned(),
            answer: RelayMachinesAnswer::Listed {
                machines,
                cut_short: false,
            },
        }
    }

    fn found(relays: &[&str]) -> FoundMachines {
        let mut found = FoundMachines::default();
        found.begin(asking(1));
        found.relays_known(
            asking(1),
            relays.iter().map(|relay| (*relay).to_owned()).collect(),
        );
        found
    }

    fn rows(found: &FoundMachines) -> Vec<(String, MachineState)> {
        found
            .machines()
            .map(|machine| (machine.shown_name(), machine.state.clone()))
            .collect()
    }

    fn fingerprints(found: &FoundMachines, group: usize) -> Vec<&str> {
        found.groups()[group]
            .machines
            .iter()
            .map(|machine| machine.fingerprint.as_str())
            .collect()
    }

    #[test]
    fn each_machine_says_how_it_stands_what_can_be_chosen_coming_first() {
        let mut found = found(&[ONE]);
        let mut paired = machine("bbbb0000", "build-host", true);
        paired.remote = Some("build-box".to_owned());
        found.answered(
            asking(1),
            listed(
                ONE,
                vec![
                    machine("cccc0000", "old-laptop", false),
                    paired,
                    machine("aaaa0000", "workstation", true),
                ],
            ),
        );
        assert_eq!(
            rows(&found),
            [
                ("workstation".to_owned(), MachineState::Serving),
                (
                    "build-box".to_owned(),
                    MachineState::RemoteAlready("build-box".to_owned())
                ),
                ("old-laptop".to_owned(), MachineState::NotServing),
            ]
        );
        assert_eq!(found.selected().map(|machine| machine.name.as_str()), None);
    }

    #[test]
    fn a_key_two_relays_list_is_one_row_serving_where_it_waits_at_either() {
        let mut found = found(&[ONE, TWO]);
        found.answered(
            asking(1),
            listed(ONE, vec![machine("aaaa0000", "named-at-one", false)]),
        );
        assert_eq!(fingerprints(&found, 0), ["aaaa0000"]);
        assert_eq!(rows(&found)[0].1, MachineState::NotServing);

        found.answered(
            asking(1),
            listed(TWO, vec![machine("aaaa0000", "named-at-two", true)]),
        );
        assert_eq!(
            fingerprints(&found, 0),
            Vec::<&str>::new(),
            "it sits where it can be reached"
        );
        assert_eq!(fingerprints(&found, 1), ["aaaa0000"]);
        let row = &found.groups()[1].machines[0];
        assert_eq!(row.state, MachineState::Serving);
        assert_eq!(row.name, "named-at-two");
        assert_eq!(row.waiting_at, [TWO]);
        assert_eq!(row.also_at, [ONE]);
        assert_eq!(row.also_named, ["named-at-one"]);
        assert_eq!(found.groups()[0].state, GroupState::Listed { elsewhere: 1 });
    }

    #[test]
    fn a_key_waiting_at_both_relays_sits_with_the_first_and_either_may_reach_it() {
        let mut found = found(&[ONE, TWO]);
        found.answered(
            asking(1),
            listed(TWO, vec![machine("aaaa0000", "box", true)]),
        );
        found.answered(
            asking(1),
            listed(ONE, vec![machine("aaaa0000", "box", true)]),
        );
        assert_eq!(fingerprints(&found, 0), ["aaaa0000"]);
        let row = &found.groups()[0].machines[0];
        assert_eq!(
            row.waiting_at,
            [ONE, TWO],
            "in the order the server holds them"
        );
        assert_eq!(row.also_named, Vec::<String>::new());
    }

    #[test]
    fn a_remote_paired_by_a_key_either_relay_lists_is_a_remote_whatever_else_it_is() {
        let mut found = found(&[ONE, TWO]);
        let mut known = machine("aaaa0000", "hostname", false);
        known.remote = Some("the-remote".to_owned());
        found.answered(asking(1), listed(ONE, vec![known]));
        found.answered(
            asking(1),
            listed(TWO, vec![machine("aaaa0000", "hostname", true)]),
        );
        assert_eq!(
            rows(&found),
            [(
                "the-remote".to_owned(),
                MachineState::RemoteAlready("the-remote".to_owned())
            )]
        );
    }

    #[test]
    fn rows_going_by_one_name_show_the_first_characters_of_each_fingerprint() {
        let mut found = found(&[ONE, TWO]);
        found.answered(
            asking(1),
            listed(
                ONE,
                vec![
                    machine("aaaa00001111", "laptop", true),
                    machine("bbbb00001111", "LAPTOP", true),
                    machine("cccc00001111", "desktop", true),
                ],
            ),
        );
        found.answered(
            asking(1),
            listed(TWO, vec![machine("dddd00001111", "Lapto\u{70}", false)]),
        );
        let names: Vec<String> = rows(&found).into_iter().map(|(name, _)| name).collect();
        assert_eq!(
            names,
            [
                "desktop",
                "laptop (aaaa0000)",
                "LAPTOP (bbbb0000)",
                "Laptop (dddd0000)"
            ],
            "the rows of every group tell apart, and a name no other goes by says nothing more"
        );
    }

    #[test]
    fn fingerprints_a_relay_chose_to_share_a_beginning_are_told_apart_further() {
        let mut found = found(&[ONE]);
        found.answered(
            asking(1),
            listed(
                ONE,
                vec![
                    machine("abcdef012345aaaa", "box", true),
                    machine("abcdef012345bbbb", "box", true),
                ],
            ),
        );
        let names: Vec<String> = rows(&found).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["box (abcdef012345aaaa)", "box (abcdef012345bbbb)"]);
    }

    /// Row Focus stands on a machine, not a place: an answer landing above it
    /// leaves it there, and nothing landing moves it from where the reader put
    /// it.
    #[test]
    fn no_answer_landing_moves_focus_from_where_the_reader_put_it() {
        let mut found = found(&[ONE, TWO]);
        found.answered(
            asking(1),
            listed(
                TWO,
                vec![
                    machine("aaaa0000", "a-box", true),
                    machine("bbbb0000", "b-box", true),
                ],
            ),
        );
        found.walk(true);
        found.walk(true);
        assert_eq!(found.selected_fingerprint(), Some("bbbb0000"));

        found.answered(
            asking(1),
            listed(ONE, vec![machine("0000aaaa", "above", true)]),
        );
        assert_eq!(found.selected_fingerprint(), Some("bbbb0000"));
    }

    #[test]
    fn only_the_same_pin_restores_selection() {
        let mut found = found(&[ONE]);
        for (n, pin) in [(1, "a"), (2, "b"), (3, "a")] {
            if n > 1 {
                found.look_again(asking(n));
                found.relays_known(asking(n), vec![ONE.into()]);
            }
            found.answered(asking(n), listed(ONE, vec![machine(pin, "desk", true)]));
            if n == 1 {
                assert_eq!(found.selected(), None);
                found.walk(true);
            }
            assert_eq!(found.missing(), (n == 2).then_some("a"));
            assert_eq!(found.selected_fingerprint(), Some("a"));
        }
    }

    #[test]
    fn focus_walks_the_machines_and_the_invite_field_in_one_round() {
        let mut found = found(&[ONE]);
        found.answered(
            asking(1),
            listed(
                ONE,
                vec![
                    machine("aaaa0000", "a-box", true),
                    machine("bbbb0000", "b-box", true),
                ],
            ),
        );
        found.walk(true);
        assert_eq!(found.selected_fingerprint(), Some("aaaa0000"));
        found.walk(true);
        assert_eq!(found.selected_fingerprint(), Some("bbbb0000"));
        found.walk(true);
        assert_eq!(found.selected_fingerprint(), None);
        found.walk(true);
        assert_eq!(found.selected_fingerprint(), Some("aaaa0000"));
        found.walk(false);
        assert_eq!(found.selected_fingerprint(), None);
        found.walk(false);
        assert_eq!(found.selected_fingerprint(), Some("bbbb0000"));
        found.focus_next();
        assert_eq!(found.selected_fingerprint(), None);
        found.focus_next();
        assert_eq!(found.selected_fingerprint(), Some("aaaa0000"));
    }

    #[test]
    fn an_answer_to_another_asking_lands_nowhere() {
        let mut found = found(&[ONE]);
        found.answered(
            asking(2),
            listed(ONE, vec![machine("aaaa0000", "late", true)]),
        );
        assert!(!found.any(), "from another asking");
        found.answered(
            asking(1),
            listed(TWO, vec![machine("aaaa0000", "stray", true)]),
        );
        assert!(!found.any(), "from a relay this asking did not ask");

        found.answered(
            asking(1),
            listed(ONE, vec![machine("aaaa0000", "box", true)]),
        );
        found.answered(
            asking(1),
            listed(ONE, vec![machine("bbbb0000", "second", true)]),
        );
        assert_eq!(
            fingerprints(&found, 0),
            ["aaaa0000"],
            "a relay answers an asking once"
        );

        found.end();
        found.answered(
            asking(1),
            listed(ONE, vec![machine("aaaa0000", "closed", true)]),
        );
        assert!(!found.any(), "once closed, nothing lands");
    }

    #[test]
    fn looking_again_keeps_what_was_found_and_focus_until_each_relay_answers() {
        let mut found = found(&[ONE]);
        found.answered(
            asking(1),
            listed(
                ONE,
                vec![
                    machine("aaaa0000", "a-box", true),
                    machine("bbbb0000", "b-box", true),
                ],
            ),
        );
        found.walk(true);
        found.walk(true);
        found.look_again(asking(2));
        found.relays_known(asking(2), vec![ONE.to_owned()]);
        assert_eq!(fingerprints(&found, 0), ["aaaa0000", "bbbb0000"]);
        assert_eq!(found.selected_fingerprint(), Some("bbbb0000"));

        found.answered(
            asking(1),
            listed(ONE, vec![machine("cccc0000", "late", true)]),
        );
        assert_eq!(fingerprints(&found, 0), ["aaaa0000", "bbbb0000"]);

        found.answered(
            asking(2),
            listed(ONE, vec![machine("aaaa0000", "a-box", true)]),
        );
        assert_eq!(fingerprints(&found, 0), ["aaaa0000"]);
        assert_eq!(
            found.selected_fingerprint(),
            Some("bbbb0000"),
            "a missing selection stays pinned"
        );
    }

    #[test]
    fn choosing_a_machine_says_what_to_do_there_and_nothing_more() {
        let mut found = found(&[ONE]);
        let mut paired = machine("bbbb0000", "host", false);
        paired.remote = Some("build-box".to_owned());
        found.answered(
            asking(1),
            listed(
                ONE,
                vec![
                    machine("aaaa0000", "workstation", true),
                    paired,
                    machine("cccc0000", "old-laptop", false),
                ],
            ),
        );
        found.walk(true);
        assert!(matches!(
            found.choose(),
            MachineChoice::AsksForItsCode(machine) if machine.name == "workstation"
        ));
        assert_eq!(found.note(), None, "it says nothing of itself");
        found.walk(true);
        assert_eq!(found.choose(), MachineChoice::Told);
        assert!(found.note().unwrap().contains("Possible match"));
        found.walk(true);
        assert_eq!(found.choose(), MachineChoice::Told);
        let note = found.note().unwrap();
        assert!(note.contains("isn’t waiting"));
        found.focus_invite();
        assert_eq!(
            found.choose(),
            MachineChoice::Nothing,
            "no machine stands to be chosen"
        );
    }

    #[test]
    fn every_relay_says_how_it_stands_and_one_failing_stops_none_of_the_others() {
        let mut found = found(&[ONE, TWO]);
        assert_eq!(found.groups()[0].state, GroupState::Asking);
        found.answered(
            asking(1),
            RelayMachines {
                address: ONE.to_owned(),
                answer: RelayMachinesAnswer::Unreachable {
                    message: "did not answer".to_owned(),
                },
            },
        );
        assert_eq!(found.groups()[1].state, GroupState::Asking);
        found.answered(
            asking(1),
            listed(TWO, vec![machine("aaaa0000", "box", true)]),
        );
        assert_eq!(
            found.groups()[0].state,
            GroupState::Unreachable("did not answer".to_owned())
        );
        assert_eq!(fingerprints(&found, 1), ["aaaa0000"]);
    }
}
