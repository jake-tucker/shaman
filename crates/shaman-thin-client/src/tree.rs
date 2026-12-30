//! The tree of Sessions an open Session belongs to: read over its Remote's
//! Pairing in one stream for as long as any Session of that tree is open on
//! this phone, and offered as a sheet that does the work of the TUI's
//! Subagents Section and its Subagent Picker both.
//!
//! An open Session holds the tree it belongs to by a lease. Opening one of a
//! tree already read joins that tree's stream; one the core holds no tree for
//! asks for its own, and where that turns out to be a tree already read, the
//! two are made one, so a tree is never read twice. The last lease let go
//! ends the stream.
//!
//! From what the tree says, and what each open Session of it has read of its
//! own, the core makes the sheet — its entries in the Subagents Section's
//! order, the open Session highlighted, a working Subagent offering its stop
//! wherever it can be stopped alone — and what the open Session's frame takes
//! from it: the button the sheet is opened by, the Subagent's name and Model
//! its header names, and whether its own bar offers Stop.
//!
//! Every tree is headed "Subagents", a Sidekick's included, and stands the
//! Subagents beneath its top-level Session. The tree names a Subagent on
//! another Server as the Server heading it does, and its entries are keyed by
//! those names; the key of that other Server, which the tree carries beside
//! its name, says which of this phone's own Pairings opens it, where the
//! phone holds one (ADR-0095). A Subagent opened there from inside the tree
//! holds the tree it was opened from, so its sheet stays the whole tree and
//! not the part its own Server holds.
//!
//! An entry names where it works wherever that differs from where its
//! spawner works: its Workspace, and the Server it lives on wherever that is
//! not the one heading the tree, however few Remotes the phone holds.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use shaman_client::{SessionCommands, SubagentTreeEvent};
use shaman_client_model::{
    remote_access::RemoteAccess,
    subagent_place::any_workspace_name,
    subagent_tree::{differs_from_parent, spans_locations},
};
use shaman_protocol::{
    Activity, ActivityStatus, ProviderId, SessionId, SessionSnapshot, SessionTimestamp,
    SubagentTreeEntry, SubagentTreeSnapshot, Waiting, WorkspacePaths,
};
use tokio::{runtime::Handle, sync::watch, task::JoinHandle};

use crate::{
    behind::Behind,
    conversation::{Tone, humanized_duration},
    intervention,
    notices::Notices,
    providers::{Named as ProviderNamed, Providers, UNCATALOGUED},
};

/// The button an open Session's navigation bar offers its tree by, where the
/// tree has Subagents.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TreeButton {
    /// How many of the tree's Subagents work now, where any do: the count the
    /// button wears.
    pub working: Option<String>,
    /// What the button says to a reader who cannot see it.
    pub label: String,
    /// What the tree is titled, read or not, which is what the chooser
    /// beneath an Aside names it by.
    pub title: String,
}

/// The tree an open Session belongs to, as its sheet shows it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SubagentTree {
    pub title: String,
    /// How many Subagents stand in it, and how many of them work.
    pub count: Option<String>,
    /// Said where the tree is not yet in hand.
    pub loading: Option<String>,
    /// Said where the tree cannot be read, and why.
    pub failed: Option<String>,
    /// Its entries: the top-level Session first, then every Subagent beneath
    /// the one that spawned it, in the Subagents Section's order.
    pub rows: Vec<TreeRow>,
}

/// One entry of a tree's sheet.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TreeRow {
    /// What the entry stands under, however the tree moves.
    pub id: String,
    /// The Session choosing it opens, which Swift hands back unread; none
    /// where it opens nothing.
    pub session: Option<String>,
    /// How far beneath the top-level Session it stands.
    pub depth: u32,
    /// Its Session's Marker: the Tone it works or settled in, or none where
    /// there is nothing current to say of its work.
    pub marker: Option<Tone>,
    pub title: String,
    /// Where it works, between its title and its line, where that differs
    /// from where the Session that spawned it works; on the top-level
    /// Session's entry, where any Subagent of the tree works elsewhere.
    pub place: Option<Place>,
    /// Beneath the title: its name and Model, and its outcome where the
    /// Marker alone would not tell it.
    pub line: Option<String>,
    /// The glyph leading `line`, where it names a Provider that has one, as
    /// the catalog of the Server it lives on says: none leaves the line
    /// text alone.
    pub provider_glyph: Option<String>,
    /// Why choosing it opens nothing, where it lives on a Server this phone
    /// cannot open it on.
    pub note: Option<String>,
    /// Whether nothing of its work is current, its Server not answering for
    /// it, so the entry is drawn dimmed.
    pub dimmed: bool,
    /// At the right, where it is not counting: how long it worked, that it is
    /// monitoring, or that it needs the reader.
    pub trailing: Option<String>,
    /// Whether what stands at the right is that it needs the reader.
    pub needs_you: bool,
    /// While it works, the instant its time counts up from, as its Server
    /// gave it.
    pub since: Option<SystemTime>,
    /// Whether it is the open Session's, which the sheet highlights.
    pub open: bool,
    /// The swipe that stops it and whatever it delegated, where it works and
    /// can be stopped alone.
    pub stop: Option<String>,
}

/// Where an entry of a tree works: the Server it lives on, where that is not
/// the one heading the tree, and its Workspace, each led by its own glyph.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Place {
    /// The Server it lives on, by the name the phone knows it by, or by the
    /// heading Server's where the phone holds no Pairing with it.
    pub remote: Option<String>,
    /// The glyph the Server is led by, resolved, where `remote` names one.
    pub remote_glyph: Option<String>,
    /// Its Workspace's name, where its Server has said where it works.
    pub workspace: Option<String>,
    /// The glyph its Workspace is led by, resolved: its Icon, or a folder.
    pub workspace_glyph: Option<String>,
    /// What stands between the Server and the Workspace, where both are
    /// named.
    pub separator: Option<String>,
    /// The place on one line, as a reader who cannot see it hears it.
    pub words: String,
}

/// What stands between the parts of a place.
const SEPARATOR: &str = "·";

/// What an open Subagent's frame names it by, where the tree heading it
/// says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubagentName {
    /// The reference it opens by.
    pub opens: String,
    pub name: String,
}

/// What an open Session's frame takes from the tree it belongs to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InTree {
    /// The button the sheet is opened by, where the tree has Subagents.
    pub button: Option<TreeButton>,
    /// Whether the tree has the open Session as a Subagent's.
    pub subagent: bool,
    /// The Subagent's name and Model, as its header names them.
    pub named: Option<String>,
    /// What the Subagent was asked to do, which titles its Session until the
    /// Session has been read.
    pub title: Option<String>,
    /// Whether the open Session, a Subagent's, can be stopped alone.
    pub stoppable: bool,
    /// Where the open Subagent works.
    pub place: Option<Place>,
    /// Whether that differs from where the Session that spawned it works.
    pub place_differs: bool,
    /// The Peer whose Subagent the open Session is, by the name this Server
    /// knows it by, where it is opened apart from that Peer's tree.
    pub from: Option<String>,
    /// Whether the open Session lives on another Server than the one heading
    /// the tree it shows: it was opened from inside that tree.
    pub within: bool,
    /// The name of each Subagent in the tree this phone opens, which a bar
    /// names one by where its Intervention waits.
    pub names: Vec<SubagentName>,
}

/// What reading a tree has found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reading {
    /// Nothing yet.
    Loading,
    Read(Box<SubagentTreeSnapshot>),
    /// It cannot be read, as its Server or Remote says.
    Failed(String),
    /// Its Remote and the phone cannot work together until the side named is
    /// updated.
    Apart(Behind),
    /// Its top-level Session was deleted, and every Session in it.
    Gone,
}

/// What an open Session has read of its own that the tree does not say:
/// which Provider its Agent runs on, which of the Subagents it spawned
/// Shaman spawned through the Broker, and what waits on the reader in it and
/// in each Subagent beneath it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Known {
    pub provider: Option<ProviderId>,
    pub brokered: Vec<SessionId>,
    pub owed: Vec<(SessionId, Waiting)>,
}

impl Known {
    /// What `snapshot` says of its Session.
    pub fn of(snapshot: &SessionSnapshot) -> Self {
        let provider = provider(snapshot);
        let mut brokered = snapshot
            .activities
            .iter()
            .filter_map(|activity| match activity {
                Activity::Subagent {
                    session_id,
                    brokered: true,
                    ..
                } => Some(*session_id),
                _ => None,
            })
            .collect::<Vec<_>>();
        brokered.sort_by_key(ToString::to_string);
        brokered.dedup();
        let own = intervention::own(snapshot);
        let owed = (!own.is_empty())
            .then_some((snapshot.session.id, own))
            .into_iter()
            .chain(intervention::beneath(snapshot))
            .collect();
        Self {
            provider,
            brokered,
            owed,
        }
    }
}

/// The Provider the Agent of the Session `snapshot` holds runs on: its
/// latest Turn's, the working one's where one works, as a Session's
/// Selection may be an edit still pending; else what its Selection names.
pub(crate) fn provider(snapshot: &SessionSnapshot) -> Option<ProviderId> {
    snapshot
        .turns
        .iter()
        .rev()
        .find_map(|turn| turn.agent.as_ref())
        .map(|agent| agent.selection.provider.clone())
        .or_else(|| {
            snapshot
                .session
                .agent_selection
                .as_ref()
                .map(|selection| selection.provider.clone())
        })
}

/// A tree as each Session holding it sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TreeState {
    pub reading: Reading,
    /// What each open Session of the tree has read of its own.
    pub known: HashMap<SessionId, Known>,
}

impl Default for TreeState {
    fn default() -> Self {
        Self {
            reading: Reading::Loading,
            known: HashMap::new(),
        }
    }
}

/// Said on a working Subagent's entry, which its swipe stops.
const STOP: &str = "Stop";

/// One Remote this phone holds a Pairing with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Paired {
    /// The fingerprint of its key, which its Sessions are referred to by.
    pub fingerprint: String,
    /// The name this phone knows it by.
    pub name: String,
    /// How it spells and names its paths, once its Server has said.
    pub paths: Option<WorkspacePaths>,
    /// Whether it answers this phone: it does not read Unreachable, and the
    /// two still work together.
    pub answers: bool,
    /// What it lets this phone do.
    pub access: RemoteAccess,
    /// What its Model Catalog says of each Provider it hosts, or nothing
    /// before one is in hand.
    pub providers: Providers,
}

/// Every Remote this phone holds a Pairing with: what an entry of a tree,
/// or a row among a Turn's work, on a Server other than the one heading it
/// is opened through.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pairings(pub Vec<Paired>);

/// How a Server names a Session: the Server saying so, by its key — the one
/// heading a tree, or holding a Transcript or a Session's Interventions —
/// and that Server's own name for the Remote the Session lives on, with that
/// Remote's key, or neither, for a Session of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Naming<'a> {
    pub heading: &'a str,
    pub origin: Option<&'a str>,
    pub origin_fingerprint: Option<&'a str>,
    pub session_id: SessionId,
}

impl<'a> Naming<'a> {
    /// The Session the tree headed on `heading` holds as `entry`.
    pub fn entry(heading: &'a str, entry: &'a SubagentTreeEntry) -> Self {
        Self {
            heading,
            origin: entry.origin.as_deref(),
            origin_fingerprint: entry.origin_fingerprint.as_deref(),
            session_id: entry.session_id,
        }
    }

    /// The Subagent a delegation's row `activity`, of a Transcript held on
    /// `heading`, spawned, where it is such a row.
    pub fn spawned_by(heading: &'a str, activity: &'a Activity) -> Option<Self> {
        match activity {
            Activity::Subagent {
                session_id,
                origin,
                origin_fingerprint,
                ..
            } => Some(Self {
                heading,
                origin: origin.as_deref(),
                origin_fingerprint: origin_fingerprint.as_deref(),
                session_id: *session_id,
            }),
            _ => None,
        }
    }

    /// A Session of `heading`'s own.
    pub const fn own(heading: &'a str, session_id: SessionId) -> Self {
        Self {
            heading,
            origin: None,
            origin_fingerprint: None,
            session_id,
        }
    }

    /// The key of the Server the Session lives on, where it is known: the
    /// heading Server's for one of its own.
    fn lives_on(self) -> Option<&'a str> {
        match self.origin {
            None => Some(self.heading),
            Some(_) => self.origin_fingerprint,
        }
    }
}

/// How a Session a Server names is reached from this phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reached {
    /// It opens by `reference`: it lives on that Server, or on another this
    /// phone holds a Pairing with, which `on` names as the phone does.
    Opens {
        reference: String,
        on: Option<String>,
    },
    /// It lives on a Server this phone cannot open it on: `on` names that
    /// Server as the one naming it does, and `why` says why.
    Closed { on: String, why: String },
}

impl Reached {
    /// The reference it opens by, where it opens.
    pub fn opens(self) -> Option<String> {
        match self {
            Self::Opens { reference, .. } => Some(reference),
            Self::Closed { .. } => None,
        }
    }

    /// The name of the Server it lives on, where that is another Server
    /// than the one naming it: the phone's own name for it, or, where the
    /// phone holds none, the naming Server's.
    pub fn on(&self) -> Option<&str> {
        match self {
            Self::Opens { on, .. } => on.as_deref(),
            Self::Closed { on, .. } => Some(on),
        }
    }
}

impl Pairings {
    /// The Remote whose key is `fingerprint`, where this phone holds it.
    pub fn by_key(&self, fingerprint: &str) -> Option<&Paired> {
        self.0
            .iter()
            .find(|paired| paired.fingerprint == fingerprint)
    }

    /// How the Server the Session `named` names lives on spells and names its
    /// paths, where the phone holds it and has heard.
    pub fn paths(&self, named: Naming<'_>) -> Option<&WorkspacePaths> {
        named
            .lives_on()
            .and_then(|key| self.by_key(key))
            .and_then(|paired| paired.paths.as_ref())
    }

    /// What the Model Catalog of the Remote whose key is `fingerprint` says
    /// of each Provider it hosts: nothing where the phone holds no catalog
    /// of it.
    pub fn providers(&self, fingerprint: &str) -> &Providers {
        self.by_key(fingerprint)
            .map_or(&UNCATALOGUED, |paired| &paired.providers)
    }

    /// What the Model Catalog of the Server the Session `named` names lives
    /// on says of each Provider it hosts.
    fn providers_where(&self, named: Naming<'_>) -> &Providers {
        named
            .lives_on()
            .map_or(&UNCATALOGUED, |key| self.providers(key))
    }

    /// Whether an act on the Session `named` names would reach the Server it
    /// lives on and be taken there, as far as this phone knows: not where it
    /// reads Unreachable, where the two no longer work together, or where it
    /// does not let this phone work with its Sessions.
    fn takes_acts(&self, named: Naming<'_>) -> bool {
        named
            .lives_on()
            .and_then(|key| self.by_key(key))
            .is_none_or(|paired| paired.answers && paired.access.operates())
    }

    /// How the Session `named` names is reached. A Session of a Remote's is
    /// matched to this phone's own Pairing by that Remote's key alone: the
    /// name is the naming Server's, and may name another Server here or
    /// none.
    pub fn reach(&self, named: Naming<'_>) -> Reached {
        let Naming {
            heading,
            origin,
            origin_fingerprint,
            session_id,
        } = named;
        let Some(origin) = origin else {
            return Reached::Opens {
                reference: reference(heading, session_id),
                on: None,
            };
        };
        match origin_fingerprint {
            Some(fingerprint) => match self.by_key(fingerprint) {
                Some(paired) => Reached::Opens {
                    reference: reference(&paired.fingerprint, session_id),
                    on: Some(paired.name.clone()),
                },
                None => Reached::Closed {
                    on: origin.to_owned(),
                    why: format!("This phone is not paired with {origin}"),
                },
            },
            // A Server too old to give the key gives no way to tell which
            // Server its name means.
            None => Reached::Closed {
                on: origin.to_owned(),
                why: format!(
                    "Update {} to open this here",
                    self.by_key(heading)
                        .map_or("its server", |paired| paired.name.as_str())
                ),
            },
        }
    }
}

/// Every tree read for the Sessions open on this phone.
#[derive(Clone)]
pub(crate) struct Trees {
    shared: Arc<Shared>,
}

struct Shared {
    runtime: Handle,
    held: Mutex<Held>,
    /// Told of a Remote whose tree sent a change this build does not know.
    notices: Notices,
}

#[derive(Default)]
struct Held {
    next: u64,
    trees: HashMap<u64, Tree>,
    /// Which tree each lease holds.
    leases: HashMap<u64, u64>,
}

struct Tree {
    /// The Remote it is read on, by its key.
    remote: String,
    reading: Reading,
    /// What reads it, until the last lease goes.
    reader: Option<JoinHandle<()>>,
    holders: HashMap<u64, Holder>,
}

struct Holder {
    /// The Session open, whose own reading `known` is.
    session_id: SessionId,
    /// The Session of the tree's own Server the tree is held by: the open
    /// one, or, where that was opened from inside a tree headed on another
    /// Server, the one it was opened from.
    anchor: SessionId,
    known: Known,
    seen: watch::Sender<TreeState>,
}

impl Tree {
    /// Whether the tree read holds the Session `session_id`, of its own
    /// Server, as the tree it belongs to.
    fn holds(&self, session_id: SessionId) -> bool {
        let Reading::Read(tree) = &self.reading else {
            return false;
        };
        belongs(tree, session_id)
    }

    /// Tells every holder what the tree is now.
    fn tell(&self) {
        let state = TreeState {
            reading: self.reading.clone(),
            known: self
                .holders
                .values()
                .map(|holder| (holder.session_id, holder.known.clone()))
                .collect(),
        };
        for holder in self.holders.values() {
            holder.seen.send_if_modified(|seen| {
                let changed = *seen != state;
                if changed {
                    *seen = state.clone();
                }
                changed
            });
        }
    }
}

impl Trees {
    /// The trees read on `runtime`, telling `notices` of a Remote newer
    /// than this build.
    pub fn new(runtime: Handle, notices: Notices) -> Self {
        Self {
            shared: Arc::new(Shared {
                runtime,
                held: Mutex::default(),
                notices,
            }),
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.shared
            .held
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Holds the tree the Session `session_id` on the Remote `remote` names
    /// belongs to, read over `commands`: the one already read where it holds
    /// that Session, and otherwise one read for it now. `behind` says, as
    /// the Remote's reading does, where it and the phone no longer work
    /// together, so that a tree refused for it says so and is read again
    /// once they do.
    pub fn hold(
        &self,
        remote: &str,
        session_id: SessionId,
        commands: &SessionCommands,
        behind: watch::Receiver<Option<Behind>>,
    ) -> Lease {
        self.hold_through(
            remote,
            session_id,
            commands,
            watch::Sender::new(TreeState::default()),
            behind,
        )
    }

    /// Holds for the Session `open`, of another Server, the tree headed on
    /// the Remote `remote` that the Session `anchor` there belongs to, read
    /// over `commands` as [`Self::hold`] reads one: the tree `open` was
    /// opened from inside, which it goes on showing.
    pub fn hold_within(
        &self,
        remote: &str,
        anchor: SessionId,
        commands: &SessionCommands,
        behind: watch::Receiver<Option<Behind>>,
        open: SessionId,
    ) -> Lease {
        self.hold_for(
            remote,
            anchor,
            open,
            commands,
            watch::Sender::new(TreeState::default()),
            behind,
        )
    }

    /// [`Self::hold`], the tree seen through `seen`, which whoever watches
    /// it already holds.
    pub fn hold_through(
        &self,
        remote: &str,
        session_id: SessionId,
        commands: &SessionCommands,
        seen: watch::Sender<TreeState>,
        behind: watch::Receiver<Option<Behind>>,
    ) -> Lease {
        self.hold_for(remote, session_id, session_id, commands, seen, behind)
    }

    /// Holds the tree `anchor` belongs to for the Session `open`.
    fn hold_for(
        &self,
        remote: &str,
        anchor: SessionId,
        open: SessionId,
        commands: &SessionCommands,
        seen: watch::Sender<TreeState>,
        behind: watch::Receiver<Option<Behind>>,
    ) -> Lease {
        let mut held = self.held();
        held.next += 1;
        let lease = held.next;
        let found = held
            .trees
            .iter()
            .find(|(_, tree)| tree.remote == remote && tree.holds(anchor))
            .map(|(id, _)| *id);
        let tree_id = found.unwrap_or_else(|| {
            held.next += 1;
            let tree_id = held.next;
            let reader = self.shared.runtime.spawn(read(
                self.clone(),
                tree_id,
                commands.clone(),
                anchor,
                behind,
            ));
            held.trees.insert(
                tree_id,
                Tree {
                    remote: remote.to_owned(),
                    reading: Reading::Loading,
                    reader: Some(reader),
                    holders: HashMap::new(),
                },
            );
            tree_id
        });
        let watched = seen.subscribe();
        held.leases.insert(lease, tree_id);
        let tree = held.trees.get_mut(&tree_id).expect("just found or made");
        tree.holders.insert(
            lease,
            Holder {
                session_id: open,
                anchor,
                known: Known::default(),
                seen,
            },
        );
        tree.tell();
        Lease {
            trees: self.clone(),
            lease,
            seen: watched,
        }
    }

    /// Notes what the Session leased as `lease` has read of its own.
    fn know(&self, lease: u64, known: Known) {
        let mut held = self.held();
        let Some(tree_id) = held.leases.get(&lease).copied() else {
            return;
        };
        let Some(tree) = held.trees.get_mut(&tree_id) else {
            return;
        };
        let Some(holder) = tree.holders.get_mut(&lease) else {
            return;
        };
        if holder.known != known {
            holder.known = known;
            tree.tell();
        }
    }

    /// Lets go of `lease`; the last of a tree's ends its reading.
    fn release(&self, lease: u64) {
        let mut held = self.held();
        let Some(tree_id) = held.leases.remove(&lease) else {
            return;
        };
        let Some(tree) = held.trees.get_mut(&tree_id) else {
            return;
        };
        tree.holders.remove(&lease);
        if tree.holders.is_empty() {
            if let Some(reader) = tree.reader.take() {
                reader.abort();
            }
            held.trees.remove(&tree_id);
        } else {
            tree.tell();
        }
    }

    /// Takes one event of the tree `tree_id`'s stream, answering whether it
    /// is to be read on: not where it ended, or turned out to be a tree
    /// already read, whose holders it joins.
    fn take(&self, tree_id: u64, event: SubagentTreeEvent) -> bool {
        let mut held = self.held();
        if !held.trees.contains_key(&tree_id) {
            return false;
        }
        let Some(tree) = held.trees.get_mut(&tree_id) else {
            return false;
        };
        let reading = match event {
            SubagentTreeEvent::Snapshot(snapshot) => Reading::Read(Box::new(snapshot)),
            SubagentTreeEvent::Changed(change) => {
                let Reading::Read(snapshot) = &mut tree.reading else {
                    return true;
                };
                snapshot.apply(change);
                tree.tell();
                return true;
            }
            SubagentTreeEvent::Deleted => Reading::Gone,
            SubagentTreeEvent::Failed(message) => Reading::Failed(message),
            // Passed over, as of a newer Server, which is said once.
            SubagentTreeEvent::ChangeSkipped => {
                self.shared.notices.newer(&tree.remote);
                return true;
            }
        };
        let ended = matches!(reading, Reading::Gone | Reading::Failed(_));
        let top_level = match &reading {
            Reading::Read(snapshot) => Some(snapshot.top_level.session_id),
            _ => None,
        };
        tree.reading = reading;
        let remote = tree.remote.clone();
        // A tree another stream reads already is that one: its holders join
        // it, and this stream is read no more.
        let already = top_level.and_then(|top_level| {
            held.trees
                .iter()
                .find(|(id, other)| {
                    **id != tree_id
                        && other.remote == remote
                        && matches!(&other.reading,
                            Reading::Read(other) if other.top_level.session_id == top_level)
                })
                .map(|(id, _)| *id)
        });
        if let Some(already) = already {
            let mut joining = held.trees.remove(&tree_id).expect("taken from it");
            // This task is the reader, and ends as it returns.
            joining.reader = None;
            let holders = std::mem::take(&mut joining.holders);
            for lease in holders.keys() {
                held.leases.insert(*lease, already);
            }
            held.trees
                .get_mut(&already)
                .expect("just found")
                .holders
                .extend(holders);
            absorb_failed(&mut held, already);
            held.trees.get(&already).expect("just found").tell();
            return false;
        }
        if top_level.is_some() {
            absorb_failed(&mut held, tree_id);
        }
        let tree = held.trees.get_mut(&tree_id).expect("taken from it");
        tree.tell();
        if ended {
            tree.reader = None;
        }
        !ended
    }

    /// Has the tree `tree_id`, refused as `behind` is too old for the other,
    /// say so in the phone's words, its reader kept to read it again once
    /// the two work together; answering whether it is still held.
    fn refused_apart(&self, tree_id: u64, behind: Behind) -> bool {
        let mut held = self.held();
        let Some(tree) = held.trees.get_mut(&tree_id) else {
            return false;
        };
        tree.reading = Reading::Apart(behind);
        tree.tell();
        true
    }

    /// How many trees are read now, for a test to see one is read once.
    #[cfg(test)]
    fn read(&self) -> usize {
        self.held().trees.len()
    }
}

/// Whether `tree` is the tree the Session `session_id` of its own Server
/// belongs to: it is the top-level Session, or a Subagent beneath it.
fn belongs(tree: &SubagentTreeSnapshot, session_id: SessionId) -> bool {
    let mut at = session_id;
    // A Subagent cannot be its own ancestor, so a walk longer than the tree
    // is one round a cycle, and ends there.
    for _ in 0..=tree.subagents.len() {
        if at == tree.top_level.session_id {
            return true;
        }
        let Some(entry) = own(tree, at) else {
            return false;
        };
        at = entry.parent_session_id;
    }
    false
}

/// Has the Sessions held by a tree no stream could read join the tree `into`,
/// read now, where it holds them: a failure stands only until another Session
/// of the same tree is opened and its tree read. The tree they leave, if it
/// holds nothing more, goes.
fn absorb_failed(held: &mut Held, into: u64) {
    let Some(read) = held.trees.get(&into) else {
        return;
    };
    let remote = read.remote.clone();
    let failed = held
        .trees
        .iter()
        .filter(|(id, other)| {
            **id != into
                && other.remote == remote
                && matches!(other.reading, Reading::Failed(_) | Reading::Apart(_))
        })
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    for failed in failed {
        let read = &held.trees[&into];
        let joining = held.trees[&failed]
            .holders
            .iter()
            .filter(|(_, holder)| read.holds(holder.anchor))
            .map(|(lease, _)| *lease)
            .collect::<Vec<_>>();
        if joining.is_empty() {
            continue;
        }
        let from = held.trees.get_mut(&failed).expect("just found");
        let moved = joining
            .iter()
            .filter_map(|lease| from.holders.remove_entry(lease))
            .collect::<Vec<_>>();
        if from.holders.is_empty() {
            held.trees.remove(&failed);
        }
        for (lease, _) in &moved {
            held.leases.insert(*lease, into);
        }
        held.trees
            .get_mut(&into)
            .expect("just read")
            .holders
            .extend(moved);
    }
}

/// Reads the tree the Session `session_id` belongs to over `commands`, as the
/// tree `tree_id`, until it ends or is let go. The stream is opened here, on
/// the runtime that reads it. Refused for its Remote and the phone no longer
/// working together, as `behind` says, the tree says so in the phone's words
/// and is read again once they work together again.
async fn read(
    trees: Trees,
    tree_id: u64,
    commands: SessionCommands,
    session_id: SessionId,
    mut behind: watch::Receiver<Option<Behind>>,
) {
    'reading: loop {
        let mut subscription = commands.subscribe_subagent_tree(session_id);
        while let Some(event) = subscription.next().await {
            let apart = *behind.borrow_and_update();
            if let (SubagentTreeEvent::Failed(_), Some(apart)) = (&event, apart) {
                if !trees.refused_apart(tree_id, apart) {
                    return;
                }
                if behind.wait_for(Option::is_none).await.is_err() {
                    return;
                }
                continue 'reading;
            }
            if !trees.take(tree_id, event) {
                return;
            }
        }
        return;
    }
}

/// An open Session's hold on the tree it belongs to, let go as it drops.
pub(crate) struct Lease {
    trees: Trees,
    lease: u64,
    seen: watch::Receiver<TreeState>,
}

impl Lease {
    /// The tree as this Session sees it, now and on every change.
    pub fn seen(&self) -> watch::Receiver<TreeState> {
        self.seen.clone()
    }

    /// Notes what this Session has read of its own.
    pub fn know(&self, known: Known) {
        self.trees.know(self.lease, known);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.trees.release(self.lease);
    }
}

/// A reference to the Session `session_id` on the Remote `remote`.
pub(crate) fn reference(remote: &str, session_id: SessionId) -> String {
    format!("{remote}/{session_id}")
}

/// What every tree is headed, and its button titled.
const SUBAGENTS: &str = "Subagents";

/// Whether `snapshot` shows its Session belongs to a tree with entries
/// beneath its top-level Session: it is a Subagent's, or it has spawned one.
fn has_subagents(snapshot: &SessionSnapshot) -> bool {
    snapshot.session.parent.is_some()
        || snapshot
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::Subagent { .. }))
}

/// What the frame of the Session `open` references takes from the tree
/// headed on the Remote `heading` as `state` says it, and from what the
/// Session itself read, `snapshot`: so the button stands wherever the Session
/// shows it has Subagents, though the tree is not yet read or cannot be, and
/// the sheet it opens says which. The open Session may live on another
/// Server than the one heading the tree, where it was opened from inside it.
pub(crate) fn in_tree(
    state: &TreeState,
    heading: &str,
    open: &str,
    snapshot: Option<&SessionSnapshot>,
    pairings: &Pairings,
) -> InTree {
    let shown = snapshot.is_some_and(has_subagents);
    let uncounted = || TreeButton {
        working: None,
        label: SUBAGENTS.to_owned(),
        title: SUBAGENTS.to_owned(),
    };
    let within = open
        .split_once('/')
        .is_some_and(|(remote, _)| remote != heading);
    let Reading::Read(tree) = &state.reading else {
        return InTree {
            button: shown.then(uncounted),
            within,
            ..InTree::default()
        };
    };
    let below = depth_first(tree);
    let (count, working) = (below.len(), working_count(&below));
    let button = (count > 0).then(|| {
        let subagents = if count == 1 {
            "1 subagent".to_owned()
        } else {
            format!("{count} subagents")
        };
        TreeButton {
            working: (working > 0).then(|| working.to_string()),
            label: if working > 0 {
                format!("{subagents}, {working} working")
            } else {
                subagents
            },
            title: SUBAGENTS.to_owned(),
        }
    });
    let names = tree
        .subagents
        .iter()
        .filter_map(|entry| {
            Some(SubagentName {
                opens: pairings.reach(Naming::entry(heading, entry)).opens()?,
                name: entry.name.clone(),
            })
        })
        .collect();
    let in_tree = InTree {
        button: button.or_else(|| shown.then(uncounted)),
        names,
        within,
        ..InTree::default()
    };
    if let Some(entry) = entry_of(tree, heading, open, pairings) {
        return InTree {
            subagent: true,
            title: Some(entry.title.clone()),
            named: Some(named(&entry.name, entry.model.as_ref())),
            stoppable: stoppable(state, tree, heading, entry, pairings),
            place: entry_place(heading, entry, pairings),
            place_differs: differs_from_parent(tree, entry),
            ..in_tree
        };
    }
    // A Subagent a Peer spawned here, opened apart from its Peer's tree,
    // heads the part of it this Server holds, and says whose it is.
    match &tree.top_level.remote_parent {
        Some(remote_parent) if reference(heading, tree.top_level.session_id) == open => InTree {
            subagent: true,
            named: Some(named(
                remote_parent.subagent_name.as_deref().unwrap_or(SUBAGENT),
                tree.top_level.model.as_ref(),
            )),
            // A peer-owned Subagent is always a brokered one.
            stoppable: pairings.takes_acts(Naming::own(heading, tree.top_level.session_id)),
            from: Some(remote_parent.peer_name.clone()),
            ..in_tree
        },
        _ => in_tree,
    }
}

/// What names a Subagent whose name is not known.
pub(crate) const SUBAGENT: &str = "Subagent";

/// A Subagent's name and Model, as its header and entry name them.
fn named(name: &str, model: Option<&shaman_protocol::ModelId>) -> String {
    std::iter::once(name.to_owned())
        .chain(model.map(ToString::to_string))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The entry of `tree`, headed on `heading`, that opens the Session `open`
/// references: one of the heading Server's own, or one on another Server
/// this phone opens it on.
fn entry_of<'a>(
    tree: &'a SubagentTreeSnapshot,
    heading: &str,
    open: &str,
    pairings: &Pairings,
) -> Option<&'a SubagentTreeEntry> {
    tree.subagents.iter().find(|entry| {
        pairings
            .reach(Naming::entry(heading, entry))
            .opens()
            .as_deref()
            == Some(open)
    })
}

/// The entry of this Server's own Subagent `session_id` in `tree`.
fn own(tree: &SubagentTreeSnapshot, session_id: SessionId) -> Option<&SubagentTreeEntry> {
    tree.subagents
        .iter()
        .find(|entry| entry.origin.is_none() && entry.session_id == session_id)
}

/// Where `entry` of the tree headed on `heading` works: the Server it lives
/// on, wherever that is not the heading one, by this phone's own name for it
/// where it holds one, and its Workspace, named in the spelling of the Server
/// it lives on where the phone has heard it.
fn entry_place(heading: &str, entry: &SubagentTreeEntry, pairings: &Pairings) -> Option<Place> {
    let named = Naming::entry(heading, entry);
    located(
        pairings.reach(named).on(),
        &entry.workspace_path,
        entry.workspace_icon.as_deref(),
        pairings.paths(named),
    )
}

/// Where a Session works, as its entry says it: the Remote `on`, where it
/// lives on another Server than the one heading the tree, then its Workspace
/// at `path`, named as `paths` names it where the phone has heard how the
/// Server it lives on spells its paths, each led by its glyph. A Session
/// whose Server has not said where it works says only which Server.
pub(crate) fn located(
    on: Option<&str>,
    path: &std::path::Path,
    icon: Option<&str>,
    paths: Option<&WorkspacePaths>,
) -> Option<Place> {
    let workspace = (!path.as_os_str().is_empty())
        .then(|| paths.map_or_else(|| any_workspace_name(path), |paths| paths.name(path)));
    (on.is_some() || workspace.is_some()).then(|| Place {
        remote: on.map(str::to_owned),
        remote_glyph: on.map(|_| shaman_icons::MONITOR.to_string()),
        workspace_glyph: workspace.as_ref().map(|_| {
            icon.and_then(shaman_icons::glyph)
                .unwrap_or(shaman_icons::FOLDER)
                .to_string()
        }),
        separator: (on.is_some() && workspace.is_some()).then(|| SEPARATOR.to_owned()),
        words: on
            .map(str::to_owned)
            .into_iter()
            .chain(workspace.clone())
            .collect::<Vec<_>>()
            .join(&format!(" {SEPARATOR} ")),
        workspace,
    })
}

/// Whether the Subagent `entry` of the tree headed on `heading` can be
/// stopped alone from this phone: never while the Server it lives on does not
/// answer this phone, or does not let it work with Sessions; otherwise one
/// Shaman spawned through the Broker always can — a remote brokered Subagent
/// among them — and a native one where the Provider its Agent runs on can stop
/// one of its Subagents alone, as the catalog of the Server it lives on says.
///
/// Neither fact need be on the wire: which Subagents are brokered is also
/// read from the rows of the tree's Sessions open on this phone, and the
/// Provider, where the tree does not say, from the nearest open Session
/// above or at the Subagent, else the top-level Session's. So in a tree whose
/// Providers are mixed the phone may guess: a brokered Subagent on a
/// Provider that cannot stop one alone, whose spawner is not open here,
/// offers no Stop; and one whose Provider the phone takes for its spawner's
/// may offer a Stop its Server refuses, which the banner says in the
/// Server's words while the entry stays as it stands.
fn stoppable(
    state: &TreeState,
    tree: &SubagentTreeSnapshot,
    heading: &str,
    entry: &SubagentTreeEntry,
    pairings: &Pairings,
) -> bool {
    let named = Naming::entry(heading, entry);
    if !pairings.takes_acts(named) {
        return false;
    }
    if entry.brokered
        || state
            .known
            .values()
            .any(|known| known.brokered.contains(&entry.session_id))
    {
        return true;
    }
    let provider = match &entry.origin {
        None => provider_of(state, tree, entry.session_id),
        Some(_) => state
            .known
            .get(&entry.session_id)
            .and_then(|known| known.provider.clone())
            .or_else(|| entry.provider.clone()),
    };
    provider.is_some_and(|provider| {
        pairings
            .providers_where(named)
            .capabilities(&provider)
            .supports_subagent_stop
    })
}

/// The Provider the Agent of the Session `session_id` runs on, as far as the
/// phone knows: what the Session read of its own, where it is open, or what
/// the tree says of it, or else its spawner's, as a native Subagent runs on
/// its spawner's Provider, up to the top-level Session's.
fn provider_of(
    state: &TreeState,
    tree: &SubagentTreeSnapshot,
    session_id: SessionId,
) -> Option<ProviderId> {
    let mut at = session_id;
    // A Subagent cannot be its own ancestor, so a walk longer than the tree
    // is one round a cycle, and ends there.
    for _ in 0..=tree.subagents.len() {
        if let Some(provider) = state
            .known
            .get(&at)
            .and_then(|known| known.provider.clone())
        {
            return Some(provider);
        }
        if at == tree.top_level.session_id {
            return tree.top_level.provider.clone();
        }
        let entry = own(tree, at)?;
        if let Some(provider) = &entry.provider {
            return Some(provider.clone());
        }
        at = entry.parent_session_id;
    }
    None
}

/// How many of the entries `below`, as [`depth_first`] walks them, work now.
fn working_count(below: &[(u32, &SubagentTreeEntry)]) -> usize {
    below.iter().filter(|(_, entry)| entry.is_working()).count()
}

/// How many of the entries `below` are Monitoring now.
fn monitoring_count(below: &[(u32, &SubagentTreeEntry)]) -> usize {
    below
        .iter()
        .filter(|(_, entry)| entry.is_monitoring())
        .count()
}

/// An entry of a tree as its Server knows it: the Remote it lives on, by that
/// Server's name for it, and its identity there.
type Key<'a> = (Option<&'a str>, SessionId);

fn key(entry: &SubagentTreeEntry) -> Key<'_> {
    (entry.origin.as_deref(), entry.session_id)
}

/// The Sessions whose branch holds an entry `going` says is: every such
/// Subagent and each Session above it, each known by its Origin and identity,
/// so one of a Remote's never lends its work to one of this Server's sharing
/// its identity.
fn branches_with(
    tree: &SubagentTreeSnapshot,
    going: fn(&SubagentTreeEntry) -> bool,
) -> HashSet<Key<'_>> {
    let parents = tree
        .subagents
        .iter()
        .map(|entry| {
            (
                (entry.origin.as_deref(), entry.session_id),
                (entry.parent_origin.as_deref(), entry.parent_session_id),
            )
        })
        .collect::<HashMap<_, _>>();
    let mut live = HashSet::new();
    for entry in &tree.subagents {
        if !going(entry) {
            continue;
        }
        // A Session already marked had those above it marked with it, which
        // also ends a walk round a cycle.
        let mut session = (entry.origin.as_deref(), entry.session_id);
        while live.insert(session) {
            let Some(parent) = parents.get(&session) else {
                break;
            };
            session = *parent;
        }
    }
    live
}

/// Every entry beneath the top-level Session of `tree` depth-first, with how
/// deep it stands: each Subagent after the Session that spawned it and its
/// own after it. Among siblings a branch with work going anywhere in it comes
/// first, then one with a Subagent Monitoring, and within each the most
/// recently spawned, so the hierarchy is
/// never broken to bring work forward. An entry hanging beneath no Session
/// of the tree is passed over.
fn depth_first(tree: &SubagentTreeSnapshot) -> Vec<(u32, &SubagentTreeEntry)> {
    let live = branches_with(tree, SubagentTreeEntry::is_working);
    let monitoring = branches_with(tree, SubagentTreeEntry::is_monitoring);
    let mut children: HashMap<Key<'_>, Vec<&SubagentTreeEntry>> = HashMap::new();
    for entry in &tree.subagents {
        children
            .entry((entry.parent_origin.as_deref(), entry.parent_session_id))
            .or_default()
            .push(entry);
    }
    for siblings in children.values_mut() {
        siblings.sort_by_key(|entry| {
            (
                std::cmp::Reverse(live.contains(&key(entry))),
                std::cmp::Reverse(monitoring.contains(&key(entry))),
                std::cmp::Reverse(entry.spawn_order),
            )
        });
    }
    let top = children
        .remove(&(None, tree.top_level.session_id))
        .unwrap_or_default();
    let mut ordered = Vec::with_capacity(tree.subagents.len());
    let mut stack = vec![(1_u32, top.into_iter())];
    while let Some((depth, siblings)) = stack.last_mut() {
        let depth = *depth;
        let Some(entry) = siblings.next() else {
            stack.pop();
            continue;
        };
        ordered.push((depth, entry));
        // Taken once, so a cycle is walked no further.
        if let Some(below) = children.remove(&key(entry)) {
            stack.push((depth + 1, below.into_iter()));
        }
    }
    ordered
}

/// What the entry of a Subagent whose Remote does not answer says in place
/// of its Model and time, which it has nothing current to say of.
const NOT_ANSWERING: &str = "not answering";

/// The tree's sheet, headed on the Remote whose key is `heading`, for the
/// Session `open` references, its entries on other Servers opened through
/// `pairings`.
pub(crate) fn sheet(
    state: &TreeState,
    heading: &str,
    open: &str,
    pairings: &Pairings,
) -> SubagentTree {
    let empty = |loading: Option<&str>, failed: Option<String>| SubagentTree {
        title: SUBAGENTS.to_owned(),
        count: None,
        loading: loading.map(str::to_owned),
        failed,
        rows: Vec::new(),
    };
    let tree = match &state.reading {
        // Not being read, and not to be until its Server allows it: why
        // stands where it would. One read before stands as it was last read.
        Reading::Loading
            if let Some(why) = pairings
                .by_key(heading)
                .and_then(|paired| paired.access.why_unreadable()) =>
        {
            return empty(None, Some(why));
        }
        Reading::Loading => return empty(Some("Loading"), None),
        Reading::Failed(why) => {
            return empty(None, Some(format!("Could not load subagents: {why}")));
        }
        Reading::Apart(behind) => {
            let named = pairings
                .by_key(heading)
                .map_or("the server", |paired| paired.access.named());
            return empty(None, Some(behind.tree_unread(named)));
        }
        Reading::Gone => return empty(None, None),
        Reading::Read(tree) => tree,
    };
    let top = &tree.top_level;
    let top_reference = reference(heading, top.session_id);
    let selection = selection_line(
        pairings.providers(heading),
        top.provider.as_ref(),
        top.model.as_ref(),
        top.status,
    );
    let mut rows = vec![TreeRow {
        id: top_reference.clone(),
        open: top_reference == open,
        session: Some(top_reference),
        depth: 0,
        marker: if top.is_monitoring() {
            Some(Tone::Running)
        } else {
            top.status.map(Tone::from)
        },
        title: top.title.clone(),
        // The top-level Session names where it works where any Subagent of
        // the tree works elsewhere.
        place: spans_locations(tree)
            .then(|| {
                located(
                    None,
                    &top.workspace_path,
                    top.workspace_icon.as_deref(),
                    pairings.paths(Naming::own(heading, top.session_id)),
                )
            })
            .flatten(),
        line: selection.line,
        provider_glyph: selection.glyph,
        ..slot(Slot {
            waits_on: top
                .waits()
                .map(|said| waits_on(state, top.session_id, said)),
            working: top.is_working(),
            worked_ms: top.worked_ms,
            working_since: top.own_working_since,
            monitoring_since: top.monitoring_since,
        })
    }];
    let below = depth_first(tree);
    let count = below.len();
    let running = [
        (working_count(&below), "working"),
        (monitoring_count(&below), "monitoring"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, word)| format!("{count} {word}"))
    .collect::<Vec<_>>();
    rows.extend(
        below
            .into_iter()
            .map(|(depth, entry)| subagent_row(state, tree, heading, open, pairings, depth, entry)),
    );
    SubagentTree {
        title: SUBAGENTS.to_owned(),
        count: Some(if running.is_empty() {
            count.to_string()
        } else {
            format!("{count} · {}", running.join(", "))
        }),
        loading: None,
        failed: None,
        rows,
    }
}

/// What an entry keyed by its Server's names stands under, however the tree
/// moves and whichever of this phone's Pairings opens it: the reference of
/// one of that Server's own, and its identity at the name of a Remote's.
fn entry_id(remote: &str, origin: Option<&str>, session_id: SessionId) -> String {
    match origin {
        None => reference(remote, session_id),
        Some(origin) => format!("{session_id}@{origin}"),
    }
}

/// A Subagent's entry of `tree`, headed on the Remote `heading`, for the
/// Session `open` references.
fn subagent_row(
    state: &TreeState,
    tree: &SubagentTreeSnapshot,
    heading: &str,
    open: &str,
    pairings: &Pairings,
    depth: u32,
    entry: &SubagentTreeEntry,
) -> TreeRow {
    let id = entry_id(heading, entry.origin.as_deref(), entry.session_id);
    // The Session it opens, and why it opens nothing where it does not.
    let (session, note) = match pairings.reach(Naming::entry(heading, entry)) {
        Reached::Opens { reference, .. } => (Some(reference), None),
        Reached::Closed { why, .. } => (None, Some(why)),
    };
    let open = session.as_deref() == Some(open);
    let place = differs_from_parent(tree, entry)
        .then(|| entry_place(heading, entry, pairings))
        .flatten();
    if entry.unanswered {
        // Nothing of its work is current: it names itself, and where it last
        // worked, and opens nothing until its Server answers again.
        return TreeRow {
            id,
            session: None,
            depth,
            marker: None,
            title: entry.title.clone(),
            place,
            line: Some(format!("{} · {NOT_ANSWERING}", entry.name)),
            provider_glyph: None,
            note,
            dimmed: true,
            trailing: None,
            needs_you: false,
            since: None,
            open,
            stop: None,
        };
    }
    let working = entry.is_working();
    let monitoring = entry.is_monitoring();
    TreeRow {
        id,
        depth,
        marker: Some(if monitoring {
            Tone::Running
        } else {
            entry.status.into()
        }),
        title: entry.title.clone(),
        place,
        line: Some(
            std::iter::once(named(&entry.name, entry.model.as_ref()))
                .chain(outcome_word(entry.status).map(str::to_owned))
                .collect::<Vec<_>>()
                .join(" · "),
        ),
        note,
        open,
        stop: ((working || monitoring)
            && session.is_some()
            && stoppable(state, tree, heading, entry, pairings))
        .then(|| STOP.to_owned()),
        session,
        ..slot(Slot {
            waits_on: entry
                .waits()
                .map(|said| waits_on(state, entry.session_id, said)),
            working,
            worked_ms: entry.worked_ms,
            working_since: entry.working_since,
            monitoring_since: entry.monitoring_since,
        })
    }
}

/// The line beneath a Session's Title, and the glyph leading it.
struct SelectionLine {
    line: Option<String>,
    glyph: Option<String>,
}

/// The line beneath a Session's Title: the Provider and Model its Agent
/// Selection names, the Provider as `providers` names it and led by its
/// glyph, and its outcome where the Marker would not tell it.
fn selection_line(
    providers: &Providers,
    provider: Option<&ProviderId>,
    model: Option<&shaman_protocol::ModelId>,
    status: Option<ActivityStatus>,
) -> SelectionLine {
    let (name, glyph) = provider
        .map(|provider| {
            let ProviderNamed { name, glyph } = providers.named(provider);
            (Some(name), glyph)
        })
        .unwrap_or_default();
    let line = Some(
        name.into_iter()
            .chain(model.map(ToString::to_string))
            .chain(status.and_then(outcome_word).map(str::to_owned))
            .collect::<Vec<_>>()
            .join(" · "),
    )
    .filter(|line| !line.is_empty());
    SelectionLine { line, glyph }
}

/// What an entry's right-hand slot is read from.
struct Slot {
    /// What it waits on, where it waits on the reader.
    waits_on: Option<String>,
    working: bool,
    worked_ms: Option<u64>,
    working_since: Option<SessionTimestamp>,
    monitoring_since: Option<SessionTimestamp>,
}

/// What the entry of the Session `session_id` says it waits on, where it
/// waits on the reader: what the Session read of its own, where it is open,
/// or else what a Session open above it read of those beneath it, or else
/// what the tree `said` waits there. A Server that says only that an entry
/// waits says nothing of what, so where neither it nor any Session open says,
/// the entry says the reader is needed, and no more.
fn waits_on(state: &TreeState, session_id: SessionId, said: Waiting) -> String {
    let owed = |known: &Known| {
        known
            .owed
            .iter()
            .find(|(owner, _)| *owner == session_id)
            .map(|(_, owed)| *owed)
    };
    state
        .known
        .get(&session_id)
        .and_then(owed)
        .or_else(|| state.known.values().find_map(owed))
        .unwrap_or(said)
        .words()
        .to_owned()
}

/// An entry's right-hand slot: that it needs the reader; or, while it works,
/// the instant its time counts up from, as long before the work now going
/// as its earlier work took; or that a settled one is Monitoring, and the
/// instant it has been since; or how long it worked.
fn slot(slot: Slot) -> TreeRow {
    let needs_you = slot.waits_on.is_some();
    let (trailing, since) = if let Some(waits_on) = slot.waits_on {
        (Some(waits_on), None)
    } else if slot.working {
        (
            None,
            slot.working_since.map(|since| {
                instant(SessionTimestamp(
                    since.0.saturating_sub(slot.worked_ms.unwrap_or(0)),
                ))
            }),
        )
    } else if let Some(since) = slot.monitoring_since {
        (Some("Monitoring".to_owned()), Some(instant(since)))
    } else {
        (slot.worked_ms.map(humanized_duration), None)
    };
    TreeRow {
        id: String::new(),
        session: None,
        depth: 0,
        marker: None,
        title: String::new(),
        place: None,
        line: None,
        provider_glyph: None,
        note: None,
        dimmed: false,
        trailing,
        needs_you,
        since,
        open: false,
        stop: None,
    }
}

/// The word an entry adds to its Marker where the Marker alone would not
/// tell its outcome apart.
const fn outcome_word(status: ActivityStatus) -> Option<&'static str> {
    match status {
        ActivityStatus::Failed => Some("Failed"),
        ActivityStatus::Interrupted => Some("Stopped"),
        ActivityStatus::Active | ActivityStatus::Completed | ActivityStatus::Unknown => None,
    }
}

fn instant(timestamp: SessionTimestamp) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(timestamp.0)
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::{Paired, Pairings};
    use crate::providers::UNCATALOGUED;

    /// The key of the Server heading a test's tree, which the phone calls
    /// "desk".
    pub const DESK: &str = "desk-key";

    /// The key of a Server the desk is paired with and calls "build", which
    /// the phone holds a Pairing with too, and calls "lab".
    pub const LAB: &str = "lab-key";

    /// The phone's Pairings with the desk and the lab, each answering, no
    /// catalog nor spelling of paths heard from either.
    pub fn desk_and_lab() -> Pairings {
        Pairings(
            [(DESK, "desk"), (LAB, "lab")]
                .into_iter()
                .map(|(fingerprint, name)| Paired {
                    fingerprint: fingerprint.to_owned(),
                    name: name.to_owned(),
                    paths: None,
                    answers: true,
                    access: super::RemoteAccess::new(name, None),
                    providers: UNCATALOGUED.clone(),
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests;
