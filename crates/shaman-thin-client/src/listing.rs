//! The listing: every Remote's Sessions, merged into the one flat list a
//! phone shows when no Session is open, active rows above the settled shelf.
//!
//! Each Remote is read over its Pairing alone: its Session catalog stream
//! says when anything listed moves, and its listing is asked for again, whole,
//! to carry what the change itself does not say, as the Sidebar does. The
//! core merges what every Remote last answered and hands Swift the finished
//! rows, whole on every change: every word but what ticks, each row's glyphs
//! already resolved, and the Standing a Rail's colour is picked by.
//!
//! The listing is narrowed by a scope and searched by Title, both handed in
//! by Swift and neither kept from one run to the next: the core answers with
//! the rows narrowed, filtered and ordered, and with the menu the screen's
//! title opens, each choice carrying the scope Swift hands back. What every
//! Remote answered is the device's, read once; the scope, the search and how
//! much of the shelf is up are each window's, a [`ListingView`] of it.
//!
//! A Remote that reads Unreachable keeps the rows it last gave, dimmed, and
//! stands as a slim row of its own at the foot of the active ones, offering
//! to try it again; the rows it gives once it answers take their place. One
//! that answers, but that the phone and it can no longer work together
//! across, stands so too, its row naming the side to update, and is read
//! again whenever it is told to try now, so updating that side heals it.
//!
//! One that answers and does not let this phone read its Sessions, as its
//! Grant last said, gives no rows but a subdued one saying so, with nothing to
//! try: its readers wait, asking nothing, and its rows are back as soon as it
//! allows them again (ADR-0106).
//!
//! A change a Remote's catalog sends of a kind this build does not know is
//! passed over, and the Remote said once to be newer.
//!
//! Fixed here from the schema's defaults, since a phone has no Settings:
//! Sessions settle after three idle days.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use shaman_client::{
    NotReached, PairingTransport, RecoveryBackoff, SessionCatalogEvent, SessionCommandTimings,
    SessionCommands, Transport as _, TryNow,
};
use shaman_client_model::{
    landing::place::repository_of,
    remote_access::RemoteAccess,
    remotes::speaks_with,
    repository_address::RepositoryAddress,
    sidebar::{shelves::SettledShelf, words},
};
use shaman_pairing::{Redeemer, StoredRemote};
use shaman_protocol::{
    CheckoutKind, CheckoutRevision, CheckoutSummary, NewSessionAgent, PeerCapability, PeerGrant,
    PeerRefusal, RemoteStatus, ResolveWorkspaceRequest, ResolvedWorkspace, SessionError,
    SessionErrorCode, SessionId, SessionListItem, SessionStanding, SessionSummary,
    SessionTimestamp, SourceControlAvailability, StandingReading, Workspace, WorkspaceId,
    WorkspaceListing, WorkspaceListingRevision, WorkspacePaths,
};
use tokio::{runtime::Handle, sync::Notify, sync::watch, task::JoinHandle};

use crate::{
    ActError, acts,
    behind::Behind,
    drafts::Drafts,
    landing::LandingPlace,
    notices::Notices,
    providers::{Providers, UNCATALOGUED},
    reach::{self, ConnectionStanding, Network, Reach, Reaching, Reading, Unreached},
    recovery::{
        DeviceVisibility, RecoveryTimings, RecoveryTriggerKind, RecoveryWorkerContext,
        RemoteRecovery, wake_with_visible_priority,
    },
    relays::{self, LoginOffer, RelayHint, Relays},
    tree::{Paired, Pairings},
};

/// How long a phone leaves a Session untouched before it settles on its own:
/// the schema's default of three days, which a phone offers no Setting to
/// change, and a test shortens.
pub(crate) const SETTLE_AFTER: Duration = Duration::from_secs(3 * 24 * 60 * 60);

/// The shelf and the top-level Session the window has open, if any.
#[derive(Default)]
pub(crate) struct Shelf {
    state: SettledShelf,
    open: Option<String>,
}

/// The disclosure at the foot of the listing, with its spoken name and state.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SettledHeading {
    pub title: String,
    pub count: String,
    pub label: String,
    pub value: String,
    pub expanded: bool,
}

impl SettledHeading {
    fn new(total: usize, expanded: bool) -> Self {
        Self {
            title: words::SETTLED.to_owned(),
            count: total.to_string(),
            label: words::settled_label(total),
            value: if expanded { "Expanded" } else { "Collapsed" }.to_owned(),
            expanded,
        }
    }
}

/// The listing, as the screen shown when no Session is open draws it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Listing {
    /// What the screen is titled: the scope it lists, which begins as every
    /// Remote's Sessions, or with one Remote every Workspace's.
    pub title: String,
    /// The scope it is narrowed to now, as the core is handed it back: the
    /// plain string Swift keeps in scene state, to hand back after a cold
    /// start.
    pub scope: String,
    /// The menu the title opens, which narrows the listing, in sections.
    pub scopes: Vec<ScopeSection>,
    /// What the search field beneath the title says while it is empty.
    pub search_prompt: String,
    /// The active Sessions, the most recently begun first; none while a
    /// search is typed.
    pub active: Vec<ActiveRow>,
    /// Said at the foot of the active rows while a Remote held has yet to
    /// answer with its Sessions.
    pub waiting: Option<String>,
    /// A slim row at the foot of the active rows for each Remote in scope
    /// that reads Unreachable, in the order paired, its rows dimmed above.
    pub unreachable: Vec<UnreachableRow>,
    /// A subdued row at the foot of the active rows, in place of all its
    /// Sessions, for each Remote in scope that answers and lets this phone
    /// read none of them, in the order paired. It offers nothing to try.
    pub withheld: Vec<WithheldRow>,
    /// Absent while searching or where nothing in scope is settled.
    pub settled_heading: Option<SettledHeading>,
    /// The settled Sessions on show, the most recently ended first; none
    /// while a search is typed.
    pub settled: Vec<SettledRow>,
    /// The offer to show more of the shelf, where more of it stands hidden.
    pub show_more: Option<String>,
    /// While a search is typed, the Sessions whose Title carries it, in one
    /// flat list in place of both shelves: in the order the shelves would
    /// draw them, the whole shelf included, each keeping its shelf's shape.
    pub found: Option<Vec<FoundRow>>,
    /// What stands where nothing is listed, once every Remote in scope has
    /// answered: that there is no work yet, none where the listing is
    /// narrowed to, or none the search finds.
    pub empty: Option<String>,
}

/// The subdued row a Remote that lets this phone read none of its Sessions
/// stands as.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct WithheldRow {
    /// The Remote, by which one such row is told from another.
    pub remote: String,
    /// "desk [access paused]", or the Remote's own words for why, naming the
    /// Remote only beside others.
    pub words: String,
}

/// The slim row an Unreachable Remote stands as, offering to try it again;
/// and that a Remote stands as in its place where it answers but the phone
/// and it can no longer work together across, naming the side to update.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct UnreachableRow {
    /// The Remote, as the core is handed it back to try it again.
    pub remote: String,
    /// "desk unreachable", naming the Remote only beside others.
    pub words: String,
    pub try_again: String,
    /// What tapping the row opens.
    pub sheet: UnreachableSheet,
}

/// The short sheet a slim Unreachable row opens: why the Remote may not be
/// answering, and the offer to try it again, with the way to lift what may
/// be in its way where that is the phone's own.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct UnreachableSheet {
    pub title: String,
    pub explanation: String,
    /// What may be in the way, by which Swift picks a symbol, and whether it
    /// leads to the app's page in iOS Settings.
    pub hint: UnreachableHint,
    /// The way to the app's page in iOS Settings, where local network access
    /// may be off for it.
    pub open_settings: Option<String>,
    /// The offer to log in at a Relay, which leads past what is in the way:
    /// offered in place of trying again, which follows the login by itself.
    pub login: Option<LoginOffer>,
    pub try_again: String,
}

/// What may keep an Unreachable Remote from answering, or which side keeps
/// one that answers from working with the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UnreachableHint {
    /// Nothing the phone can tell: no way to it answered.
    Plain,
    /// Every way that failed was a local address, so local network access
    /// may be off for the app.
    LocalNetwork,
    /// This phone has no network connection at all.
    NoNetwork,
    /// The Remote is reached from anywhere through a Relay where this phone
    /// needs to log in.
    LoginNeeded,
    /// This phone's Login at a Relay the Remote is reached through stands
    /// under another Account than the Remote's.
    OtherAccount,
    /// It answers, but no longer works with an app as old as this one: the
    /// app is to be updated. The Pairing stands.
    UpdateApp,
    /// It answers, but its Shaman is too old for the app to work with: it is
    /// to be updated. The Pairing stands.
    UpdateServer,
}

/// One row a search found, in the shape its shelf gives it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FoundRow {
    Active { row: ActiveRow },
    Settled { row: SettledRow },
}

/// A section of the menu the listing's title opens.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ScopeSection {
    /// The Remote the section's choices are on, where the phone holds more
    /// than one.
    pub header: Option<String>,
    pub choices: Vec<ScopeChoice>,
}

/// One choice of the menu the listing's title opens.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ScopeChoice {
    /// The scope, as the core is handed it back.
    pub scope: String,
    /// What the scope ranges over, by which Swift picks a symbol.
    pub kind: ScopeKind,
    /// The glyph of a Workspace's Icon, where it has one this build knows.
    pub glyph: Option<String>,
    pub words: String,
    /// Whether the listing is narrowed to it now.
    pub chosen: bool,
}

/// What a scope ranges over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ScopeKind {
    /// Every Remote held, which with one Remote is every Workspace of it.
    AllWorkspaces,
    /// Every Workspace of one Remote.
    Remote,
    /// One Workspace of one Remote.
    Workspace,
}

/// What the listing is narrowed to: every Remote, one Remote by its key, or
/// one Workspace of one Remote by its identity there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Scope {
    #[default]
    AllWorkspaces,
    Remote {
        fingerprint: String,
    },
    Workspace {
        fingerprint: String,
        workspace: WorkspaceId,
    },
}

impl Scope {
    const ALL_WORKSPACES: &str = "all-workspaces";
    const REMOTE: &str = "remote/";
    const WORKSPACE: &str = "workspace/";

    /// The scope as Swift hands it back: a plain string it keeps.
    pub fn reference(&self) -> String {
        match self {
            Self::AllWorkspaces => Self::ALL_WORKSPACES.to_owned(),
            Self::Remote { fingerprint } => format!("{}{fingerprint}", Self::REMOTE),
            Self::Workspace {
                fingerprint,
                workspace,
            } => format!("{}{fingerprint}/{}", Self::WORKSPACE, workspace.0),
        }
    }

    /// The scope `reference` names, and all of them where it names none.
    pub fn of(reference: &str) -> Self {
        if let Some(fingerprint) = reference.strip_prefix(Self::REMOTE)
            && !fingerprint.is_empty()
        {
            return Self::Remote {
                fingerprint: fingerprint.to_owned(),
            };
        }
        if let Some((fingerprint, workspace)) = reference
            .strip_prefix(Self::WORKSPACE)
            .and_then(|named| named.split_once('/'))
            && !fingerprint.is_empty()
            && !workspace.is_empty()
        {
            return Self::Workspace {
                fingerprint: fingerprint.to_owned(),
                workspace: WorkspaceId(workspace.to_owned()),
            };
        }
        Self::AllWorkspaces
    }

    /// The Remote of `remotes` the scope ranges over, where it ranges over
    /// one alone.
    fn remote<'a>(&self, remotes: &'a [Answered]) -> Option<&'a Answered> {
        let fingerprint = match self {
            Self::AllWorkspaces => return None,
            Self::Remote { fingerprint } | Self::Workspace { fingerprint, .. } => fingerprint,
        };
        remotes
            .iter()
            .find(|remote| remote.fingerprint == *fingerprint)
    }

    /// The scope as it stands among `remotes`: every Workspace where it names a
    /// Remote not held, or the one Remote held whole, which is the same;
    /// and the whole of its Remote where it names a Workspace that Remote
    /// does not offer, but for one handed back after a cold start and still
    /// `unjudged`, which stands while its Remote has yet to say what it
    /// offers.
    fn within(&self, remotes: &[Answered], unjudged: bool) -> Self {
        let Some(remote) = self.remote(remotes) else {
            return Self::AllWorkspaces;
        };
        let whole = || {
            if remotes.len() == 1 {
                Self::AllWorkspaces
            } else {
                Self::Remote {
                    fingerprint: remote.fingerprint.clone(),
                }
            }
        };
        match self {
            Self::AllWorkspaces | Self::Remote { .. } => whole(),
            Self::Workspace { workspace, .. } => {
                if (unjudged && !remote.offers_known()) || remote.offers(workspace) {
                    self.clone()
                } else {
                    whole()
                }
            }
        }
    }

    /// The scope handed back after a cold start as it stands among
    /// `remotes`: itself, but every Workspace where it is gone, as where it names
    /// a Remote not held, or a Workspace its Remote no longer offers once it
    /// has said what it offers; or none while that Remote has yet to say.
    fn restored(&self, remotes: &[Answered]) -> Option<Self> {
        let Some(remote) = self.remote(remotes) else {
            return Some(Self::AllWorkspaces);
        };
        match self {
            Self::AllWorkspaces | Self::Remote { .. } => Some(self.clone()),
            Self::Workspace { workspace, .. } => remote.offers_known().then(|| {
                if remote.offers(workspace) {
                    self.clone()
                } else {
                    Self::AllWorkspaces
                }
            }),
        }
    }

    /// Whether the scope holds the Session `session` on the Remote `remote`.
    fn holds(&self, remote: &Answered, session: &SessionListItem) -> bool {
        match self {
            Self::AllWorkspaces => true,
            Self::Remote { fingerprint } => remote.fingerprint == *fingerprint,
            Self::Workspace {
                fingerprint,
                workspace,
            } => {
                remote.fingerprint == *fingerprint
                    && session
                        .workspace()
                        .is_some_and(|listed| listed.id == *workspace)
            }
        }
    }

    /// Whether the scope ranges over the Remote `remote`.
    fn reaches(&self, remote: &Answered) -> bool {
        match self {
            Self::AllWorkspaces => true,
            Self::Remote { fingerprint } | Self::Workspace { fingerprint, .. } => {
                remote.fingerprint == *fingerprint
            }
        }
    }
}

/// How the listing is narrowed: by a scope, and by what a search has typed,
/// which narrows nothing while it is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Narrowing {
    pub scope: Scope,
    pub query: String,
    /// Whether `scope` was handed back after a cold start and its Remote has
    /// yet to say whether it still offers what it names.
    pub unjudged: bool,
}

impl Narrowing {
    fn effective_scope(&self, remotes: &[Answered]) -> Scope {
        self.scope.within(remotes, self.unjudged)
    }

    /// Judges a scope handed back after a cold start among `remotes`, once
    /// they can say whether it is gone.
    fn judge(&mut self, remotes: &[Answered]) {
        if !self.unjudged {
            return;
        }
        if let Some(scope) = self.scope.restored(remotes) {
            self.scope = scope;
            self.unjudged = false;
        }
    }
}

/// What the phone knows of one Remote, and what it is asked over.
#[derive(Clone)]
pub(crate) struct Machine {
    pub answered: Answered,
    pub commands: SessionCommands,
    generation: u64,
}

impl Machine {
    /// Whether it may be asked anything: it is within reach, and it and the
    /// phone still work together.
    pub fn answers(&self) -> bool {
        !self.answered.stale()
    }
}

/// One active Session, as its three lines say it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ActiveRow {
    /// The Session, as the core is handed it back: its Origin's key and its
    /// identity there.
    pub session: String,
    /// The first line: the Workspace, preceded by its Origin where the phone
    /// holds more than one Remote.
    pub place: String,
    /// The glyph of the Session's Icon, where it has one this build knows.
    pub glyph: Option<String>,
    pub title: String,
    /// The third line: the Worktree's Checkout State, where it has one.
    pub checkout: Option<CheckoutLine>,
    /// What the Session says of its work, which the Rail is coloured by;
    /// none where it says nothing, and then there is no Rail.
    pub standing: Option<Standing>,
    /// What the right slot reads.
    pub slot: Slot,
    /// The swipe that settles it, where it can be settled and its Remote lets
    /// this phone.
    pub settle: Option<String>,
    /// Whether it is drawn dimmed, as what its Remote last gave while it
    /// reads Unreachable.
    pub dimmed: bool,
}

/// One settled Session, as its one slim line says it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SettledRow {
    pub session: String,
    pub glyph: Option<String>,
    pub title: String,
    /// When its work ended, which the compact time beside it counts from.
    pub ended: SystemTime,
    /// The swipe that brings it back among the active, where its Remote lets
    /// this phone.
    pub unsettle: Option<String>,
    /// Whether it is drawn dimmed, as what its Remote last gave while it
    /// reads Unreachable.
    pub dimmed: bool,
}

/// A Worktree's Checkout State, as the line beneath a Title says it: led by
/// the glyph for what HEAD stands on, which tells a linked Worktree apart.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct CheckoutLine {
    pub glyph: Option<String>,
    pub words: String,
}

/// What a row's right slot reads.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Slot {
    /// The Standing's word, which does not tick.
    Said { words: String },
    /// The Standing's word, followed by how long it has held since `since`,
    /// which Swift draws as it runs.
    Running { words: String, since: SystemTime },
    /// The compact time since the Session last moved, at `at`, which Swift
    /// draws as it runs.
    Moved { at: SystemTime },
}

/// What a listed Session says about its work, by which Swift picks a Rail's
/// colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Standing {
    NeedsIntervention,
    Working,
    Failed,
    Monitoring,
    Done,
}

impl From<SessionStanding> for Standing {
    fn from(standing: SessionStanding) -> Self {
        match standing {
            SessionStanding::NeedsIntervention(_) => Self::NeedsIntervention,
            SessionStanding::Working => Self::Working,
            SessionStanding::Failed => Self::Failed,
            SessionStanding::Monitoring => Self::Monitoring,
            SessionStanding::Done => Self::Done,
        }
    }
}

/// What one Remote last answered, as the listing merges it.
#[derive(Clone, Debug)]
pub(crate) struct Answered {
    /// The name this phone knows the Remote by.
    pub name: String,
    /// The fingerprint of its identity key, which its Sessions are known by.
    pub fingerprint: String,
    /// What it last said this phone may do there, or none where it is too
    /// old to say and limits nothing.
    pub grant: Option<PeerGrant>,
    /// What it refused its Session catalog for, from when it did until the
    /// catalog is read again: kept, as its Grant need not say why, where what
    /// it wants is something only a newer Server knows.
    pub refused: Option<PeerRefusal>,
    /// How it spells and names its paths.
    pub paths: WorkspacePaths,
    /// Whether it has said how it spells its paths yet, before which
    /// `paths` are a guess.
    pub paths_heard: bool,
    /// What it last read of each Worktree its Session catalog represents.
    pub checkouts: Vec<CheckoutSummary>,
    /// Its Sessions, or none before it has first answered.
    pub sessions: Option<Vec<SessionListItem>>,
    /// Where the Workspace listing it last gave stands among its listings.
    pub workspace_revision: Option<WorkspaceListingRevision>,
    /// The Workspaces its Workspace Registry holds, or none before its
    /// Session catalog has first listed them.
    pub workspaces: Option<Vec<Workspace>>,
    /// Why it reads Unreachable, where it does.
    pub unreached: Option<Unreached>,
    /// The side too old for the other, where it last answered that the phone
    /// and it can no longer work together across.
    pub behind: Option<Behind>,
    /// Whether every way it is dialled by is an address on the local
    /// network.
    pub local_only: bool,
    /// Whether iOS has confirmed local network access is denied for Shaman.
    pub local_network_denied: bool,
    /// Why a Relay it is offered through may keep it out of reach, where
    /// one may.
    pub relay_hint: Option<RelayHint>,
    /// The Agent a Session begun there with none would get, as its health
    /// last said, or none before it has been asked.
    pub agent: Option<NewSessionAgent>,
    /// Its Model Catalog, which names that Agent and what each of its
    /// Providers can do, or none before its Session catalog has first
    /// carried one.
    pub providers: Providers,
    /// The Workspaces at the paths the Landings up last asked to have
    /// resolved, as the Remote resolved them: their Worktrees and whether a
    /// Session may begin on the main one.
    pub resolved: Vec<(PathBuf, ResolvedWorkspace)>,
}

impl Answered {
    /// Takes `listing` as the Workspaces it lists, where it is no older than
    /// the listing held: of the run held, and as new or newer. Between runs
    /// the count says nothing, so only one `pushed` on the Session catalog
    /// stream, which speaks for the run its Server is in now, replaces one
    /// of another run; one asked for is let go then.
    fn take_workspaces(&mut self, listing: WorkspaceListing, pushed: bool) {
        let newer = self.workspace_revision.as_ref().is_none_or(|held| {
            (pushed && held.run != listing.revision.run) || listing.revision.is_no_older_than(held)
        });
        if !newer {
            return;
        }
        self.workspace_revision = Some(listing.revision);
        self.paths = listing.workspace_paths;
        self.paths_heard = true;
        self.workspaces = Some(listing.workspaces);
    }

    /// Whether what it last gave is drawn dimmed: it reads Unreachable, or
    /// the phone and it no longer work together, so nothing it gives now
    /// stands in its place.
    fn stale(&self) -> bool {
        self.unreached.is_some() || self.behind.is_some()
    }

    /// What it lets this phone do, in words that call it by its name where
    /// the phone names Origins, and otherwise as the one server there is.
    pub(crate) fn access(&self, origin_named: bool) -> RemoteAccess {
        let grant = self.grant.clone();
        if origin_named {
            RemoteAccess::new(self.name.as_str(), grant)
        } else {
            RemoteAccess::unnamed(grant)
        }
    }

    /// How it stands with this phone while its Pairing does, as far as it last
    /// said.
    fn status(&self) -> RemoteStatus {
        match (self.behind, self.unreached) {
            (Some(behind), _) => behind.status(),
            (None, Some(_)) => RemoteStatus::Unavailable,
            (None, None) => RemoteStatus::Available,
        }
    }

    /// Whether it allows `capability`, as far as it last said.
    pub(crate) fn allows(&self, capability: PeerCapability) -> bool {
        self.grant
            .as_ref()
            .is_none_or(|grant| grant.allows(capability))
    }

    /// Whether its Sessions may be read, as far as it last said, and as it
    /// last answered being asked for them.
    pub(crate) fn reads(&self) -> bool {
        self.refused.is_none() && self.grant.as_ref().is_none_or(PeerGrant::reads)
    }

    /// Why its Sessions cannot be read, where they cannot: as its Grant says,
    /// or else in the words it refused them in.
    pub(crate) fn why_unreadable(&self, origin_named: bool) -> Option<String> {
        let access = self.access(origin_named);
        access.why_unreadable().or_else(|| {
            let refused = self.refused.as_ref()?;
            Some(access.refusal(refused, None))
        })
    }

    /// What the one subdued row its Sessions give way to says, where they
    /// cannot be read: "desk [access paused]", or why in the words it refused
    /// them in, where its Grant does not say.
    fn withheld(&self, origin_named: bool) -> Option<WithheldRow> {
        let named = if origin_named { &self.name } else { "Server" };
        let words = match self.access(origin_named).barred() {
            Some(barred) => format!("{named} {}", barred.marker()),
            None => format!("{named}: {}", self.why_unreadable(origin_named)?),
        };
        Some(WithheldRow {
            remote: self.fingerprint.clone(),
            words,
        })
    }

    /// Takes `grant` as what it lets this phone do now. One that comes to
    /// allow what its catalog was refused for explains the refusal no more,
    /// and the catalog is read again by it.
    fn hear_grant(&mut self, grant: Option<PeerGrant>) {
        if self.grant == grant {
            return;
        }
        self.grant = grant;
        let required = self.refused.as_ref().and_then(|refused| refused.required);
        if required.is_some_and(|required| self.allows(required)) {
            self.refused = None;
        }
    }

    /// Whether this phone may work with its Sessions, as far as it last said.
    fn operates(&self) -> bool {
        self.grant.as_ref().is_none_or(PeerGrant::operates)
    }

    /// Whether it has said which Workspaces it offers: both those its
    /// Server lists and those its Sessions are in, each of which is read
    /// apart.
    fn offers_known(&self) -> bool {
        self.workspaces.is_some() && self.sessions.is_some()
    }

    /// Whether the menu offers its Workspace `workspace`.
    fn offers(&self, workspace: &WorkspaceId) -> bool {
        self.offered_workspaces()
            .iter()
            .any(|offered| offered.id == *workspace)
    }

    /// The Workspaces the menu offers of this Remote: those its Server lists,
    /// then any other a Session of it is in, but never its Sidekick
    /// Workspace, in which nothing a phone begins begins.
    pub(crate) fn offered_workspaces(&self) -> Vec<&Workspace> {
        let mut offered: Vec<&Workspace> = Vec::new();
        let listed = self.workspaces.iter().flatten();
        let worked_in = self
            .sessions
            .iter()
            .flatten()
            .filter_map(SessionListItem::workspace);
        for workspace in listed.chain(worked_in) {
            if !self.paths.is_sidekick_workspace(&workspace.path)
                && !offered.iter().any(|held| held.id == workspace.id)
            {
                offered.push(workspace);
            }
        }
        offered
    }
}

/// The listing every held Remote's last answer makes, as of `now`, narrowed
/// as `narrowing` says, with the shelf as the window left it and a
/// Session settling once left alone for `settle_after`; and the
/// next moment after `now` a Session in it settles so, when it must be made
/// again.
pub(crate) fn present(
    remotes: &[Answered],
    now: SessionTimestamp,
    shelf: &Shelf,
    settle_after: Duration,
    narrowing: &Narrowing,
) -> (Listing, Option<SessionTimestamp>) {
    let idle = u64::try_from(settle_after.as_millis()).unwrap_or(u64::MAX);
    let origin_named = remotes.len() > 1;
    let scope = narrowing.effective_scope(remotes);
    let mut active = Vec::new();
    let mut settled = Vec::new();
    let mut next_settling: Option<SessionTimestamp> = None;
    // One that lets its Sessions be read no longer gives none, whatever it
    // gave before.
    let readable = remotes.iter().filter(|remote| remote.reads());
    let listed = readable.flat_map(|remote| {
        remote
            .sessions
            .iter()
            .flatten()
            .map(move |session| (remote, session))
    });
    for (remote, session) in listed {
        // Only a moment still to come: one past has settled it already.
        if let Some(at) = settles_at(session, idle).filter(|at| *at > now) {
            next_settling = Some(next_settling.map_or(at, |next| next.min(at)));
        }
        if !scope.holds(remote, session) {
            continue;
        }
        if session.settled_at().is_some() || session.left_alone_for(idle, now) {
            settled.push((ended_at(session), remote, session));
        } else {
            active.push((session.created_at(), remote, session));
        }
    }
    active.sort_by(|(left, _, a), (right, _, b)| {
        right
            .cmp(left)
            .then_with(|| a.id().to_string().cmp(&b.id().to_string()))
    });
    settled.sort_by(|(left, _, a), (right, _, b)| {
        right
            .cmp(left)
            .then_with(|| a.id().to_string().cmp(&b.id().to_string()))
    });
    let in_scope = || remotes.iter().filter(|remote| scope.reaches(remote));
    let answered = in_scope().all(|remote| remote.sessions.is_some() && remote.reads());
    // An Unreachable Remote stands as its own row, rather than as one still
    // being reached, as does one the phone and it no longer work together
    // across.
    let unanswered = in_scope()
        .filter(|remote| remote.sessions.is_none() && !remote.stale() && remote.reads())
        .map(|remote| remote.name.as_str())
        .collect::<Vec<_>>();
    let unreachable = in_scope()
        .filter_map(|remote| match (remote.unreached, remote.behind) {
            (Some(why), _) => Some(unreachable_row(remote, why, origin_named)),
            (None, Some(behind)) => Some(behind_row(remote, behind, origin_named)),
            (None, None) => None,
        })
        .collect::<Vec<_>>();
    let withheld = in_scope()
        .filter(|remote| !remote.stale())
        .filter_map(|remote| remote.withheld(origin_named))
        .collect::<Vec<_>>();
    let active = active
        .into_iter()
        .map(|(_, remote, session)| active_row(remote, session, origin_named))
        .collect::<Vec<_>>();
    let settled = settled
        .into_iter()
        .map(|(ended, remote, session)| SettledRow {
            session: reference(&remote.fingerprint, session.id()),
            glyph: icon_glyph(session.icon()),
            title: title(session),
            ended: instant(ended),
            unsettle: remote.operates().then(|| "Unsettle".to_owned()),
            dimmed: remote.stale(),
        })
        .collect::<Vec<_>>();
    let query = narrowing.query.as_str();
    let found = (!query.is_empty()).then(|| {
        let active = active
            .iter()
            .filter(|row| title_carries(query, &row.title))
            .map(|row| FoundRow::Active { row: row.clone() });
        let settled = settled
            .iter()
            .filter(|row| title_carries(query, &row.title))
            .map(|row| FoundRow::Settled { row: row.clone() });
        active.chain(settled).collect::<Vec<_>>()
    });
    let nothing = match &found {
        Some(found) => found.is_empty(),
        None => active.is_empty() && settled.is_empty(),
    };
    // A search says it found nothing among the Remotes that have answered,
    // while it goes on saying who is still being reached; anything else
    // says nothing is there only once every Remote in scope has answered.
    let empty = (nothing && (answered || found.is_some())).then(|| match (&found, &scope) {
        (Some(_), _) => "No sessions match".to_owned(),
        (None, Scope::AllWorkspaces) => "No sessions yet".to_owned(),
        (None, Scope::Workspace { .. }) => "No sessions in this workspace".to_owned(),
        (None, Scope::Remote { .. }) => format!(
            "No sessions on {}",
            scope.remote(remotes).map_or("", |remote| &remote.name)
        ),
    });
    let searching = found.is_some();
    let shown = shelf
        .state
        .project(settled, |row| shelf.open.as_ref() == Some(&row.session));
    let listing = Listing {
        waiting: (!unanswered.is_empty()).then(|| reaching(&unanswered, origin_named)),
        unreachable,
        withheld,
        title: scope_title(remotes, &scope, origin_named),
        scope: scope.reference(),
        scopes: menu(remotes, &scope, origin_named),
        search_prompt: "Search by title".to_owned(),
        empty,
        active: if searching { Vec::new() } else { active },
        settled_heading: (!searching && shown.total > 0)
            .then(|| SettledHeading::new(shown.total, shelf.state.expanded())),
        show_more: if searching {
            None
        } else {
            shown.more.map(words::show_more)
        },
        settled: if searching { Vec::new() } else { shown.rows },
        found,
    };
    (listing, next_settling)
}

/// Whether `title` carries `query`: a plain case-insensitive substring, as
/// the Sidebar's search is, since a reader searches by words they remember.
fn title_carries(query: &str, title: &str) -> bool {
    title.to_lowercase().contains(&query.to_lowercase())
}

/// What the scope over every Remote's Sessions is called, whether the phone
/// holds one Remote or many.
const ALL_WORKSPACES: &str = "All workspaces";

/// What the screen is titled under `scope`: all Workspaces, the Remote, or the
/// Workspace, preceded by its Remote where the phone names Origins at all.
fn scope_title(remotes: &[Answered], scope: &Scope, origin_named: bool) -> String {
    let Some(remote) = scope.remote(remotes) else {
        return ALL_WORKSPACES.to_owned();
    };
    let Scope::Workspace { workspace, .. } = scope else {
        return remote.name.clone();
    };
    // A scope stands at a Workspace only where its Remote offers it, or,
    // handed back after a cold start, while its Remote has yet to say what it
    // offers, when it is titled by its Remote.
    let Some(name) = remote
        .offered_workspaces()
        .into_iter()
        .find(|offered| offered.id == *workspace)
        .map(|offered| remote.paths.workspace_name(offered))
    else {
        return remote.name.clone();
    };
    if origin_named {
        format!("{} · {name}", remote.name)
    } else {
        name
    }
}

/// The menu the title opens: all Workspaces, then each Remote with all of it
/// and each Workspace it offers; with one Remote, each Workspace of it alone.
fn menu(remotes: &[Answered], scope: &Scope, origin_named: bool) -> Vec<ScopeSection> {
    let choice = |offered: Scope, kind, glyph, words: String| ScopeChoice {
        chosen: offered == *scope,
        scope: offered.reference(),
        kind,
        glyph,
        words,
    };
    let mut sections = vec![ScopeSection {
        header: None,
        choices: vec![choice(
            Scope::AllWorkspaces,
            ScopeKind::AllWorkspaces,
            None,
            ALL_WORKSPACES.to_owned(),
        )],
    }];
    for remote in remotes {
        let whole = origin_named.then(|| {
            choice(
                Scope::Remote {
                    fingerprint: remote.fingerprint.clone(),
                },
                ScopeKind::Remote,
                None,
                format!("All of {}", remote.name),
            )
        });
        let workspaces = remote.offered_workspaces().into_iter().map(|workspace| {
            choice(
                Scope::Workspace {
                    fingerprint: remote.fingerprint.clone(),
                    workspace: workspace.id.clone(),
                },
                ScopeKind::Workspace,
                icon_glyph(workspace.icon.as_deref()),
                remote.paths.workspace_name(workspace),
            )
        });
        let choices = whole.into_iter().chain(workspaces).collect::<Vec<_>>();
        if !choices.is_empty() {
            sections.push(ScopeSection {
                header: origin_named.then(|| remote.name.clone()),
                choices,
            });
        }
    }
    sections
}

/// What stands at the foot of the active rows while the Remotes `unanswered`
/// have yet to answer: each named, where the phone names Origins at all.
fn reaching(unanswered: &[&str], origin_named: bool) -> String {
    if !origin_named {
        return "Reaching the server…".to_owned();
    }
    let named = match unanswered {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    format!("Reaching {named}…")
}

/// The slim row the Remote `remote`, Unreachable as `why` says, stands as,
/// naming it only where the phone names Origins at all.
fn unreachable_row(remote: &Answered, why: Unreached, origin_named: bool) -> UnreachableRow {
    let try_again = "Try again".to_owned();
    let (words, title, named) = if origin_named {
        (
            format!("{} unreachable", remote.name),
            format!("{} is unreachable", remote.name),
            remote.name.clone(),
        )
    } else {
        (
            "Server unreachable".to_owned(),
            "The server is unreachable".to_owned(),
            "the server".to_owned(),
        )
    };
    let hint = match (why, &remote.relay_hint) {
        (Unreached::NoNetwork, _) => UnreachableHint::NoNetwork,
        (Unreached::NoWay, Some(RelayHint::LoginNeeded { .. })) => UnreachableHint::LoginNeeded,
        (Unreached::NoWay, Some(RelayHint::OtherAccount { .. })) => UnreachableHint::OtherAccount,
        (Unreached::NoWay, None) if remote.local_only || remote.local_network_denied => {
            UnreachableHint::LocalNetwork
        }
        (Unreached::NoWay, None) => UnreachableHint::Plain,
    };
    let relay_hint = remote.relay_hint.as_ref().filter(|_| {
        matches!(
            hint,
            UnreachableHint::LoginNeeded | UnreachableHint::OtherAccount
        )
    });
    let explanation = match hint {
        UnreachableHint::NoNetwork => {
            "This phone has no network connection. Shaman tries again as soon as it has one."
                .to_owned()
        }
        UnreachableHint::LocalNetwork if remote.local_network_denied && remote.local_only => {
            format!(
                "Local network access is off for Shaman, so it cannot reach or rediscover {named} \
                 on this network. Turn it on in Settings, then try again."
            )
        }
        UnreachableHint::LocalNetwork if remote.local_network_denied => format!(
            "No way to {named} answered, and local network access is off for Shaman. Turn it on \
             in Settings to rediscover {named} on this network, then try again."
        ),
        UnreachableHint::LocalNetwork => format!(
            "Every way to {named} is on the local network, and local network access may be off \
             for Shaman. Turn it on in Settings, then try again."
        ),
        UnreachableHint::Plain => {
            format!("No way to {named} answered. Shaman keeps trying while it is open.")
        }
        UnreachableHint::LoginNeeded | UnreachableHint::OtherAccount => relay_hint
            .map(|relay_hint| relays::hint_words(relay_hint, &named))
            .unwrap_or_default(),
        // Never a reason a Remote reads Unreachable: one that answers stands
        // as `behind_row` makes it.
        UnreachableHint::UpdateApp | UnreachableHint::UpdateServer => String::new(),
    };
    UnreachableRow {
        remote: remote.fingerprint.clone(),
        words,
        try_again: try_again.clone(),
        sheet: UnreachableSheet {
            title,
            explanation,
            open_settings: (hint == UnreachableHint::LocalNetwork)
                .then(|| "Open Settings".to_owned()),
            login: relay_hint.map(RelayHint::offer),
            hint,
            try_again,
        },
    }
}

/// The slim row the Remote `remote` stands as where it answers but `behind`
/// is too old for the other, naming the side to update, and it only where
/// the phone names Origins at all. The Pairing stands, and is tried again
/// once that side is updated.
fn behind_row(remote: &Answered, behind: Behind, origin_named: bool) -> UnreachableRow {
    let (named, sentence) = if origin_named {
        (remote.name.clone(), remote.name.clone())
    } else {
        ("the server".to_owned(), "The server".to_owned())
    };
    let (words, title, explanation, hint) = match behind {
        Behind::App => (
            format!("Update the app to reach {named}"),
            "Update the app".to_owned(),
            format!(
                "{sentence} no longer works with an app as old as this one. Update the app, and \
                 it works again: nothing needs pairing again."
            ),
            UnreachableHint::UpdateApp,
        ),
        Behind::Server => (
            format!("Update Shaman on {named}"),
            format!("Update Shaman on {named}"),
            format!(
                "{sentence} runs a Shaman too old to work with this app. Update Shaman there, \
                 and it works again: nothing needs pairing again."
            ),
            UnreachableHint::UpdateServer,
        ),
    };
    let try_again = "Try again".to_owned();
    UnreachableRow {
        remote: remote.fingerprint.clone(),
        words,
        try_again: try_again.clone(),
        sheet: UnreachableSheet {
            title,
            explanation,
            hint,
            open_settings: None,
            login: None,
            try_again,
        },
    }
}

/// When `session` settles by being left alone for `idle` milliseconds,
/// where it settles so: one the user set aside never does.
fn settles_at(session: &SessionListItem, idle: u64) -> Option<SessionTimestamp> {
    if session.settled_at().is_some() {
        return None;
    }
    session
        .left_alone_since()
        .map(|moved| SessionTimestamp(moved.0.saturating_add(idle)))
}

fn active_row(remote: &Answered, session: &SessionListItem, origin_named: bool) -> ActiveRow {
    let summary = session.readable();
    let workspace = session
        .workspace()
        .map(|workspace| remote.paths.workspace_name(workspace));
    let place = match (origin_named, workspace) {
        (true, Some(workspace)) => format!("{} · {workspace}", remote.name),
        (true, None) => remote.name.clone(),
        (false, workspace) => workspace.unwrap_or_default(),
    };
    let standing = StandingReading::of(session).standing();
    ActiveRow {
        session: reference(&remote.fingerprint, session.id()),
        place,
        glyph: icon_glyph(session.icon()),
        title: title(session),
        checkout: summary.and_then(|summary| checkout_line(remote, summary)),
        standing: standing.map(Standing::from),
        slot: slot(session, standing),
        settle: summary
            .filter(|_| remote.operates())
            .map(|_| "Settle".to_owned()),
        dimmed: remote.stale(),
    }
}

/// A Session's Title, marked where the Server could not read the Session.
fn title(session: &SessionListItem) -> String {
    match session.readable() {
        Some(_) => session.title().to_owned(),
        None => format!("{} [unreadable]", session.title()),
    }
}

/// What a row's right slot reads: Working or Monitoring with how long it has
/// held, the word of any other Standing, and otherwise the compact time since
/// the Session last moved.
fn slot(session: &SessionListItem, standing: Option<SessionStanding>) -> Slot {
    let said = |words: &str| Slot::Said {
        words: words.to_owned(),
    };
    let running = |words: &str, since: Option<SessionTimestamp>| {
        since.map_or_else(
            || Slot::Moved {
                at: instant(session.updated_at()),
            },
            |since| Slot::Running {
                words: words.to_owned(),
                since: instant(since),
            },
        )
    };
    match standing {
        Some(SessionStanding::NeedsIntervention(waiting)) => said(waiting.words()),
        Some(SessionStanding::Working) => running("Working", session.working_since()),
        Some(SessionStanding::Failed) => said("Failed"),
        Some(SessionStanding::Monitoring) => running("Monitoring", session.monitoring_since()),
        Some(SessionStanding::Done) => said("Done"),
        None => Slot::Moved {
            at: instant(session.updated_at()),
        },
    }
}

/// The line beneath a Title: the Worktree's Checkout State, and where a
/// pending Move will take the Session.
fn checkout_line(remote: &Answered, summary: &SessionSummary) -> Option<CheckoutLine> {
    let state = summary.checkout_state.as_ref().and_then(checkout_state);
    let bound_for = summary
        .session
        .pending_move
        .as_ref()
        .map(|pending| format!("→ {}", remote.paths.name(&pending.destination.path)));
    match (state, bound_for) {
        (Some(state), Some(bound_for)) => Some(CheckoutLine {
            words: format!("{} {bound_for}", state.words),
            ..state
        }),
        (Some(state), None) => Some(state),
        (None, Some(bound_for)) => Some(CheckoutLine {
            glyph: None,
            words: bound_for,
        }),
        (None, None) => None,
    }
}

/// A Worktree's Checkout State as a row says it, and none outside source
/// control.
fn checkout_state(reading: &CheckoutSummary) -> Option<CheckoutLine> {
    let revision = match &reading.availability {
        SourceControlAvailability::NotDetected => return None,
        SourceControlAvailability::Unavailable { .. } => None,
        SourceControlAvailability::Available => reading.revision.as_ref(),
        SourceControlAvailability::Unknown => None,
    };
    Some(match revision {
        Some(CheckoutRevision::Branch { name, .. }) => CheckoutLine {
            glyph: Some(
                match reading.association.kind {
                    CheckoutKind::Main => shaman_icons::GIT_BRANCH,
                    CheckoutKind::Linked => shaman_icons::WORKTREE,
                    CheckoutKind::Unknown => shaman_icons::GIT_BRANCH,
                }
                .to_string(),
            ),
            words: name.clone(),
        },
        Some(CheckoutRevision::Detached { commit }) => CheckoutLine {
            glyph: Some(shaman_icons::GIT_COMMIT.to_string()),
            words: commit.chars().take(7).collect(),
        },
        None => CheckoutLine {
            glyph: None,
            words: "Checkout state unavailable".to_owned(),
        },
        Some(CheckoutRevision::Unknown) => CheckoutLine {
            glyph: None,
            words: "Checkout state unknown".to_owned(),
        },
    })
}

/// The glyph of the Icon `name` names, where this build's Catalog knows it.
pub(crate) fn icon_glyph(name: Option<&str>) -> Option<String> {
    name.and_then(shaman_icons::glyph).map(String::from)
}

/// When a settled Session's work ended: when it was set aside, or where it
/// settled by being left alone, when it last moved.
fn ended_at(session: &SessionListItem) -> SessionTimestamp {
    session.settled_at().unwrap_or_else(|| session.updated_at())
}

fn instant(timestamp: SessionTimestamp) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(timestamp.0)
}

/// A Session as Swift hands it back: its Origin's key, then its identity
/// there.
fn reference(fingerprint: &str, session: SessionId) -> String {
    format!("{fingerprint}/{session}")
}

/// The Origin's key and the Session's identity `reference` names, where it
/// names them.
pub(crate) fn referenced(reference: &str) -> Option<(&str, SessionId)> {
    let (fingerprint, session) = reference.split_once('/')?;
    let session = serde_json::from_value(serde_json::Value::String(session.to_owned())).ok()?;
    Some((fingerprint, session))
}

/// The listing as the core holds it: what each Remote it follows last
/// answered, and the listing that makes, kept up as either changes.
#[derive(Clone)]
pub(crate) struct Listings {
    shared: Arc<Shared>,
}

/// The listing as what outlives it holds it: told of a Pairing ended
/// without holding the listing up.
#[derive(Clone)]
pub(crate) struct WeakListings(std::sync::Weak<Shared>);

impl WeakListings {
    /// The Remote whose key's fingerprint is `fingerprint` refused this
    /// phone's key, ending its Pairing of `generation`.
    pub fn pairing_ended(&self, fingerprint: &str, generation: u64) {
        if let Some(shared) = self.0.upgrade() {
            shared
                .ended
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(fingerprint.to_owned(), generation);
        }
    }
}

struct Shared {
    /// The Remotes, by their keys' fingerprints, that refused this phone's
    /// key, ending their Pairings, each with the generation of the Pairing
    /// ended: what a Session read on one says. A Pairing made again with
    /// the same key since is one of another generation, which nothing ended.
    ended: Mutex<HashMap<String, u64>>,
    runtime: Handle,
    redeemer: Redeemer,
    /// The Relays this phone stands at, as its Remotes' Relay ways are
    /// dialled through them.
    relays: Relays,
    timings: SessionCommandTimings,
    /// Whether the phone has a network path at all.
    network: Network,
    /// Shared device-wide foreground/background & visible session tracker.
    visibility: Arc<DeviceVisibility>,
    /// Injectable per-remote recovery timings (promote, reconnecting, backoff).
    recovery_timings: RecoveryTimings,
    /// How long a Remote reached anew goes unanswered before it reads
    /// Unreachable.
    hold: Duration,
    /// How long a Session is left alone before it settles on its own.
    settle_after: Duration,
    /// Counts the windows' views and the Landings' aims, each known by its
    /// count.
    counted: AtomicU64,
    /// Moves on each time the listing is made, so what is drawn from what
    /// a Remote last answered beside it is drawn again.
    moved: watch::Sender<u64>,
    /// The Remotes followed, by key, name and paths: what a Session one
    /// Server names on another is opened through.
    pairings: watch::Sender<Pairings>,
    /// What says a Remote is newer than this build, once for each.
    notices: Notices,
    /// How many times the listing has been made, for a test to see it is
    /// made no more often than something changes.
    renders: AtomicU64,
    state: Mutex<State>,
    /// Told whenever the next moment a Session settles by being left alone
    /// may have moved.
    settling: Notify,
    /// Each composer's draft, which a Session absent from a listing its
    /// Remote answered with, or a Remote no longer followed, drops.
    drafts: Drafts,
    /// Whether iOS has confirmed local network access is denied for Shaman.
    local_network_denied: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct State {
    /// The Remotes followed, in the order paired.
    remotes: Vec<Followed>,
    /// Each window's view of the listing.
    views: Vec<View>,
    /// Where each Landing up would begin a Session, by its count: the
    /// Remote, by name, and the Workspace's path on it.
    aims: Vec<(u64, String, PathBuf)>,
    next_settling: Option<SessionTimestamp>,
}

/// One window's view of the listing: how it is narrowed and how much of the
/// shelf is up, while the window lives, and the listing that makes.
struct View {
    id: u64,
    shelf: Shelf,
    narrowing: Narrowing,
    shown: watch::Sender<Listing>,
}

/// One Remote the listing follows, and what it last answered.
struct Followed {
    answered: Answered,
    generation: u64,
    /// What its Sessions are read over, which says when to try again now.
    transport: Arc<PairingTransport>,
    /// Whether it answers, as what is asked of it over `commands` finds.
    reach: Reach,
    /// Single coalesced per-remote recovery coordinator shared across windows.
    recovery: Option<RemoteRecovery>,
    /// Fallback snapshot refresh channel when `recovery` is absent (unit test
    /// fixtures using `hold_over`).
    snapshot_refresh_fallback: watch::Sender<u64>,
    commands: SessionCommands,
    /// Told to ask the Remote again which Agent a new Session would get.
    agent_wanted: Arc<Notify>,
    /// The Workspaces the Landings up would begin in on this Remote, by
    /// their paths, and what tells the Remote to resolve them again.
    landing_paths: Arc<Mutex<Vec<PathBuf>>>,
    resolve_wanted: Arc<Notify>,
    /// Its catalog's reader and its listing's asker, which go with it.
    _readers: Readers,
}

impl Followed {
    fn machine(&self) -> Machine {
        Machine {
            answered: self.answered.clone(),
            commands: self.commands.clone(),
            generation: self.generation,
        }
    }
}

/// Asks `machine` for its Workspaces afresh, and has `shared` take what it
/// lists.
async fn list_workspaces(
    shared: &std::sync::Weak<Shared>,
    machine: &Machine,
) -> anyhow::Result<()> {
    let listing = machine.commands.list_workspaces().await?;
    if let Some(shared) = shared.upgrade() {
        shared.change(&machine.answered.name, machine.generation, |answered| {
            answered.take_workspaces(listing, false);
        });
    }
    Ok(())
}

/// Tasks aborted as what owns them goes.
struct Readers(Vec<JoinHandle<()>>);

impl Drop for Readers {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

impl Listings {
    /// The listing of the Remotes `redeemer` holds, each read over its
    /// Pairing on `runtime`, its readers waiting as `timings` say, a Session
    /// settling once left alone for `settle_after`, and a Remote reached
    /// anew reading Unreachable once unanswered for `hold`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        runtime: Handle,
        redeemer: Redeemer,
        relays: Relays,
        timings: SessionCommandTimings,
        settle_after: Duration,
        hold: Duration,
        drafts: Drafts,
        visibility: Arc<DeviceVisibility>,
        recovery_timings: RecoveryTimings,
    ) -> Self {
        let pairings = watch::Sender::new(Pairings::default());
        let notices = Notices::new(pairings.subscribe());
        let shared = Arc::new(Shared {
            runtime: runtime.clone(),
            redeemer,
            relays,
            timings,
            network: Network::default(),
            visibility,
            recovery_timings,
            hold,
            settle_after,
            counted: AtomicU64::new(0),
            renders: AtomicU64::new(0),
            moved: watch::Sender::new(0),
            pairings,
            notices,
            state: Mutex::default(),
            settling: Notify::new(),
            drafts,
            ended: Mutex::default(),
            local_network_denied: std::sync::atomic::AtomicBool::new(false),
        });
        runtime.spawn(settle_when_left_alone(shared.clone()));
        Self { shared }
    }

    /// A window's view of the listing, over every Workspace, searched for nothing
    /// and with the shelf collapsed.
    pub fn view(&self) -> ListingView {
        let id = self.shared.counted.fetch_add(1, Ordering::Relaxed);
        let (listing, _) = present(
            &self.shared.answered(),
            SessionTimestamp::now(),
            &Shelf::default(),
            self.shared.settle_after,
            &Narrowing::default(),
        );
        let shown = watch::Sender::new(listing);
        self.shared.lock().views.push(View {
            id,
            shelf: Shelf::default(),
            narrowing: Narrowing::default(),
            shown: shown.clone(),
        });
        self.shared.render();
        ListingView {
            id,
            listings: self.clone(),
            shown,
        }
    }

    /// The Remotes this phone holds a Pairing with, now and on every change.
    pub fn pairings(&self) -> watch::Receiver<Pairings> {
        self.shared.pairings.subscribe()
    }

    /// What says a Remote is newer than this build, once for each.
    pub fn notices(&self) -> Notices {
        self.shared.notices.clone()
    }

    /// The listing, held without holding it up.
    pub fn downgrade(&self) -> WeakListings {
        WeakListings(Arc::downgrade(&self.shared))
    }

    /// Whether the Remote whose key's fingerprint is `fingerprint` refused
    /// this phone's key, ending its Pairing, rather than refusing it some
    /// other way, as by presenting a key other than the one it was paired
    /// under.
    pub fn pairing_ended(&self, fingerprint: &str) -> bool {
        let held = self
            .shared
            .redeemer
            .records()
            .into_iter()
            .find(|stored| !stored.uncommitted && stored.remote.fingerprint == fingerprint);
        // The redeemer records a refusal of this phone's key, and of no other
        // kind, a moment before it tells of it, and whoever was refused may
        // ask between the two.
        if held
            .as_ref()
            .is_some_and(|stored| stored.remote.status == shaman_protocol::RemoteStatus::Revoked)
        {
            return true;
        }
        let Some(generation) = self.shared.ended_generation(fingerprint) else {
            return false;
        };
        // Ended, unless it was paired again since; forgotten, it is ended.
        held.is_none_or(|stored| stored.generation == generation)
    }

    /// The name the Remote whose key's fingerprint is `fingerprint` is held
    /// under now, as the redeemer holds it, ahead of the listing following
    /// it so; none where it is held no more.
    pub fn held_as(&self, fingerprint: &str) -> Option<String> {
        self.shared
            .redeemer
            .records()
            .into_iter()
            .find(|stored| !stored.uncommitted && stored.remote.fingerprint == fingerprint)
            .map(|stored| stored.remote.name)
    }

    /// Follows every Remote the redeemer holds and no other: a Remote
    /// paired again under a new Pairing is read afresh, and one gone is read
    /// no more, and its drafts are dropped.
    pub fn follow(&self, held: &[StoredRemote]) {
        let shared = &self.shared;
        shared.drafts.keep_remotes(
            &held
                .iter()
                .map(|stored| stored.remote.fingerprint.clone())
                .collect::<Vec<_>>(),
        );
        {
            let mut state = shared.lock();
            let followed = std::mem::take(&mut state.remotes);
            let mut kept: HashMap<(String, u64), Followed> = followed
                .into_iter()
                .map(|followed| {
                    (
                        (followed.answered.name.clone(), followed.generation),
                        followed,
                    )
                })
                .collect();
            state.remotes = held
                .iter()
                .map(|stored| {
                    if let Some(mut kept) =
                        kept.remove(&(stored.remote.name.clone(), stored.generation))
                    {
                        kept.answered.hear_grant(stored.remote.grant());
                        return kept;
                    }
                    let mut read = shared.read(stored);
                    // Renamed, the one Pairing is read under its new name,
                    // showing what it last answered until it answers again.
                    let renamed = kept
                        .iter()
                        .find(|(_, followed)| {
                            followed.generation == stored.generation
                                && followed.answered.fingerprint == stored.remote.fingerprint
                        })
                        .map(|(key, _)| key.clone());
                    if let Some(followed) = renamed.and_then(|key| kept.remove(&key)) {
                        read.answered = Answered {
                            name: stored.remote.name.clone(),
                            grant: stored.remote.grant(),
                            ..followed.answered
                        };
                    }
                    read
                })
                .collect();
        }
        // A Remote read afresh resolves what the Landings up aim at on it.
        self.aim(None);
        shared.render();
    }

    /// Triggers recovery across every followed Remote, coalescing onto any
    /// in-flight round per Remote without overlapping or extending deadlines.
    pub fn trigger_all(&self, kind: RecoveryTriggerKind) {
        let recoveries = self.shared.recoveries();
        for (_, recovery) in recoveries {
            recovery.trigger(kind);
        }
    }

    /// The first satisfied path describes the network the catalog readers
    /// already started on. Racing them with recovery would check a brand new
    /// dial against the much shorter deadline for a standing connection.
    pub fn route_changed(&self, is_initial: bool) {
        let recoveries = self.shared.recoveries_where(|remote| {
            !is_initial
                || remote.answered.sessions.is_some()
                || *remote.reach.standing().borrow() != ConnectionStanding::Available
        });
        for (_, recovery) in recoveries {
            recovery.trigger(RecoveryTriggerKind::PathOrSuspect);
        }
    }

    /// Runs genuine-return / wake recovery with visible-session priority:
    /// Remotes currently showing a visible session in a foreground window are
    /// validated/replaced and their visible sessions refreshed from
    /// authoritative snapshots FIRST, before idle Remotes.
    pub async fn wake_with_priority(&self, priority_budget: Duration) {
        let recoveries = self.shared.recoveries();
        wake_with_visible_priority(recoveries, &self.shared.visibility, priority_budget).await;
    }

    /// Checks every Remote followed, as the app comes to the front or the
    /// network path changes: each reached anew, its readers told to try now,
    /// and its connections asked something cheap within `deadline`, what
    /// does not answer given up and redialled at once.
    pub async fn check(&self, deadline: Duration) {
        let recoveries = self.shared.recoveries();
        if !recoveries.is_empty() {
            futures_util::future::join_all(recoveries.iter().map(|(_, recovery)| {
                recovery.trigger_and_wait(RecoveryTriggerKind::PathOrSuspect, deadline)
            }))
            .await;
            return;
        }
        let held = self.shared.reached();
        let redeemer = &self.shared.redeemer;
        futures_util::future::join_all(held.iter().map(|(name, transport, reach)| {
            reach::check(redeemer, name, transport, reach, deadline)
        }))
        .await;
    }

    /// Notes whether iOS has confirmed local network access is denied for
    /// Shaman: unreachable Remotes without a Relay login issue offer Settings
    /// when relevant, while reachable Remotes over Relays or other ways stay
    /// unaffected. Returns whether the effective restriction changed.
    pub fn set_local_network_denied(&self, denied: bool) -> bool {
        let prev = self
            .shared
            .local_network_denied
            .swap(denied, Ordering::AcqRel);
        if prev == denied {
            return false;
        }
        {
            let mut state = self.shared.lock();
            for followed in &mut state.remotes {
                followed.answered.local_network_denied = denied;
            }
        }
        self.shared.render();
        true
    }

    /// Notes whether the phone has a network path at all: without one
    /// nothing is dialled, and every Remote reads Unreachable at once until
    /// one is back and something it is asked answers.
    pub fn network_path(&self, has_path: bool) {
        self.shared.network.set(has_path);
        if !has_path {
            for (_, _, reach) in self.shared.reached() {
                reach.unreached(Unreached::NoNetwork);
            }
        }
    }

    /// Shows every Remote followed again as its record now says it lets this
    /// phone do, and as the phone stands at the Relays it is offered through.
    pub fn records_changed(&self) {
        let followed = self
            .shared
            .lock()
            .remotes
            .iter()
            .map(|followed| (followed.answered.name.clone(), followed.generation))
            .collect::<Vec<_>>();
        for (name, generation) in followed {
            let Some(stored) = self.shared.redeemer.stored_remote(&name).ok() else {
                continue;
            };
            let (local_only, relay_hint) = self.shared.ways_reading(&name);
            let mut may_resolve = None;
            self.shared.change(&name, generation, |answered| {
                let browsed = answered.allows(PeerCapability::FilesystemRead);
                answered.local_only = local_only;
                answered.relay_hint = relay_hint;
                answered.hear_grant(stored.remote.grant());
                may_resolve = Some(!browsed && answered.allows(PeerCapability::FilesystemRead));
            });
            // What was refused while it was not allowed is asked for now: its
            // catalog, which says when to ask for the rest, never stopped.
            if may_resolve == Some(true) {
                self.aim(Some(&name));
            }
        }
    }

    /// Tries the Remote `fingerprint` names again, as its slim row offers:
    /// checked as on a return to the front, answering once that has ended,
    /// with success where it answered and why where it did not. One the
    /// phone and it could no longer work together across is asked something
    /// cheap besides, failing as it is refused while that still holds.
    pub async fn try_again(&self, fingerprint: &str, deadline: Duration) -> Result<(), ActError> {
        let held = {
            let state = self.shared.lock();
            let origin_named = state.remotes.len() > 1;
            state
                .remotes
                .iter()
                .find(|followed| followed.answered.fingerprint == fingerprint)
                .map(|followed| {
                    (
                        followed.answered.name.clone(),
                        followed.answered.access(origin_named),
                        followed.transport.clone(),
                        followed.reach.clone(),
                        followed.recovery.clone(),
                        followed.answered.behind.map(|_| followed.commands.clone()),
                    )
                })
        };
        let (name, access, transport, reach, recovery, behind) =
            held.ok_or_else(|| ActError::Gone {
                message: "This phone is no longer paired with that server".to_owned(),
            })?;
        if let Some(commands) = behind {
            // Told to try now, its catalog is read afresh, and stands as the
            // Remote answers it; asked within the deadline any try is.
            transport.say_try_now();
            return match tokio::time::timeout(deadline, commands.health()).await {
                Ok(answered) => answered
                    .map(|_| ())
                    .map_err(|error| failed(acts::worded(error, &access, None))),
                Err(_) => Err(ActError::Unreachable {
                    message: format!("{} did not answer in time", access.leading()),
                }),
            };
        }
        if !self.shared.network.has_path() {
            reach.unreached(Unreached::NoNetwork);
            return Err(ActError::Unreachable {
                message: "This phone has no network connection".to_owned(),
            });
        }
        // Explicit user retry bypasses any active retry backoff immediately
        // through the single coalesced per-remote recovery coordinator.
        let since = reach.noted();
        let answered = if let Some(recovery) = recovery {
            recovery
                .trigger_and_wait(RecoveryTriggerKind::ExplicitRetry, deadline)
                .await
                || reach.answers_after(since).await
        } else {
            let checked =
                reach::check(&self.shared.redeemer, &name, &transport, &reach, deadline).await;
            checked.answered > 0 || reach.answers_after(since).await
        };
        if answered {
            return Ok(());
        }
        Err(ActError::Unreachable {
            message: if self.shared.network.has_path() {
                format!("No way to {} answered", access.named())
            } else {
                "This phone has no network connection".to_owned()
            },
        })
    }

    /// Sets the Session `reference` names aside as done for now, or brings it
    /// back among the active, answering once its Server has.
    pub async fn settle(&self, reference: &str, settled: bool) -> Result<(), ActError> {
        let gone = || ActError::Gone {
            message: "That session is no longer listed".to_owned(),
        };
        let (fingerprint, session_id) = referenced(reference).ok_or_else(gone)?;
        let (commands, name, generation, marked, access) = {
            let state = self.shared.lock();
            let origin_named = state.remotes.len() > 1;
            let followed = state
                .remotes
                .iter()
                .find(|followed| followed.answered.fingerprint == fingerprint)
                .ok_or_else(gone)?;
            let listed = followed
                .answered
                .sessions
                .iter()
                .flatten()
                .find(|session| session.id() == session_id)
                .ok_or_else(gone)?;
            (
                followed.commands.clone(),
                followed.answered.name.clone(),
                followed.generation,
                listed.settled_at().is_some(),
                followed.answered.access(origin_named),
            )
        };
        let refused = |error| failed(acts::worded(error, &access, None));
        // A Session settled by being left alone is not marked so, so it is
        // marked first and brought back from that, which moves its last
        // activity to now: otherwise it would settle again at once.
        if !settled && !marked {
            commands
                .settle_session(session_id, true)
                .await
                .map_err(refused)?;
        }
        let summary = commands
            .settle_session(session_id, settled)
            .await
            .map_err(refused)?;
        self.shared.take_summary(&name, generation, summary);
        Ok(())
    }
}

impl Listings {
    /// Moves on each time what any Remote answered changes.
    pub fn moved(&self) -> watch::Receiver<u64> {
        self.shared.moved.subscribe()
    }

    /// The fingerprint of the Remote `name`, where it is held.
    pub fn fingerprint(&self, name: &str) -> Option<String> {
        self.shared
            .lock()
            .remotes
            .iter()
            .find(|followed| followed.answered.name == name)
            .map(|followed| followed.answered.fingerprint.clone())
    }

    /// Passive reachability and compatibility standing for `fingerprint` from
    /// what this Remote has already answered (never initiates network work).
    pub(crate) fn remote_reach_state(&self, fingerprint: &str) -> (bool, Option<String>) {
        self.shared
            .lock()
            .remotes
            .iter()
            .find(|followed| followed.answered.fingerprint == fingerprint)
            .map(|followed| {
                let unreachable = followed.answered.unreached.is_some();
                let behind_note = followed.answered.behind.map(|behind| match behind {
                    crate::behind::Behind::App => "Update this app".to_owned(),
                    crate::behind::Behind::Server => {
                        format!("Update Shaman on {}", followed.answered.name)
                    }
                });
                (unreachable, behind_note)
            })
            .unwrap_or((false, None))
    }

    /// Asks the Remote `name` again which Agent a new Session would get, as
    /// the Landing opens.
    pub fn ask_for_agent(&self, name: &str) {
        if let Some(followed) = self
            .shared
            .lock()
            .remotes
            .iter()
            .find(|followed| followed.answered.name == name)
        {
            followed.agent_wanted.notify_one();
        }
    }

    /// Asks every Remote followed for its Workspaces afresh, as the
    /// Workspace Picker opens: it shows what each last listed until each
    /// answers.
    pub fn ask_for_workspaces(&self) {
        let asked = self
            .shared
            .lock()
            .remotes
            .iter()
            .filter(|followed| followed.answered.reads())
            .map(Followed::machine)
            .collect::<Vec<_>>();
        for machine in asked {
            let shared = Arc::downgrade(&self.shared);
            self.shared.runtime.spawn(async move {
                if let Err(error) = list_workspaces(&shared, &machine).await {
                    let name = &machine.answered.name;
                    tracing::debug!("the workspaces of {name} were not listed: {error:#}");
                }
            });
        }
    }

    /// Asks `machine` for its Workspaces afresh, and takes what it lists.
    pub async fn list_workspaces(&self, machine: &Machine) -> anyhow::Result<()> {
        list_workspaces(&Arc::downgrade(&self.shared), machine).await
    }

    /// What the phone knows of the Remote whose key's fingerprint is
    /// `fingerprint`, where it follows it.
    pub fn machine(&self, fingerprint: &str) -> Option<Machine> {
        self.shared
            .lock()
            .remotes
            .iter()
            .find(|followed| followed.answered.fingerprint == fingerprint)
            .map(Followed::machine)
    }

    /// How the Remote whose key's fingerprint is `fingerprint` stands with
    /// this phone, as far as it last heard.
    pub fn status(&self, fingerprint: &str) -> RemoteStatus {
        if self.pairing_ended(fingerprint) {
            return RemoteStatus::Revoked;
        }
        self.shared
            .lock()
            .remotes
            .iter()
            .find(|followed| followed.answered.fingerprint == fingerprint)
            .map_or(RemoteStatus::Unavailable, |followed| {
                followed.answered.status()
            })
    }

    /// Which side was too old for the other as the Remote whose key's
    /// fingerprint is `fingerprint` last answered anything, where one was.
    pub fn behind(&self, fingerprint: &str) -> Option<Behind> {
        let state = self.shared.lock();
        let followed = state
            .remotes
            .iter()
            .find(|followed| followed.answered.fingerprint == fingerprint)?;
        // As it answered, which what is shown of it follows a moment after.
        *followed.reach.behind().borrow()
    }

    /// Whether the phone can speak with the Remote whose key's fingerprint is
    /// `fingerprint`, within reach or not, as far as it last answered.
    pub fn speaks(&self, fingerprint: &str) -> bool {
        self.machine(fingerprint).is_some()
            && !self.pairing_ended(fingerprint)
            && self.behind(fingerprint).is_none()
    }

    /// Asks the Remote whose key's fingerprint is `fingerprint`, one side
    /// having been too old for the other, how it stands now: within
    /// `deadline`, refused naming the side to update unless it answers as one
    /// the phone can speak with.
    pub async fn ask_again(&self, fingerprint: &str, deadline: Duration) -> Result<(), ActError> {
        let asked = {
            let state = self.shared.lock();
            state
                .remotes
                .iter()
                .find(|followed| followed.answered.fingerprint == fingerprint)
                .map(|followed| {
                    (
                        followed.machine(),
                        followed.transport.clone(),
                        followed.answered.access(state.remotes.len() > 1),
                    )
                })
        };
        let (machine, transport, access) = asked.ok_or_else(crate::remotes::gone)?;
        // Its catalog is read afresh too, and stands as the Remote answers it.
        transport.say_try_now();
        let refused = match tokio::time::timeout(deadline, machine.commands.health()).await {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(error)) => Some(error),
            Err(_) => None,
        };
        // Where it never answers, what it said last holds.
        let behind = refused
            .as_ref()
            .and_then(|error| error.downcast_ref::<SessionError>())
            .and_then(|refusal| Behind::of_code(refusal.code))
            .or(machine.answered.behind);
        Err(match (behind, refused) {
            (Some(behind), _) => ActError::Refused {
                message: behind.refusal(access.leading()),
            },
            (None, Some(error)) => failed(acts::worded(error, &access, None)),
            (None, None) => ActError::Unreachable {
                message: format!("{} did not answer in time", access.leading()),
            },
        })
    }

    /// The Repository a Landing standing in `workspace` of the Remote whose
    /// key's fingerprint is `fingerprint` leaves as it moves, where that is
    /// known by its URL: as the Remote says it now, or as it did when the
    /// Landing came to stand there, while it has said nothing since.
    pub fn repository(
        &self,
        fingerprint: &str,
        workspace: &LandingPlace,
    ) -> Option<RepositoryAddress> {
        let known = self.machine(fingerprint).map(|machine| {
            let answered = machine.answered;
            answered
                .resolved
                .iter()
                .map(|(_, resolved)| &resolved.workspace)
                .chain(answered.offered_workspaces())
                .filter(|known| RepositoryAddress::of(known).is_some())
                .cloned()
                .collect::<Vec<_>>()
        });
        repository_of(&workspace.workspace(), known.as_deref())
            .or_else(|| RepositoryAddress::parse(workspace.cloned_from.as_deref()?))
    }

    /// The Remotes a Landing standing at the one whose key's fingerprint is
    /// `standing`, or at none, may be moved among, `asking` being asked
    /// whether it can be; none where there is nothing to choose between.
    pub fn remotes_offered(
        &self,
        standing: Option<&str>,
        asking: Option<&str>,
    ) -> Option<crate::beginning::LandingRemotes> {
        let answered = self.shared.answered();
        let speaks = |remote: &Answered| {
            !self.pairing_ended(&remote.fingerprint) && speaks_with(remote.status())
        };
        let at = answered
            .iter()
            .find(|remote| Some(remote.fingerprint.as_str()) == standing);
        let chosen_between = answered.len() > 1
            && (answered.iter().filter(|remote| speaks(remote)).count() > 1
                || at.is_none_or(|at| !speaks(at)));
        chosen_between.then(|| crate::beginning::LandingRemotes::new(&answered, at, asking))
    }

    /// Holds that a Landing is up, until what it answers goes: it has a
    /// Remote resolve the Workspace it would begin in as it aims there, and
    /// once it goes no Remote resolves anything more for it.
    pub fn landing_up(&self) -> LandingUp {
        LandingUp {
            id: self.shared.counted.fetch_add(1, Ordering::Relaxed),
            listings: self.clone(),
        }
    }

    /// Has each Remote resolve the Workspace of each Landing up that aims at
    /// it, and nothing more: the one `asked` is told to resolve them again,
    /// as the Landing it names has just aimed there.
    fn aim(&self, asked: Option<&str>) {
        let state = self.shared.lock();
        for followed in &state.remotes {
            let mut wanted = state
                .aims
                .iter()
                .filter(|(_, name, _)| *name == followed.answered.name)
                .map(|(_, _, path)| path.clone())
                .collect::<Vec<_>>();
            wanted.sort();
            wanted.dedup();
            *followed
                .landing_paths
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = wanted;
            if asked == Some(followed.answered.name.as_str()) {
                followed.resolve_wanted.notify_one();
            }
        }
    }

    /// The Workspace Picker over every Remote followed, the Landing standing
    /// in the Workspace `standing` names, by its Remote's key's fingerprint
    /// and its identity there, searched for `query`.
    pub fn workspaces(
        &self,
        standing: Option<(&str, &WorkspaceId)>,
        query: &str,
    ) -> crate::picker::WorkspacePicker {
        let state = self.shared.lock();
        let answered = state
            .remotes
            .iter()
            .map(|followed| followed.answered.clone())
            .collect::<Vec<_>>();
        drop(state);
        crate::picker::present(&answered, standing, query)
    }

    /// What choosing the Workspace a row of the picker hands back as
    /// `reference` stands the Landing in: the Remote, by its key's
    /// fingerprint, and the Workspace. Refused where its Server cannot read
    /// it, and gone where its Remote, or the Workspace, is no longer offered.
    pub fn choosing(&self, reference: &str) -> Result<(String, LandingPlace), ActError> {
        let Scope::Workspace {
            fingerprint,
            workspace,
        } = Scope::of(reference)
        else {
            return Err(ActError::Invalid {
                message: "That is not a workspace".to_owned(),
            });
        };
        let state = self.shared.lock();
        let Some(remote) = state
            .remotes
            .iter()
            .map(|followed| &followed.answered)
            .find(|answered| answered.fingerprint == fingerprint)
        else {
            return Err(ActError::Gone {
                message: crate::frame::GONE_REMOTE.to_owned(),
            });
        };
        let Some(offered) = remote
            .offered_workspaces()
            .into_iter()
            .find(|offered| offered.id == workspace)
        else {
            return Err(ActError::Gone {
                message: "That workspace is no longer listed".to_owned(),
            });
        };
        if let Some(why) = offered.unavailable {
            return Err(ActError::Invalid {
                message: format!("Unavailable: {}", why.reason()),
            });
        }
        Ok((
            fingerprint,
            LandingPlace::of(offered, remote.paths.workspace_name(offered)),
        ))
    }

    /// What the listing knows of the Workspace `workspace` on the Remote
    /// `name`, as the Landing names it.
    pub fn landing(&self, name: &str, workspace: Option<&LandingPlace>) -> crate::beginning::Known {
        let state = self.shared.lock();
        let Some(remote) = state
            .remotes
            .iter()
            .map(|followed| &followed.answered)
            .find(|answered| answered.name == name)
        else {
            return crate::beginning::Known {
                origin_named: state.remotes.len() > 1,
                ..crate::beginning::Known::default()
            };
        };
        let origin_named = state.remotes.len() > 1;
        let listed = workspace.and_then(|workspace| {
            remote
                .offered_workspaces()
                .into_iter()
                .find(|offered| offered.id == workspace.id)
        });
        let access = remote.access(origin_named);
        crate::beginning::Known {
            glyph: listed.and_then(|listed| icon_glyph(listed.icon.as_deref())),
            description: listed
                .and_then(|listed| listed.description.as_ref())
                .map(|description| description.text.clone())
                .filter(|text| !text.trim().is_empty()),
            unreachable: remote.unreached.is_some(),
            behind: remote.behind,
            origin_named,
            agent: remote
                .agent
                .as_ref()
                .map(|agent| crate::beginning::agent_words(agent, &remote.providers, &access)),
            offer: crate::models::Offer::of(remote.agent.as_ref(), &remote.providers, &access),
            unread: remote.why_unreadable(origin_named),
            access,
            worktrees: crate::beginning::worktrees(
                listed,
                remote
                    .resolved
                    .iter()
                    .find(|(path, _)| Some(path) == workspace.map(|workspace| &workspace.path))
                    .map(|(_, resolved)| resolved),
            ),
        }
    }

    /// What opening the Session `reference` names reads it over, and what
    /// the listing knows of it now; none where its Remote is not held.
    pub fn opening(&self, reference: &str) -> Option<Opening> {
        let (fingerprint, session_id) = referenced(reference)?;
        let state = self.shared.lock();
        let origin_named = state.remotes.len() > 1;
        let followed = state
            .remotes
            .iter()
            .find(|followed| followed.answered.fingerprint == fingerprint)?;
        let remote = &followed.answered;
        let item = remote
            .sessions
            .iter()
            .flatten()
            .find(|session| session.id() == session_id);
        let summary = item.and_then(SessionListItem::readable);
        let snapshot_refresh = followed.recovery.as_ref().map_or_else(
            || followed.snapshot_refresh_fallback.subscribe(),
            RemoteRecovery::snapshot_refresh,
        );
        Some(Opening {
            session_id,
            commands: followed.commands.clone(),
            try_now: followed.transport.try_now(),
            standing: followed.reach.standing(),
            behind: followed.reach.behind(),
            snapshot_refresh,
            visibility: Arc::clone(&self.shared.visibility),
            recovery: followed.recovery.clone(),
            listed: Listed {
                remote: remote.name.clone(),
                origin: origin_named.then(|| remote.name.clone()),
                access: remote.access(origin_named),
                paths: remote.paths.clone(),
                title: item.map(title),
                workspace: item.and_then(SessionListItem::workspace).map(|workspace| {
                    (
                        workspace.path.clone(),
                        remote.paths.workspace_name(workspace),
                    )
                }),
                branch: summary
                    .and_then(|summary| summary.checkout_state.as_ref())
                    .and_then(checkout_state)
                    .map(|line| line.words),
                providers: remote.providers.clone(),
                checkouts: remote.checkouts.clone(),
            },
        })
    }
}

/// That a Landing is up, held for as long as it is.
pub(crate) struct LandingUp {
    id: u64,
    listings: Listings,
}

impl LandingUp {
    /// Has the Remote `name` resolve its Workspace at `path`, as this Landing
    /// would begin a Session there — as it opens, as it turns to that
    /// Workspace, and again as the Remote comes back — and no Remote resolve
    /// anything more for it elsewhere; or, given none, has no Remote resolve
    /// anything for it, as where it stands in no Workspace.
    pub fn aim(&self, at: Option<(&str, &Path)>) {
        {
            let mut state = self.listings.shared.lock();
            state.aims.retain(|(id, _, _)| *id != self.id);
            if let Some((name, path)) = at {
                state.aims.push((self.id, name.to_owned(), path.to_owned()));
            }
        }
        self.listings.aim(at.map(|(name, _)| name));
    }
}

impl Drop for LandingUp {
    fn drop(&mut self) {
        self.listings
            .shared
            .lock()
            .aims
            .retain(|(id, _, _)| *id != self.id);
        self.listings.aim(None);
    }
}

/// One window's view of the listing, while the window lives: its scope, its
/// search and how much of the shelf is up.
pub(crate) struct ListingView {
    id: u64,
    listings: Listings,
    shown: watch::Sender<Listing>,
}

impl ListingView {
    /// The listing as this window narrows it, now and on every change.
    pub fn listing(&self) -> watch::Receiver<Listing> {
        self.shown.subscribe()
    }

    /// Changes this view by `change`, and shows the listing again.
    fn change(&self, change: impl FnOnce(&mut View)) {
        {
            let mut state = self.listings.shared.lock();
            if let Some(view) = state.views.iter_mut().find(|view| view.id == self.id) {
                change(view);
            }
        }
        self.listings.shared.render();
    }

    pub fn toggle_settled(&self) {
        self.change(|view| view.shelf.state.toggle());
    }

    pub fn set_open_session(&self, open: Option<String>) {
        self.change(|view| view.shelf.open = open);
    }

    /// Brings up the next of the shelf's settled rows.
    pub fn show_more(&self) {
        self.change(|view| view.shelf.state.show_more());
    }

    /// Narrows the listing to the scope `reference` names, or to every
    /// Workspace where it names no Remote held.
    pub fn narrow(&self, reference: &str) {
        let answered = self.listings.shared.answered();
        self.change(|view| {
            view.narrowing.scope = Scope::of(reference).within(&answered, false);
            view.narrowing.unjudged = false;
        });
    }

    /// Narrows the listing to the scope `reference` names, as Swift kept it
    /// and hands it back after a cold start: held as it is while its Remote
    /// has yet to say what it offers, and every Workspace where it is gone.
    pub fn restore(&self, reference: &str) {
        self.change(|view| {
            view.narrowing.scope = Scope::of(reference);
            view.narrowing.unjudged = true;
        });
    }

    /// Searches the listing by Title for `query`, while the window lives;
    /// an empty one searches for nothing.
    pub fn search(&self, query: &str) {
        self.change(|view| query.clone_into(&mut view.narrowing.query));
    }
}

impl Drop for ListingView {
    fn drop(&mut self) {
        self.listings
            .shared
            .lock()
            .views
            .retain(|view| view.id != self.id);
    }
}

/// What opening a Session reads it over, and what the listing knows of it.
pub(crate) struct Opening {
    pub session_id: SessionId,
    pub commands: SessionCommands,
    pub try_now: TryNow,
    /// Connection standing of this Session's Remote (`Available`,
    /// `Interrupted`, `Reconnecting`, `Unreachable`), now and on every change.
    pub standing: watch::Receiver<ConnectionStanding>,
    /// The side too old for the other, where its Remote and the phone can no
    /// longer work together, now and on every change.
    pub behind: watch::Receiver<Option<Behind>>,
    /// Fired on genuine return / wake so visible Sessions refresh from fresh
    /// authoritative snapshots even if a surviving connection answered health.
    pub snapshot_refresh: watch::Receiver<u64>,
    /// Shared foreground/background tracker so dropped streams pause retries
    /// while backgrounded.
    pub visibility: Arc<DeviceVisibility>,
    /// Single per-remote recovery coordinator shared across windows.
    pub recovery: Option<RemoteRecovery>,
    pub listed: Listed,
}

/// What the listing knows of one Session, which its open screen is framed
/// by until the Session has been read, and as the listing moves after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listed {
    /// The name this phone knows the Session's Remote by.
    pub remote: String,
    /// The Remote, where the phone names Origins at all.
    pub origin: Option<String>,
    /// What its Remote lets this phone do.
    pub access: RemoteAccess,
    /// How its Remote spells and names its paths.
    pub paths: WorkspacePaths,
    /// Its Title, where it is listed.
    pub title: Option<String>,
    /// Its Workspace, by path and by name, where it is listed.
    pub workspace: Option<(std::path::PathBuf, String)>,
    /// Its Worktree's Checkout State, where it has one.
    pub branch: Option<String>,
    /// What its Remote's Model Catalog says of each Provider it hosts.
    pub providers: Providers,
    /// What its Remote last read of each Worktree its Session catalog
    /// represents, which a Session it does not list, as a Subagent's, is
    /// read its branch from.
    pub checkouts: Vec<CheckoutSummary>,
}

#[cfg(test)]
impl Listings {
    /// Holds `answered` as a Remote the listing follows, read by nothing.
    pub(crate) fn hold(&self, answered: Answered) {
        let transport = Arc::new(PairingTransport::new(
            self.shared.redeemer.clone(),
            answered.name.clone(),
        ));
        self.hold_over(answered, transport);
    }

    /// Holds `answered` as a Remote the listing follows, its Sessions asked
    /// and acted on over `over`.
    pub(crate) fn hold_over(&self, answered: Answered, over: Arc<dyn shaman_client::Transport>) {
        // The redeemer holds it too, as it holds every Remote followed.
        let stored = StoredRemote {
            remote: shaman_protocol::Remote {
                edit_revision: Default::default(),
                name: answered.name.clone(),
                fingerprint: answered.fingerprint.clone(),
                ways: Vec::new(),
                status: shaman_protocol::RemoteStatus::Available,
                icon: None,
                capabilities: answered
                    .grant
                    .as_ref()
                    .map(|grant| grant.capabilities().to_vec()),
                posture_ceiling: answered.grant.as_ref().map(PeerGrant::posture_ceiling),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: shaman_identity::Fingerprint::from_hex(&answered.fingerprint)
                .unwrap_or_else(|_| {
                    let mut bytes = [0u8; 32];
                    let src = answered.fingerprint.as_bytes();
                    let len = src.len().min(32);
                    bytes[..len].copy_from_slice(&src[..len]);
                    shaman_identity::Fingerprint::from_bytes(bytes)
                }),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: Default::default(),
        };
        self.shared
            .redeemer
            .change_remotes(|remotes| {
                remotes.push(stored);
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let transport = Arc::new(PairingTransport::new(
            self.shared.redeemer.clone(),
            answered.name.clone(),
        ));
        let reach = Reach::new(
            self.shared.runtime.clone(),
            self.shared.recovery_timings.reconnecting_after,
            self.shared.hold,
            self.shared.network.clone(),
        );
        let reaching = Arc::new(Reaching::new(
            over,
            reach.clone(),
            self.shared.network.clone(),
        ));
        self.shared.lock().remotes.push(Followed {
            answered,
            generation: 0,
            transport,
            reach,
            recovery: None,
            snapshot_refresh_fallback: watch::Sender::new(0),
            commands: SessionCommands::new(reaching, self.shared.timings),
            agent_wanted: Arc::new(Notify::new()),
            landing_paths: Arc::default(),
            resolve_wanted: Arc::new(Notify::new()),
            _readers: Readers(Vec::new()),
        });
        self.shared.render();
    }

    /// Lets go of the Remote `name`, as one removed is.
    pub(crate) fn release(&self, name: &str) {
        self.shared
            .lock()
            .remotes
            .retain(|followed| followed.answered.name != name);
        self.shared.render();
    }

    /// Has the redeemer hold the Remote `name` no more, ahead of the listing.
    pub(crate) fn forget_in_redeemer(&self, name: &str) {
        self.shared
            .redeemer
            .change_remotes(|remotes| {
                remotes.retain(|stored| stored.remote.name != name);
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{}", failure.message));
    }

    /// Changes what the Remote `name`, held by [`Self::hold`], last answered.
    pub(crate) fn answer(&self, name: &str, change: impl FnOnce(&mut Answered)) {
        self.shared.change(name, 0, change);
    }

    /// How many times the listing has been made.
    fn renders(&self) -> u64 {
        self.shared.renders.load(Ordering::Relaxed)
    }
}

impl Shared {
    /// The generation of the Pairing with the Remote whose key's fingerprint
    /// is `fingerprint` that it last ended by refusing this phone's key.
    fn ended_generation(&self, fingerprint: &str) -> Option<u64> {
        self.ended
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(fingerprint)
            .copied()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// What every Remote followed last answered.
    fn answered(&self) -> Vec<Answered> {
        self.lock()
            .remotes
            .iter()
            .map(|followed| followed.answered.clone())
            .collect()
    }

    /// The fingerprint and per-remote recovery coordinator of every followed
    /// Remote that has one.
    fn recoveries(&self) -> Vec<(String, RemoteRecovery)> {
        self.recoveries_where(|_| true)
    }

    fn recoveries_where(
        &self,
        include: impl Fn(&Followed) -> bool,
    ) -> Vec<(String, RemoteRecovery)> {
        self.lock()
            .remotes
            .iter()
            .filter(|remote| include(remote))
            .filter_map(|followed| {
                Some((
                    followed.answered.fingerprint.clone(),
                    followed.recovery.clone()?,
                ))
            })
            .collect()
    }

    /// The name, transport and reach of every Remote followed.
    fn reached(&self) -> Vec<(String, Arc<PairingTransport>, Reach)> {
        self.lock()
            .remotes
            .iter()
            .map(|followed| {
                (
                    followed.answered.name.clone(),
                    followed.transport.clone(),
                    followed.reach.clone(),
                )
            })
            .collect()
    }

    /// Whether every way the Remote `name` is dialled by is an address on
    /// the local network, and why a Relay it is offered through may keep it
    /// out of reach, as its record and this phone's Relays stand now.
    fn ways_reading(&self, name: &str) -> (bool, Option<RelayHint>) {
        let relays = self.redeemer.relays();
        self.redeemer
            .stored_remote(name)
            .map_or((false, None), |stored| {
                (
                    reach::only_local(&stored.remote.ways, |relay| {
                        relays.get().is_some_and(|relays| relays.chosen(relay))
                    }),
                    self.relays.hint(&stored.remote.ways),
                )
            })
    }

    /// Begins reading the Remote `stored`, which is reached anew as it is.
    fn read(self: &Arc<Self>, stored: &StoredRemote) -> Followed {
        let name = stored.remote.name.clone();
        let transport = Arc::new(PairingTransport::new(self.redeemer.clone(), name.clone()));
        let try_now = transport.try_now();
        let reach = Reach::new(
            self.runtime.clone(),
            self.recovery_timings.reconnecting_after,
            self.hold,
            self.network.clone(),
        );
        let reaching = Arc::new(Reaching::with_visibility(
            transport.clone(),
            reach.clone(),
            self.network.clone(),
            Arc::clone(&self.visibility),
        ));
        let is_remedy_blocked: Arc<dyn Fn() -> bool + Send + Sync> = {
            let weak = Arc::downgrade(self);
            let check_name = name.clone();
            Arc::new(move || {
                let Some(shared) = weak.upgrade() else {
                    return false;
                };
                let denied = shared.local_network_denied.load(Ordering::Acquire);
                let state = shared.lock();
                let Some(followed) = state.remotes.iter().find(|f| f.answered.name == check_name)
                else {
                    return false;
                };
                if followed.answered.behind.is_some() {
                    return true;
                }
                if denied && followed.answered.local_only {
                    return true;
                }
                drop(state);
                // As the phone stands at the Relays now. What the Remote's
                // row last showed is refreshed beside a login's retry, which
                // would be spent on a login already done.
                if shared.ways_reading(&check_name).1.is_some()
                    && let Ok(stored) = shared.redeemer.stored_remote(&check_name)
                {
                    let has_non_relay = stored.remote.ways.iter().any(|w| {
                        !matches!(
                            w,
                            shaman_protocol::Way::Relay(_) | shaman_protocol::Way::Unknown
                        )
                    });
                    if !has_non_relay {
                        return true;
                    }
                }
                false
            })
        };
        let wanted = Arc::new(Notify::new());
        let agent_wanted = Arc::new(Notify::new());
        let resolve_wanted = Arc::new(Notify::new());
        let recovery = RemoteRecovery::spawn(
            &self.runtime,
            RecoveryWorkerContext {
                relay_changes: self.relays.changes(),
                redeemer: self.redeemer.clone(),
                name: name.clone(),
                fingerprint: stored.remote.fingerprint.clone(),
                transport: transport.clone(),
                reach: reach.clone(),
                visibility: Arc::clone(&self.visibility),
                network: self.network.clone(),
                timings: self.recovery_timings,
                listing_wanted: wanted.clone(),
                is_remedy_blocked,
            },
        );
        let commands = SessionCommands::new(reaching, self.timings);
        let landing_paths: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
        let generation = stored.generation;
        reach.settle();
        let reading = self.runtime.spawn(follow_reach(
            Arc::downgrade(self),
            reach.reading(),
            reach.behind(),
            name.clone(),
            generation,
        ));
        let reader = self.runtime.spawn(follow_catalog(
            Arc::downgrade(self),
            commands.clone(),
            reach.clone(),
            transport.try_now(),
            Arc::clone(&self.visibility),
            Some(recovery.clone()),
            Remote {
                name: name.clone(),
                fingerprint: stored.remote.fingerprint.clone(),
                generation,
            },
            Wanted {
                listing: wanted.clone(),
                agent: agent_wanted.clone(),
                resolution: resolve_wanted.clone(),
            },
        ));
        let shared = Arc::downgrade(self);
        let agent_taker = name.clone();
        let health = commands.clone();
        let agent_asker = self.runtime.spawn(ask_when_wanted(
            agent_wanted.clone(),
            transport.try_now(),
            Some(commands.clone()),
            Arc::clone(&self.visibility),
            self.timings,
            move || {
                let health = health.clone();
                async move {
                    health
                        .health()
                        .await
                        .map(|health| health.new_session_agent())
                }
            },
            move |agent| {
                let Some(shared) = shared.upgrade() else {
                    return false;
                };
                shared.change(&agent_taker, generation, |answered| {
                    answered.agent = Some(agent);
                });
                true
            },
        ));
        let shared = Arc::downgrade(self);
        let resolution_taker = name.clone();
        let resolving = commands.clone();
        let resolved_paths = landing_paths.clone();
        let resolvable = Arc::downgrade(self);
        let resolved_on = name.clone();
        let resolver = self.runtime.spawn(ask_when_wanted(
            resolve_wanted.clone(),
            transport.try_now(),
            Some(commands.clone()),
            Arc::clone(&self.visibility),
            self.timings,
            move || {
                let commands = resolving.clone();
                // Nothing is asked of one that does not let its directories
                // be read, which it would only refuse.
                let browses = resolvable.upgrade().is_some_and(|shared| {
                    shared.allows(&resolved_on, PeerCapability::FilesystemRead)
                });
                let paths = if browses {
                    resolved_paths
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone()
                } else {
                    Vec::new()
                };
                async move {
                    // No Landing wants it any more, or the Remote does not
                    // allow it: nothing is asked.
                    if paths.is_empty() {
                        return Ok(None);
                    }
                    let mut resolved = Vec::new();
                    for path in paths {
                        let answered = commands
                            .resolve_workspace(ResolveWorkspaceRequest {
                                checkout_id: None,
                                remembered_execution_directory: None,
                                workspace_id: None,
                                base: None,
                                path: path.clone(),
                            })
                            .await;
                        match answered {
                            Ok(workspace) => resolved.push((path, workspace)),
                            // Refused, as a directory gone is: the Landing
                            // names what the listing says of it, and nothing
                            // more.
                            Err(error) if acts::refused(&error) => {
                                tracing::debug!("{} was not resolved: {error:#}", path.display());
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Ok(Some(resolved))
                }
            },
            move |resolved| {
                let Some(shared) = shared.upgrade() else {
                    return false;
                };
                if let Some(resolved) = resolved {
                    shared.change(&resolution_taker, generation, |answered| {
                        answered.resolved = resolved;
                    });
                }
                true
            },
        ));
        let shared = Arc::downgrade(self);
        let taker = name.clone();
        let fingerprint = stored.remote.fingerprint.clone();
        let asker = self.runtime.spawn(ask_for_listings(
            commands.clone(),
            try_now,
            Arc::clone(&self.visibility),
            wanted,
            name.clone(),
            move |sessions, asked| {
                let Some(shared) = shared.upgrade() else {
                    return false;
                };
                // A Session it no longer holds keeps no draft.
                shared.drafts.listed(
                    &fingerprint,
                    |session| sessions.iter().any(|listed| listed.id() == session),
                    asked,
                );
                shared.change(&taker, generation, |answered| {
                    answered.sessions = Some(sessions);
                });
                true
            },
        ));
        Followed {
            answered: Answered {
                name,
                fingerprint: stored.remote.fingerprint.clone(),
                grant: stored.remote.grant(),
                refused: None,
                paths: WorkspacePaths::default(),
                paths_heard: false,
                checkouts: Vec::new(),
                sessions: None,
                workspace_revision: None,
                workspaces: None,
                unreached: None,
                behind: None,
                local_only: false,
                local_network_denied: self.local_network_denied.load(Ordering::Acquire),
                relay_hint: None,
                agent: None,
                providers: UNCATALOGUED.clone(),
                resolved: Vec::new(),
            },
            generation,
            transport,
            reach,
            recovery: Some(recovery),
            snapshot_refresh_fallback: watch::Sender::new(0),
            commands,
            agent_wanted,
            landing_paths,
            resolve_wanted,
            _readers: Readers(vec![reading, reader, asker, agent_asker, resolver]),
        }
    }

    /// Whether the Remote `name` last said it allows `capability`.
    fn allows(&self, name: &str, capability: PeerCapability) -> bool {
        self.lock()
            .remotes
            .iter()
            .find(|followed| followed.answered.name == name)
            .is_some_and(|followed| followed.answered.allows(capability))
    }

    /// Changes what the Remote `name`, under the Pairing of `generation`,
    /// last answered by `change`, and shows the listing again.
    fn change(&self, name: &str, generation: u64, change: impl FnOnce(&mut Answered)) {
        {
            let mut state = self.lock();
            let Some(followed) = state.remotes.iter_mut().find(|followed| {
                followed.answered.name == name && followed.generation == generation
            }) else {
                return;
            };
            change(&mut followed.answered);
        }
        self.render();
    }

    /// Takes `summary` as what the Remote now holds of its Session.
    fn take_summary(&self, name: &str, generation: u64, summary: SessionSummary) {
        self.change(name, generation, |answered| {
            if let Some(listed) = answered
                .sessions
                .iter_mut()
                .flatten()
                .find(|listed| listed.id() == summary.session.id)
            {
                *listed = SessionListItem::Readable(Box::new(summary));
            }
        });
    }

    /// Shows the listing as every Remote last answered it.
    fn render(&self) {
        let moved = {
            let mut state = self.lock();
            let answered = state
                .remotes
                .iter()
                .map(|followed| followed.answered.clone())
                .collect::<Vec<_>>();
            let now = SessionTimestamp::now();
            // When a Session next settles is the same whatever narrows the
            // listing, and wanted only while a window shows it.
            let mut next = None;
            for view in &mut state.views {
                view.narrowing.judge(&answered);
                if view.shown.borrow().scope
                    != view.narrowing.effective_scope(&answered).reference()
                {
                    view.shelf.state.reset_depth();
                }
                let (listing, settling) = present(
                    &answered,
                    now,
                    &view.shelf,
                    self.settle_after,
                    &view.narrowing,
                );
                next = settling;
                view.shown.send_if_modified(|shown| {
                    let changed = *shown != listing;
                    *shown = listing;
                    changed
                });
            }
            let origin_named = answered.len() > 1;
            let pairings = Pairings(
                answered
                    .iter()
                    .map(|remote| Paired {
                        fingerprint: remote.fingerprint.clone(),
                        name: remote.name.clone(),
                        paths: remote.paths_heard.then(|| remote.paths.clone()),
                        answers: remote.unreached.is_none() && remote.behind.is_none(),
                        access: remote.access(origin_named),
                        providers: remote.providers.clone(),
                    })
                    .collect(),
            );
            self.pairings.send_if_modified(|held| {
                let changed = *held != pairings;
                *held = pairings;
                changed
            });
            self.renders.fetch_add(1, Ordering::Relaxed);
            self.moved.send_modify(|moved| *moved += 1);
            std::mem::replace(&mut state.next_settling, next) != next
        };
        if moved {
            self.settling.notify_one();
        }
    }
}

/// Shows the listing again each time a Session in it settles by being left
/// alone, which no Server says, as no Server keeps a timer for it.
async fn settle_when_left_alone(shared: Arc<Shared>) {
    loop {
        let next = shared.lock().next_settling;
        let left_alone = async {
            match next {
                Some(next) => {
                    let wait = next.0.saturating_sub(SessionTimestamp::now().0);
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = shared.settling.notified() => {}
            () = left_alone => shared.render(),
        }
    }
}

/// Shows the Remote `name`, under the Pairing of `generation`, as `reading`
/// says it reads, and as `behind` says whether it and the phone work
/// together, now and on every change.
async fn follow_reach(
    shared: Weak<Shared>,
    mut reading: watch::Receiver<Reading>,
    mut behind: watch::Receiver<Option<Behind>>,
    name: String,
    generation: u64,
) {
    loop {
        let unreached = *reading.borrow_and_update();
        let apart = *behind.borrow_and_update();
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let (local_only, relay_hint) = shared.ways_reading(&name);
        shared.change(&name, generation, |answered| {
            answered.unreached = unreached;
            answered.behind = apart;
            answered.local_only = local_only;
            answered.relay_hint = relay_hint;
        });
        drop(shared);
        let changed = tokio::select! {
            changed = reading.changed() => changed,
            changed = behind.changed() => changed,
        };
        if changed.is_err() {
            return;
        }
    }
}

/// What a Remote's catalog reader tells to ask the Remote again: for its
/// listing, for the Agent a new Session would get, and to resolve the
/// Landing's Workspace.
struct Wanted {
    listing: Arc<Notify>,
    agent: Arc<Notify>,
    resolution: Arc<Notify>,
}

/// The Remote a reader reads: by the name this phone knows it by, the key
/// it is known by, and the Pairing it is read under.
struct Remote {
    name: String,
    fingerprint: String,
    generation: u64,
}

/// Reads the Remote `remote`'s Session catalog, asking for its listing again
/// through `wanted` whenever anything it lists moves, and reaching the
/// Remote anew, through `reach`, whenever the stream drops. Where the Remote
/// refuses it as behind, or it refuses the Remote so, that stands in the
/// listing until the stream, opened again each time `try_now` says, is read
/// afresh. Where something at its address answers with a key other than the
/// one it was paired under, which ends no Pairing, the stream is opened again
/// on the readers' backoff, or at once when `try_now` says, until the Remote
/// answers there again. A change of a kind this build does not know is
/// passed over, and the Remote said to be newer.
#[allow(clippy::too_many_arguments)]
async fn follow_catalog(
    shared: Weak<Shared>,
    commands: SessionCommands,
    reach: Reach,
    mut try_now: TryNow,
    visibility: Arc<DeviceVisibility>,
    recovery: Option<RemoteRecovery>,
    remote: Remote,
    wanted: Wanted,
) {
    let Remote {
        name,
        fingerprint,
        generation,
    } = remote;
    let Wanted {
        listing: wanted,
        agent: agent_wanted,
        resolution: resolve_wanted,
    } = wanted;
    let (initial, max) = commands.recovery_backoff();
    let mut backoff = RecoveryBackoff::new(initial, max);
    let mut ever_reconciled = false;
    loop {
        let mut catalog = commands.subscribe_catalog();
        let mut refused = None;
        while let Some(event) = catalog.next().await {
            let paths = match event {
                // What it read of each Worktree, which the header of a
                // Session the listing does not carry is read from.
                SessionCatalogEvent::SessionCatalogReconciled(ref snapshot) => {
                    ever_reconciled = true;
                    let checkouts = snapshot.checkout_states.clone();
                    if let Some(shared) = shared.upgrade() {
                        shared.change(&name, generation, |answered| {
                            answered.checkouts = checkouts;
                            answered.refused = None;
                        });
                    }
                    backoff.reset();
                    wanted.notify_one();
                    agent_wanted.notify_one();
                    resolve_wanted.notify_one();
                    let SessionCatalogEvent::SessionCatalogReconciled(snapshot) = event else {
                        unreachable!("matched above");
                    };
                    Some(snapshot.workspace_paths)
                }
                // Reached, anew or for the first time: what a new Session
                // would get is asked again too, and the Remote works with
                // the phone, whatever it said before.
                // The Models moved, and with them what a new Session would
                // get: a cold catalog gives none.
                SessionCatalogEvent::ModelCatalog(models) => {
                    let Some(shared) = shared.upgrade() else {
                        return;
                    };
                    shared.change(&name, generation, |answered| {
                        answered.providers = Providers::of(models);
                    });
                    agent_wanted.notify_one();
                    None
                }
                SessionCatalogEvent::WorkspaceListing(listing) => {
                    let Some(shared) = shared.upgrade() else {
                        return;
                    };
                    shared.change(&name, generation, |answered| {
                        answered.take_workspaces(listing, true);
                    });
                    None
                }
                // The stream dropped: the Remote holds what it read while it
                // is reached anew (only while in foreground; no background
                // probes or retries). Only escalate to full per-remote
                // validation/replacement once the Remote has previously
                // answered, so an initial enrolment-only mock without a
                // catalog endpoint does not incur unsolicited `/health` probes.
                SessionCatalogEvent::Recovering(_) => {
                    if !visibility.is_backgrounded() {
                        let standing = *reach.standing().borrow();
                        if ever_reconciled || standing != ConnectionStanding::Available {
                            reach.begin_interruption();
                            if let Some(recovery) = &recovery {
                                recovery.trigger(RecoveryTriggerKind::PathOrSuspect);
                            }
                        } else {
                            reach.settle();
                        }
                    }
                    None
                }
                // The stream ended for good, which, for a side too old for
                // the other, is until that side is updated. What the refusal
                // says of the side is shown from what the transport found.
                // Refused for the Pairing's keys where the Remote did not
                // refuse this phone's, it was something else answering at
                // its address, which it may answer at again.
                SessionCatalogEvent::RemoteFailed { status, .. } => {
                    let Some(shared) = shared.upgrade() else {
                        return;
                    };
                    refused = match Behind::of_status(status) {
                        Some(_) => Some(Refused::Behind),
                        None if status == shaman_protocol::RemoteStatus::Revoked
                            && shared.ended_generation(&fingerprint) != Some(generation) =>
                        {
                            Some(Refused::OtherKey)
                        }
                        None => None,
                    };
                    None
                }
                // The Remote answers, and does not let this phone read its
                // Sessions: the stream stays, asking nothing until it does,
                // and what stands in their place says why.
                SessionCatalogEvent::RemoteForbidden(refusal) => {
                    let Some(shared) = shared.upgrade() else {
                        return;
                    };
                    shared.change(&name, generation, |answered| {
                        answered.refused = Some(refusal);
                    });
                    None
                }
                // The phone holds the Remote no longer, so the stream ends
                // and is not opened again: its Pairing has ended here.
                SessionCatalogEvent::RemoteRemoved => None,
                // Something a newer Server sends: said once.
                SessionCatalogEvent::ChangeSkipped => {
                    let Some(shared) = shared.upgrade() else {
                        return;
                    };
                    shared.notices.newer(&fingerprint);
                    None
                }
                // Nothing a row shows moves with these.
                SessionCatalogEvent::SkillCatalogUpdated(_)
                | SessionCatalogEvent::SessionUsageChanged(_)
                | SessionCatalogEvent::BranchPullRequestChanged(_)
                | SessionCatalogEvent::SessionLinkedPullRequestsChanged(_)
                | SessionCatalogEvent::RemoteRecovered => None,
                // A Worktree moved, which may be the main one the Landing
                // names.
                SessionCatalogEvent::CheckoutStateChanged(changed) => {
                    if let Some(shared) = shared.upgrade() {
                        shared.change(&name, generation, |answered| {
                            answered
                                .checkouts
                                .retain(|checkout| checkout.association.id != changed.checkout_id);
                            answered.checkouts.extend(changed.checkout_state);
                        });
                    }
                    wanted.notify_one();
                    resolve_wanted.notify_one();
                    None
                }
                SessionCatalogEvent::SessionCreated(_)
                | SessionCatalogEvent::SessionCatalogInvalidated { .. }
                | SessionCatalogEvent::SessionDeleted(_)
                | SessionCatalogEvent::SessionTitleChanged(_)
                | SessionCatalogEvent::SessionTitlePendingChanged(_)
                | SessionCatalogEvent::SessionLinkedIssuesChanged(_)
                | SessionCatalogEvent::SessionSettlementChanged(_)
                | SessionCatalogEvent::SessionWorkingChanged(_)
                | SessionCatalogEvent::SessionMonitoringChanged(_)
                | SessionCatalogEvent::SessionStandingInputsChanged(_)
                | SessionCatalogEvent::WorkspaceIconChanged(_)
                | SessionCatalogEvent::WorkspaceDescriptionChanged(_) => {
                    wanted.notify_one();
                    None
                }
            };
            if let Some(paths) = paths {
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                shared.change(&name, generation, |answered| {
                    answered.paths = paths;
                    answered.paths_heard = true;
                });
            }
        }
        // Refused for anything else, the Pairing has ended, or the reading
        // was let go.
        match refused {
            None => return,
            Some(Refused::Behind) => try_now.heard().await,
            Some(Refused::OtherKey) => {
                commands.wait_for_stream_reconnect().await;
                try_now.or_after(backoff.next()).await;
                commands.wait_for_stream_reconnect().await;
            }
        }
    }
}

/// Why a Remote's catalog stream was refused in a way it is opened again
/// after.
enum Refused {
    /// One side is too old for the other, until it is updated.
    Behind,
    /// Something other than the Remote answered at its address.
    OtherKey,
}

/// Asks a Remote something the Landing shows by `ask` — which Agent a
/// Session begun there with none would get, or how the Workspace it would
/// begin in resolves — each time `wanted` says, handing each answer to
/// `take` until it says nothing is left to take them. One that went
/// undelivered, or whose answer was lost, is asked again on the readers'
/// backoff, at once when the transport says to try now, or when it is wanted
/// again; one the Server refused is answered, and asked again only once it
/// is wanted again.
async fn ask_when_wanted<T, F>(
    wanted: Arc<Notify>,
    mut try_now: TryNow,
    reconnect: Option<SessionCommands>,
    visibility: Arc<DeviceVisibility>,
    timings: SessionCommandTimings,
    mut ask: impl FnMut() -> F,
    take: impl Fn(T) -> bool,
) where
    F: Future<Output = anyhow::Result<T>>,
{
    let mut backoff = RecoveryBackoff::new(
        timings.initial_recovery_backoff,
        timings.max_recovery_backoff,
    );
    let mut connection_replaced = reconnect
        .as_ref()
        .map(SessionCommands::connection_replaced)
        .unwrap_or_else(shaman_client::ConnectionChanges::never);
    let _ = connection_replaced.mark_current();
    loop {
        wanted.notified().await;
        loop {
            let answered = tokio::select! {
                biased;
                _ = connection_replaced.changed() => {
                    backoff.reset();
                    continue;
                }
                answered = ask() => answered,
            };
            match answered {
                Ok(agent) => {
                    backoff.reset();
                    if !take(agent) {
                        return;
                    }
                    break;
                }
                Err(error) if acts::refused(&error) => {
                    tracing::debug!("what the landing shows was refused: {error:#}");
                    backoff.reset();
                    break;
                }
                Err(error) => {
                    tracing::debug!("what the landing shows was not answered: {error:#}");
                    if let Some(ref commands) = reconnect {
                        commands.wait_for_stream_reconnect().await;
                    } else {
                        visibility.wait_foreground().await;
                    }
                    let retry_in = backoff.next();
                    tokio::select! {
                        () = wanted.notified() => {}
                        _ = connection_replaced.changed() => backoff.reset(),
                        _ = try_now.or_after(retry_in) => {}
                    }
                    if let Some(ref commands) = reconnect {
                        commands.wait_for_stream_reconnect().await;
                    } else {
                        visibility.wait_foreground().await;
                    }
                }
            }
        }
    }
}

/// Asks the Remote `name` for its listing each time `wanted` says, handing
/// each answer whole to `take`, with when it was asked, until it says
/// nothing is left to take them.
/// Asked again while an ask is under way, it asks once more after it; an ask
/// that is not answered is made again on the readers' backoff, or at once
/// when the transport says to try now or something more moves. One refused for
/// what this phone may not do there is made no more until its catalog, refused
/// alike, is read again and wants it.
async fn ask_for_listings(
    commands: SessionCommands,
    mut try_now: TryNow,
    _visibility: Arc<DeviceVisibility>,
    wanted: Arc<Notify>,
    name: String,
    take: impl Fn(Vec<SessionListItem>, std::time::Instant) -> bool,
) {
    let (initial, max) = commands.recovery_backoff();
    let mut backoff = RecoveryBackoff::new(initial, max);
    let mut connection_replaced = commands.connection_replaced();
    let _ = connection_replaced.mark_current();
    loop {
        wanted.notified().await;
        loop {
            let asked = std::time::Instant::now();
            let listed = tokio::select! {
                biased;
                _ = connection_replaced.changed() => {
                    backoff.reset();
                    continue;
                }
                listed = commands.list_sessions(None) => listed,
            };
            match listed {
                Ok(sessions) => {
                    backoff.reset();
                    if !take(sessions, asked) {
                        return;
                    }
                    break;
                }
                Err(error) if acts::forbidden(&error) => {
                    tracing::debug!("the listing of {name} is not allowed: {error:#}");
                    backoff.reset();
                    break;
                }
                Err(error) => {
                    tracing::debug!("the listing of {name} was not answered: {error:#}");
                    commands.wait_for_stream_reconnect().await;
                    let retry_in = backoff.next();
                    tokio::select! {
                        () = wanted.notified() => {}
                        _ = connection_replaced.changed() => backoff.reset(),
                        _ = try_now.or_after(retry_in) => {}
                    }
                    commands.wait_for_stream_reconnect().await;
                }
            }
        }
    }
}

/// An act's `error`, as the banner over the screen that asked says it, in the
/// words [`acts::worded`] had it say, where it had.
pub(crate) fn failed(error: anyhow::Error) -> ActError {
    if let Some(unreached) = error.downcast_ref::<NotReached>() {
        return ActError::Unreachable {
            message: unreached.to_string(),
        };
    }
    let Some(refusal) = error.downcast_ref::<SessionError>() else {
        return ActError::Refused {
            message: format!("{error:#}"),
        };
    };
    let message = refusal.message.clone();
    if refusal.peer_refusal().is_some() {
        return ActError::Forbidden { message };
    }
    if let Some(behind) = Behind::of_code(refusal.code) {
        return ActError::Refused {
            message: match error.downcast_ref::<acts::Apart>() {
                Some(apart) => apart.to_string(),
                None => behind.refusal("The server"),
            },
        };
    }
    match refusal.code {
        SessionErrorCode::PairingConnectionFailed | SessionErrorCode::ServerUnreachable => {
            ActError::Unreachable { message }
        }
        SessionErrorCode::SessionNotFound | SessionErrorCode::RemoteNotFound => {
            ActError::Gone { message }
        }
        _ => ActError::Refused { message },
    }
}

#[cfg(test)]
pub(crate) mod tests;
