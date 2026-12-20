//! The Remotes this phone is paired with, as the sheet of Servers, Relays and
//! This device lists them, and where the Outlook stands among them.
//!
//! The Remotes' records are the redeemer's, in `remotes.json`; the order they
//! were last turned toward is the thin Client's own, in its file. Each
//! Remote's ways are asked, each alone, whether they answer when the core
//! opens and when the Remote is paired, and one that did not is asked again
//! for as long as the sheet is up.
//!
//! Each window has an Outlook of its own, a [`WindowOutlook`]: it begins as
//! the phone was last turned, by any window, and goes its own way from there,
//! while the phone keeps the latest turn of any window in its file.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use shaman_client_model::{
    connectivity::{
        BACKUP_COST, BrowsingDiscoveryState, CHECK_MAX_CONCURRENT_DIRECT_ATTEMPTS,
        PAUSED_ACCESS_REMEDY, WRONG_PIN_ATTEMPT_MESSAGE,
    },
    identity_copy::describe_saved_identity,
    remote_access::{Barred, RemoteAccess},
};
use shaman_pairing::{Redeemer, StoredRemote, WayStanding, canonical_relay, relay::undiallable};
use shaman_protocol::{
    ActiveConnectionDetail, EMPTY_CONNECTIVITY_HISTORY_MESSAGE, Remote, RemoteConnectivitySnapshot,
    Way, format_elapsed_age,
};
use tokio::sync::watch;

use crate::{
    device::RememberedWorkspace,
    network_sharing::NetworkSharingInfo,
    relays::{self, LoginOffer, RelayRow, Relays, Standing},
};

/// The Servers and Relays sections of the sheet of Servers, Relays and This
/// device.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Servers {
    /// Each Remote, in the order it was paired.
    pub remotes: Vec<ServerRow>,
    /// Each Relay this phone holds a Login at, or is logging in at, in the
    /// order it was first logged in at.
    pub relays: Vec<RelayRow>,
    /// Passive LAN discovery state on this device (never exposes discovery
    /// material, never makes UDP claims, and never lists unpaired devices).
    pub discovery_status: String,
    /// Actionable local-network Settings remedy shown only when iOS has
    /// confirmed local network permission is denied.
    pub discovery_remedy: Option<String>,
}

/// Passive connection details, active overlapping connections, check age,
/// repeated fallback diagnostics, and bounded redacted history for a Remote
/// (ADR-0124, #1190). Never initiates network probes.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ServerConnectionDetails {
    /// Path currently carrying selected work (e.g. `"Direct · QUIC"`), or
    /// `None` when idle.
    pub selected_work_path: Option<String>,
    /// Active connections currently open for this remote, formatted via the
    /// shared [`ActiveConnectionDetail::label`] helper so overlapping counts
    /// and relay leg carriers stay consistent across every client.
    pub active_connections: Vec<String>,
    /// Whether more than one active connection exists (including same-kind
    /// overlapping connections).
    pub has_overlapping_connections: bool,
    /// Validated standby backup path, present only after end-to-end validation.
    pub validated_backup: Option<String>,
    /// Attempts currently in progress, separate from active connections.
    pub attempts: Vec<String>,
    /// Relative age of the last explicit connectivity check (e.g. `"just now"`,
    /// `"15s ago"`, without a leading `"Checked "` prefix so `LabeledContent`
    /// renders `"Last checked · just now"`). `None` when unchecked or expired.
    pub last_check_age: Option<String>,
    /// Typed diagnostic note (e.g. `"UDP didn't answer; preferring TCP for
    /// this destination on this network."`), never guessing why.
    pub diagnostic_note: Option<String>,
    /// Bounded memory-only redacted history entries (15 min TTL, 32/remote,
    /// 512 total; anonymous slots, elapsed ages, transitions, repeat counts,
    /// and reason categories).
    pub history_lines: Vec<String>,
    /// Core-owned message shown when no history transitions were recorded in
    /// the last 15 minutes.
    pub empty_history_message: String,
    /// Clipboard-safe redacted history copy.
    pub redacted_history_copy: String,
}

impl Default for ServerConnectionDetails {
    fn default() -> Self {
        Self {
            selected_work_path: None,
            active_connections: Vec::new(),
            has_overlapping_connections: false,
            validated_backup: None,
            attempts: Vec::new(),
            last_check_age: None,
            diagnostic_note: None,
            history_lines: Vec::new(),
            empty_history_message: EMPTY_CONNECTIVITY_HISTORY_MESSAGE.to_owned(),
            redacted_history_copy: RemoteConnectivitySnapshot::format_redacted_history_copy(&[]),
        }
    }
}

impl ServerConnectionDetails {
    fn from_snapshot(obs: &RemoteConnectivitySnapshot) -> Self {
        let selected_work_path = obs.selected_work_path.map(|path| path.label().to_owned());
        let active_connections = obs
            .connections
            .iter()
            .map(ActiveConnectionDetail::label)
            .collect();
        let has_overlapping_connections = obs.has_overlapping_connections();
        let validated_backup = obs.validated_backup.map(|path| {
            if path == shaman_protocol::ServingPathKind::RelayQuic {
                format!(
                    "{}. {BACKUP_COST} Low Data Mode turns it off.",
                    path.label()
                )
            } else {
                path.label().to_owned()
            }
        });
        let attempts = obs.attempts.iter().map(|a| a.label.clone()).collect();
        let last_check_age = obs.last_check_age_ms.map(format_elapsed_age);
        let diagnostic_note = obs.diagnostic_note();
        let history_lines = obs.history.iter().map(|e| e.format_line()).collect();
        let redacted_history_copy = obs.effective_redacted_history_copy();
        Self {
            selected_work_path,
            active_connections,
            has_overlapping_connections,
            validated_backup,
            attempts,
            last_check_age,
            diagnostic_note,
            history_lines,
            empty_history_message: EMPTY_CONNECTIVITY_HISTORY_MESSAGE.to_owned(),
            redacted_history_copy,
        }
    }
}

/// One Remote, as the sheet lists it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ServerRow {
    /// The Remote, as the core is handed it back to rename or remove it.
    pub remote: String,
    /// The name this phone knows it by.
    pub name: String,
    /// The fingerprint of its identity key, whole.
    pub fingerprint: String,
    /// What it lets this phone do, in a few words, as it last said: "Full",
    /// "Operate · routine", "Paused". None where its Shaman is too old to say.
    pub access: Option<String>,
    /// Actionable remedy when access is paused on the serving server, kept
    /// separate from connection reachability.
    pub access_remedy: Option<String>,
    /// True while an explicit bounded Check connectivity request is in flight
    /// for this Remote (coalesced across windows).
    pub checking: bool,
    /// Attempt-scoped wrong-pin guidance when a way answered with a different
    /// server identity pin; never calls the saved pairing revoked.
    pub wrong_pin_note: Option<String>,
    /// Passive connection details, active paths, check age, diagnostics, and
    /// bounded redacted history (ADR-0124, #1190).
    pub connection: ServerConnectionDetails,
    /// Its ways, in the order they are dialled in.
    pub ways: Vec<WayRow>,
    /// What removing it asks before it is done.
    pub removal: String,
    /// Authenticated algorithm saved for this server (e.g. `"ML-DSA-87"`),
    /// omitted when unknown or absent.
    pub identity_algorithm: Option<String>,
    /// Saved storage claim attributed to the server (e.g. `"This machine
    /// reports keeping its key in hardware."`), or `"Update Shaman on this
    /// machine to recognise this identity."` when unknown. Kept offline; never
    /// updated by a failed attempt.
    pub identity_storage_claim: Option<String>,
    /// True when the saved identity uses an unrecognised format, strategy, or
    /// algorithm.
    pub identity_unknown: bool,
    /// Granted `network:read` access, local sharing choice, confirmed
    /// effective status, and any pending offline withdrawal warning (#1294).
    pub network_sharing: NetworkSharingInfo,
}

/// One way of a Remote, and how it stood when it was last asked.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct WayRow {
    /// The way as it reads: a direct way's address, or a Relay's.
    pub address: String,
    pub state: WayState,
    /// The state in words; none while it is being asked.
    pub words: String,
    /// The offer to log in at a Relay way's Relay, where this phone's Login
    /// there needs one.
    pub login: Option<LoginOffer>,
}

/// How a way of a Remote stood when it was last asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum WayState {
    /// Passive default before the user runs Check connectivity or after a
    /// network, pairing, or way change expired earlier check results.
    NotChecked,
    /// Explicit bounded Check connectivity is currently running.
    Checking,
    Answering,
    NotAnswering,
    /// An endpoint answered TLS with a different server identity pin; this
    /// attempt failed alone without revoking the saved pairing.
    WrongPin,
    /// A Relay way at a Relay this phone holds no Login at that stands,
    /// which it does not dial.
    LoginNeeded,
    /// A Relay way at a Relay where this phone's Login stands under another
    /// Account than the Remote's, so the Relay will not join the two.
    OtherAccount,
}

impl WayState {
    fn words(self) -> &'static str {
        match self {
            Self::NotChecked => "not checked",
            Self::Checking => "",
            Self::Answering => "answering",
            Self::NotAnswering => "not answering",
            Self::WrongPin => "wrong server identity",
            Self::LoginNeeded => "login needed",
            Self::OtherAccount => "under another account",
        }
    }
}

impl From<WayStanding> for WayState {
    fn from(standing: WayStanding) -> Self {
        match standing {
            WayStanding::Answering => Self::Answering,
            WayStanding::NotAnswering => Self::NotAnswering,
            WayStanding::WrongPin => Self::WrongPin,
            WayStanding::NotDialled => Self::LoginNeeded,
        }
    }
}

/// Where the Outlook stands: always at a Remote, the one last turned toward,
/// and nowhere while the phone holds none, when the app offers pairing alone.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Outlook {
    Nowhere,
    Remote {
        /// The name this phone knows the Remote by.
        name: String,
        /// Where a Session begun now would begin, or that none may there.
        begins_in: BeginsIn,
    },
}

/// Where a Session begun now would begin, as the bottom bar says it: what
/// leads, over where, which is kept to one line however long, and the two as
/// one sentence, as it is spoken.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct BeginsIn {
    pub lead: String,
    pub place: String,
    pub said: String,
    /// Whether any Remote held lets this phone begin a Session, so the
    /// new-session screen is worth opening: where the Outlook's does not, it
    /// says why, and offers the others' Workspaces.
    pub can_begin: bool,
}

impl BeginsIn {
    /// New Sessions beginning in the Remote `remote`, in its Workspace
    /// `workspace` where one is remembered for it.
    pub fn remote(remote: &str, workspace: Option<&str>) -> Self {
        let lead = "New sessions begin in";
        let place = match workspace {
            Some(workspace) => format!("{remote} · {workspace}"),
            None => remote.to_owned(),
        };
        Self {
            lead: lead.to_owned(),
            said: format!("{lead} {place}"),
            place,
            can_begin: true,
        }
    }

    /// No Session beginning on the Remote `remote`, which `tag` says why of,
    /// as its Grant last said, though one may elsewhere where `can_begin`.
    fn nowhere_on(remote: &str, tag: Option<&str>, can_begin: bool) -> Self {
        let lead = "No new sessions on";
        let place = std::iter::once(remote)
            .chain(tag)
            .collect::<Vec<_>>()
            .join(" · ");
        Self {
            lead: lead.to_owned(),
            said: format!("{lead} {place}"),
            place,
            can_begin,
        }
    }
}

/// Where the Outlook has been turned: the Remotes in the order last turned
/// toward, and the Workspace last turned toward on each.
#[derive(Clone, Default)]
struct Turned {
    order: Vec<String>,
    workspaces: BTreeMap<String, RememberedWorkspace>,
}

impl Turned {
    /// The Remote `remote` first among those turned toward, and `workspace`
    /// remembered for it where one is given.
    fn turn(&mut self, remote: &str, workspace: Option<RememberedWorkspace>) {
        self.order.retain(|held| held != remote);
        self.order.insert(0, remote.to_owned());
        if let Some(workspace) = workspace {
            self.workspaces.insert(remote.to_owned(), workspace);
        }
    }

    /// What was remembered of the Remote `from` remembered of `to`.
    fn rename(&mut self, from: &str, to: &str) {
        for turned in &mut self.order {
            if turned == from {
                to.clone_into(turned);
            }
        }
        if let Some(workspace) = self.workspaces.remove(from) {
            self.workspaces.insert(to.to_owned(), workspace);
        }
    }

    fn forget(&mut self, remote: &str) {
        self.order.retain(|turned| turned != remote);
        self.workspaces.remove(remote);
    }
}

/// Where one window's Outlook stands, while the window lives.
pub(crate) struct WindowOutlook {
    /// Where this window has been turned, begun as the phone was.
    turned: Mutex<Turned>,
    /// How many of its turns the phone has yet to keep; see [`Unkept`].
    unkept: AtomicUsize,
    shown: watch::Sender<Outlook>,
}

/// A window's turn the phone has yet to keep. While one stands, whatever else
/// shows the windows again leaves this one showing where it stood, so that
/// what shows is there the next run; let go of as the turn is kept.
pub(crate) struct Unkept(Arc<WindowOutlook>);

impl Unkept {
    fn of(window: &Arc<WindowOutlook>) -> Self {
        window.unkept.fetch_add(1, Ordering::SeqCst);
        Self(window.clone())
    }
}

impl Drop for Unkept {
    fn drop(&mut self) {
        self.0.unkept.fetch_sub(1, Ordering::SeqCst);
    }
}

impl WindowOutlook {
    /// Where this window's Outlook stands, now and on every change.
    pub fn outlook(&self) -> watch::Receiver<Outlook> {
        self.shown.subscribe()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Turned> {
        self.turned
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// What the scene keeps of where a window's Outlook stands: its Remote by
/// the fingerprint of its key, which outlasts a rename, and the Workspace it
/// stands in there, where it stands in one.
#[derive(serde::Serialize, serde::Deserialize)]
struct KeptOutlook {
    remote: String,
    workspace: Option<RememberedWorkspace>,
}

/// How each way of one Remote stood when last asked.
type Standings = Vec<(Way, WayStanding)>;

/// Coalesced in-flight connectivity check completion channels keyed by
/// `(Remote name, pairing generation)`.
///
/// Using a `watch::Receiver<bool>` (initialized to `false`, flipped to `true`
/// on completion or dropped on guard exit) prevents missed-notification
/// deadlocks if the leader completes between releasing the mutex and awaiting.
type InFlightChecks = Arc<Mutex<HashMap<(String, u64), watch::Receiver<bool>>>>;

/// What was last shown of how one Remote's ways stood.
#[derive(Clone, Debug, PartialEq)]
struct Asked {
    /// The generation of the Pairing asked.
    generation: u64,
    /// Which asking it was, of all the core's, counted up from the first.
    asking: u64,
    /// How each way stood, until they are asked again afresh.
    standings: Option<Standings>,
}

/// Shows `standings`, which the asking `asking` of the Pairing `generation`
/// with the Remote `name` found, where nothing a later asking of that
/// Pairing found is shown already, nor were they forgotten after it began:
/// answering whether it is shown. An asking that ends after one begun later
/// is not the last word.
fn land(
    shown: &mut HashMap<String, Asked>,
    name: &str,
    generation: u64,
    asking: u64,
    standings: Standings,
) -> bool {
    if shown
        .get(name)
        .is_some_and(|asked| asked.generation == generation && asked.asking >= asking)
    {
        return false;
    }
    shown.insert(
        name.to_owned(),
        Asked {
            generation,
            asking,
            standings: Some(standings),
        },
    );
    true
}

/// The Remotes as the core shows them, kept up as they change.
#[derive(Clone)]
pub(crate) struct Remotes {
    redeemer: Redeemer,
    relays: Relays,
    servers: watch::Sender<Servers>,
    /// How each Remote's ways stood when last asked, by the Remote's name,
    /// with the generation of the Pairing asked: shown only while that
    /// Pairing stands.
    standings: Arc<Mutex<HashMap<String, Asked>>>,
    /// How many times the core has asked a Remote's ways, so what each
    /// asking found is shown only where no later one's is.
    askings: Arc<AtomicU64>,
    /// In-flight explicit Check connectivity runs keyed by `(Remote name,
    /// pairing generation)` so concurrent checks for the same pairing coalesce
    /// across windows while a replaced pairing starts its own check cleanly.
    in_flight: InFlightChecks,
    /// Passive LAN discovery state rendered in `Servers`.
    discovery: Arc<Mutex<BrowsingDiscoveryState>>,
    /// The Remotes, by name, in the order last turned toward by any window,
    /// as last shown: where a new window's Outlook begins, and where one
    /// stands that no Remote it was turned toward is held for.
    turned: Arc<Mutex<Turned>>,
    /// Every window's Outlook, shown again whenever the Remotes are.
    windows: Arc<Mutex<Vec<Weak<WindowOutlook>>>>,
}

impl Remotes {
    /// The Remotes `redeemer` holds, a new window's Outlook standing at the
    /// first of `turned` it holds, in the Workspace `workspaces` remembers for
    /// it.
    pub fn new(
        redeemer: Redeemer,
        relays: Relays,
        turned: &[String],
        workspaces: &BTreeMap<String, RememberedWorkspace>,
    ) -> Self {
        let initial_discovery = BrowsingDiscoveryState::Idle;
        let remotes = Self {
            redeemer,
            relays,
            servers: watch::Sender::new(Servers {
                remotes: Vec::new(),
                relays: Vec::new(),
                discovery_status: initial_discovery.words().to_owned(),
                discovery_remedy: initial_discovery.remedy().map(str::to_owned),
            }),
            standings: Arc::default(),
            askings: Arc::default(),
            in_flight: Arc::default(),
            discovery: Arc::new(Mutex::new(initial_discovery)),
            turned: Arc::default(),
            windows: Arc::default(),
        };
        remotes.show(turned, workspaces);
        remotes
    }

    /// Updates the passive LAN discovery state rendered in [`Servers`].
    pub fn set_discovery_state(&self, state: BrowsingDiscoveryState) {
        {
            let mut held = self
                .discovery
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            *held = state;
        }
        self.refresh();
    }

    pub fn servers(&self) -> watch::Receiver<Servers> {
        self.servers.subscribe()
    }

    /// The Outlook of a window made now, standing where the phone was last
    /// turned by any window, and turned by that window alone from then on.
    pub fn window(&self) -> Arc<WindowOutlook> {
        let phone = self.lock_turned();
        let window = Arc::new(WindowOutlook {
            turned: Mutex::new(phone.clone()),
            unkept: AtomicUsize::new(0),
            shown: watch::Sender::new(Outlook::Nowhere),
        });
        Self::show_window(&self.held(), &phone, &window);
        let mut windows = self.lock_windows();
        windows.retain(|window| window.strong_count() > 0);
        windows.push(Arc::downgrade(&window));
        window
    }

    fn lock_turned(&self) -> std::sync::MutexGuard<'_, Turned> {
        self.turned
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn lock_windows(&self) -> std::sync::MutexGuard<'_, Vec<Weak<WindowOutlook>>> {
        self.windows
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Every window's Outlook that lives.
    fn windows(&self) -> Vec<Arc<WindowOutlook>> {
        self.lock_windows()
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }

    /// The names of the Remotes held, in the order paired.
    pub fn names(&self) -> Vec<String> {
        self.held()
            .into_iter()
            .map(|stored| stored.remote.name)
            .collect()
    }

    /// The Remotes held, in the order paired: those whose Pairing is made,
    /// and not one a pairing under way has yet to see committed.
    pub fn held(&self) -> Vec<StoredRemote> {
        self.redeemer
            .records()
            .into_iter()
            .filter(|stored| !stored.uncommitted)
            .collect()
    }

    /// Shows the Remotes as they are held now, the phone's order turned
    /// toward as `turned` says, in the Workspaces `workspaces` remembers;
    /// whatever shows them again shows them by these until they are shown by
    /// others. Each window's Outlook is shown again, by its own turns first.
    pub fn show(&self, turned: &[String], workspaces: &BTreeMap<String, RememberedWorkspace>) {
        let mut shown = self.lock_turned();
        turned.clone_into(&mut shown.order);
        workspaces.clone_into(&mut shown.workspaces);
        self.render(&shown);
    }

    /// Shows the Remotes as they are held now, and each window's Outlook by
    /// the orders last shown.
    pub fn refresh(&self) {
        let shown = self.lock_turned();
        self.render(&shown);
    }

    /// Where `window`'s Outlook stands: the Remote, by name, and the
    /// Workspace remembered for it, where one is; none while the phone holds
    /// no Remote.
    pub fn standing(
        &self,
        window: &WindowOutlook,
    ) -> Option<(String, Option<RememberedWorkspace>)> {
        let phone = self.lock_turned();
        Self::stands(&self.held(), &window.lock(), &phone)
    }

    /// Where the phone was last turned, by any window, among the Remotes held:
    /// where a new window's Outlook would stand.
    pub fn phone_outlook(&self) -> Outlook {
        let phone = self.lock_turned();
        let held = self.held();
        Self::outlook_of(&held, Self::stands(&held, &phone, &phone))
    }

    /// The Outlook standing at `standing` among the Remotes `held`, or
    /// nowhere.
    fn outlook_of(
        held: &[StoredRemote],
        standing: Option<(String, Option<RememberedWorkspace>)>,
    ) -> Outlook {
        let begins = |stored: &StoredRemote| RemoteAccess::of(&stored.remote).operates();
        standing.map_or(Outlook::Nowhere, |(name, workspace)| {
            let withholding = held
                .iter()
                .find(|stored| stored.remote.name == name && !begins(stored));
            Outlook::Remote {
                begins_in: match withholding {
                    Some(stored) => BeginsIn::nowhere_on(
                        &name,
                        RemoteAccess::of(&stored.remote).tag().as_deref(),
                        held.iter().any(begins),
                    ),
                    None => BeginsIn::remote(
                        &name,
                        workspace.as_ref().map(|workspace| workspace.name.as_str()),
                    ),
                },
                name,
            }
        })
    }

    /// Where a window's Outlook stands among the Remotes `held`: at the first
    /// of its own turns held, or else of the phone's, or else at the first
    /// Remote paired; in the Workspace it remembers there, which is its own,
    /// begun as the phone's when the window was made.
    fn stands(
        held: &[StoredRemote],
        own: &Turned,
        phone: &Turned,
    ) -> Option<(String, Option<RememberedWorkspace>)> {
        let name = own
            .order
            .iter()
            .chain(&phone.order)
            .find(|name| held.iter().any(|stored| &stored.remote.name == *name))
            .or_else(|| held.first().map(|stored| &stored.remote.name))?;
        Some((name.clone(), own.workspaces.get(name).cloned()))
    }

    /// Turns `window`'s Outlook toward the Remote `remote`, and toward its
    /// Workspace `workspace` where one is given, which this window remembers
    /// for it; given none, the one it remembers stays. Answers the Workspace
    /// it now stands in there, which the phone is to keep as its latest
    /// turn, and what says it has yet to: the turn is shown once that is let
    /// go of, as it is kept, so what shows is kept.
    pub fn turn(
        &self,
        window: &Arc<WindowOutlook>,
        remote: &str,
        workspace: Option<RememberedWorkspace>,
    ) -> (Option<RememberedWorkspace>, Unkept) {
        let mut own = window.lock();
        let unkept = Unkept::of(window);
        own.turn(remote, workspace);
        (own.workspaces.get(remote).cloned(), unkept)
    }

    /// What the scene keeps of where `window`'s Outlook stands now, the
    /// Remote by its key and the Workspace by its path and name, as a plain
    /// string Swift hands back unread after a cold start; none while the
    /// phone holds no Remote.
    pub fn kept(&self, window: &WindowOutlook) -> Option<String> {
        let held = self.held();
        let (name, workspace) = {
            let phone = self.lock_turned();
            Self::stands(&held, &window.lock(), &phone)?
        };
        let remote = held
            .into_iter()
            .find(|stored| stored.remote.name == name)?
            .remote
            .fingerprint;
        serde_json::to_string(&KeptOutlook { remote, workspace }).ok()
    }

    /// Turns `window`'s Outlook back to where `kept`, what the scene kept of
    /// it, says it stood: toward its Remote, in its Workspace or in none,
    /// keeping nothing as the phone's latest turn. One whose Remote is no
    /// longer held, or that this build cannot read, turns nothing, so the
    /// window stands where a new one begins, at the Remote the phone was
    /// most recently turned toward that is still held. Answers the
    /// fingerprint of the Remote's key `kept` names, held or not, where it
    /// can be read.
    pub fn restore(&self, window: &WindowOutlook, kept: &str) -> Option<String> {
        let kept = serde_json::from_str::<KeptOutlook>(kept).ok()?;
        let Some(stored) = self
            .held()
            .into_iter()
            .find(|stored| stored.remote.fingerprint == kept.remote)
        else {
            return Some(kept.remote);
        };
        {
            let name = stored.remote.name;
            let mut own = window.lock();
            own.turn(&name, None);
            match kept.workspace {
                Some(workspace) => own.workspaces.insert(name, workspace),
                None => own.workspaces.remove(&name),
            };
        }
        self.refresh();
        Some(kept.remote)
    }

    /// Turns `window`'s Outlook toward the Remote of the Session `listed`
    /// speaks of. Its Workspace becomes the one remembered for that Remote,
    /// or, only where none is, the Session's own. Answers the Remote and what
    /// [`Self::turn`] does.
    pub fn turn_toward(
        &self,
        window: &Arc<WindowOutlook>,
        listed: &crate::listing::Listed,
    ) -> (String, Option<RememberedWorkspace>, Unkept) {
        let remembered = window.lock().workspaces.contains_key(&listed.remote);
        let workspace = listed
            .workspace
            .as_ref()
            .filter(|_| !remembered)
            .map(|(path, name)| RememberedWorkspace {
                path: path.clone(),
                name: name.clone(),
            });
        let (standing, unkept) = self.turn(window, &listed.remote, workspace);
        (listed.remote.clone(), standing, unkept)
    }

    /// Remembers whatever each window remembered of the Remote `from` of
    /// the Remote `to`, which is what it is called now.
    pub fn rename_turned(&self, from: &str, to: &str) {
        for window in self.windows() {
            window.lock().rename(from, to);
        }
    }

    /// Has every window forget whatever it remembered of the Remote `name`,
    /// whose Pairing has ended: a window whose Outlook stood there turns to
    /// the Remote the phone was most recently turned toward that is still
    /// held, which the phone's order, forgotten there already, stands at.
    pub fn forget_turned(&self, name: &str) {
        let phone = self.lock_turned();
        let held = self.held();
        let is_held = |turned: &&String| held.iter().any(|stored| stored.remote.name == **turned);
        let latest = phone.order.iter().find(is_held).cloned();
        for window in self.windows() {
            let mut own = window.lock();
            let stood = own
                .order
                .iter()
                .find(|turned| *turned == name || is_held(turned))
                .is_some_and(|turned| turned == name);
            own.forget(name);
            if stood && let Some(latest) = &latest {
                own.order.retain(|turned| turned != latest);
                own.order.insert(0, latest.clone());
            }
        }
        self.render(&phone);
    }

    /// Shows `window`'s Outlook as the Remotes `held` and the phone's order
    /// `phone` stand. A window that stands at no Remote of its own turns
    /// comes to stand at one as a new window would, and stands there from
    /// then on, whatever another window turns toward after. One turned where
    /// the phone has yet to keep goes on showing where it stood, unless that
    /// Remote is no longer held.
    fn show_window(held: &[StoredRemote], phone: &Turned, window: &WindowOutlook) {
        let standing = {
            let mut own = window.lock();
            let standing = Self::stands(held, &own, phone);
            if let Some((name, _)) = &standing
                && !own.order.contains(name)
            {
                let workspace = phone.workspaces.get(name).cloned();
                own.order.insert(0, name.clone());
                if let Some(workspace) = workspace {
                    own.workspaces.entry(name.clone()).or_insert(workspace);
                }
            }
            Self::stands(held, &own, phone)
        };
        let outlook = Self::outlook_of(held, standing);
        window.shown.send_if_modified(|shown| {
            let stands = matches!(
                shown,
                Outlook::Remote { name, .. } if held.iter().any(|stored| stored.remote.name == *name)
            );
            if stands && window.unkept.load(Ordering::SeqCst) > 0 {
                return false;
            }
            let changed = *shown != outlook;
            *shown = outlook;
            changed
        });
    }

    /// Shows the Remotes as they are held now, and each window's Outlook by
    /// `turned`, the phone's: done holding the order shown, so no showing by
    /// an older order lands after one by a newer.
    fn render(&self, turned: &Turned) {
        let held = self.held();
        for window in self.windows() {
            Self::show_window(&held, turned, &window);
        }
        let standings = self
            .standings
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let checking_keys: std::collections::HashSet<(String, u64)> = self
            .in_flight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .keys()
            .cloned()
            .collect();
        let discovery = *self
            .discovery
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let servers = Servers {
            remotes: held
                .iter()
                .map(|stored| {
                    let asked = standings
                        .get(&stored.remote.name)
                        .filter(|asked| asked.generation == stored.generation)
                        .and_then(|asked| asked.standings.as_ref());
                    let checking =
                        checking_keys.contains(&(stored.remote.name.clone(), stored.generation));
                    let snapshot = self.redeemer.connectivity_snapshot(&stored.remote.name);
                    row(&stored.remote, asked, checking, &snapshot, &self.relays)
                })
                .collect(),
            relays: self.relays.rows(),
            discovery_status: discovery.words().to_owned(),
            discovery_remedy: discovery.remedy().map(str::to_owned),
        };
        self.servers.send_if_modified(|shown| {
            let changed = *shown != servers;
            *shown = servers;
            changed
        });
    }

    /// Runs an explicit, bounded, coalesced connectivity check for `name`
    /// (Spec #1168 Phase 1, ADR-0124, #1176).
    ///
    /// Concurrent callers for the same Remote await the single in-flight check
    /// rather than issuing duplicate network probes. Never disturbs active work
    /// transports because [`Redeemer::probe_ways_bounded`] uses an isolated
    /// diagnostic client.
    pub async fn check_connectivity(&self, name: &str, deadline: Duration) {
        let Some(generation) = self.generation_of(name) else {
            return;
        };
        let key = (name.to_owned(), generation);
        let role = {
            let mut active = self
                .in_flight
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(existing) = active.get(&key) {
                Err(existing.clone())
            } else {
                let (tx, rx) = watch::channel(false);
                active.insert(key.clone(), rx);
                Ok(tx)
            }
        };
        let done_tx = match role {
            Ok(tx) => tx,
            Err(mut rx) => {
                // `watch::Receiver<bool>` retains `true` even if the leader
                // finished immediately after releasing the lock, preventing
                // any missed-notification deadlock.
                while !*rx.borrow_and_update() {
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
                return;
            }
        };
        struct InFlightGuard {
            in_flight: InFlightChecks,
            key: (String, u64),
            done: watch::Sender<bool>,
        }
        impl Drop for InFlightGuard {
            fn drop(&mut self) {
                self.in_flight
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .remove(&self.key);
                let _ = self.done.send(true);
            }
        }
        let _guard = InFlightGuard {
            in_flight: Arc::clone(&self.in_flight),
            key,
            done: done_tx,
        };
        self.refresh();
        let asking = self.askings.fetch_add(1, Ordering::SeqCst) + 1;
        let result = self
            .redeemer
            .probe_ways_bounded(name, CHECK_MAX_CONCURRENT_DIRECT_ATTEMPTS, deadline)
            .await;
        if let Ok(standings) = result {
            let mut held = self
                .standings
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if self.generation_of(name) == Some(generation) {
                let _ = land(&mut held, name, generation, asking, standings);
            }
        }
        drop(_guard);
        self.refresh();
    }

    /// Returns the explicit bounded check standing for `name`, strictly
    /// separate from live paths (`#1283`, `#1302`).
    pub(crate) fn explicit_check_standing(
        &self,
        name: &str,
        snapshot: &shaman_protocol::RemoteConnectivitySnapshot,
    ) -> shaman_client_model::connectivity::ExplicitCheckStanding {
        use shaman_client_model::connectivity::{ExplicitCheckOutcome, ExplicitCheckStanding};

        let Some(generation) = self.generation_of(name) else {
            return ExplicitCheckStanding::NotRun;
        };
        let is_checking = self
            .in_flight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains_key(&(name.to_owned(), generation));
        if is_checking {
            return ExplicitCheckStanding::Checking;
        }
        let Some(age_ms) = snapshot.last_check_age_ms else {
            return ExplicitCheckStanding::NotRun;
        };
        let outcome = {
            let shown = self
                .standings
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            match shown
                .get(name)
                .filter(|asked| asked.generation == generation)
                .and_then(|asked| asked.standings.as_ref())
            {
                Some(ways) if !ways.is_empty() => {
                    if ways.iter().any(|(_, s)| *s == WayStanding::Answering) {
                        ExplicitCheckOutcome::Reachable
                    } else if ways.iter().any(|(_, s)| *s == WayStanding::WrongPin) {
                        ExplicitCheckOutcome::Unavailable {
                            reason: None,
                            wrong_pin: true,
                        }
                    } else {
                        ExplicitCheckOutcome::Unavailable {
                            reason: None,
                            wrong_pin: false,
                        }
                    }
                }
                _ => ExplicitCheckOutcome::Recorded,
            }
        };
        ExplicitCheckStanding::completed(outcome, age_ms)
    }

    /// Expires cached Check connectivity standings across every Remote (e.g.
    /// after a network path or VPN change).
    pub fn forget_all_ways(&self) {
        self.redeemer.expire_check_results(None);
        let names = self.names();
        for name in names {
            self.forget_ways(&name);
        }
    }

    /// The generation of the Pairing the Remote `name` is held under.
    fn generation_of(&self, name: &str) -> Option<u64> {
        self.held()
            .into_iter()
            .find(|stored| stored.remote.name == name)
            .map(|stored| stored.generation)
    }

    /// Shows how the ways of the Remote once called `from` stood under the
    /// name `to` it goes by now: the one Pairing, asked nothing anew.
    pub fn renamed(&self, from: &str, to: &str) {
        {
            let mut shown = self
                .standings
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(asked) = shown.remove(from) {
                shown.insert(to.to_owned(), asked);
            }
        }
        self.refresh();
    }

    /// Forgets how the ways of the Remote `name` stood, so they read as
    /// being asked again: what an asking begun before finds is not shown.
    pub fn forget_ways(&self, name: &str) {
        self.redeemer.expire_check_results(Some(name));
        let begun = self.askings.load(Ordering::SeqCst);
        let generation = self.generation_of(name);
        let mut shown = self
            .standings
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match generation {
            Some(generation) => {
                shown.insert(
                    name.to_owned(),
                    Asked {
                        generation,
                        asking: begun,
                        standings: None,
                    },
                );
            }
            None => {
                shown.remove(name);
            }
        }
    }
}

/// What an act on a Remote this phone no longer holds fails as.
pub(crate) fn gone() -> crate::ActError {
    crate::ActError::Gone {
        message: "This phone is no longer paired with that server".to_owned(),
    }
}

/// How a Pairing ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ending {
    /// This phone's user removed the Remote, which heard of it where
    /// `acknowledged`.
    Removed { acknowledged: bool },
    /// The Remote refused this phone's key: its user removed this phone.
    EndedThere,
}

impl Ending {
    /// What is said of the Remote `name`'s Pairing ending so, where anything
    /// is: why, where it was not this phone's own doing or did not reach the
    /// Remote, and where the Outlook turned, as `turned` says it, where it
    /// stood there and another Remote stays.
    pub fn words(self, name: &str, turned: Option<&str>) -> Option<String> {
        let why = match self {
            Self::Removed { acknowledged: true } => turned.map(|_| format!("{name} was removed")),
            Self::Removed {
                acknowledged: false,
            } => Some(format!(
                "{name} did not answer, so it may still list this phone until it is removed there"
            )),
            Self::EndedThere => Some(format!(
                "{name} removed this phone; pair with it again to reach it"
            )),
        }?;
        Some(match turned {
            Some(turned) => format!("{why}. {turned}"),
            None => why,
        })
    }
}

impl Ending {
    /// What a window says of the Remote `name`'s Pairing ending so where a
    /// screen of it, opened from inside a tree headed on another Server,
    /// stepped back for it: once, in place of what else it would say.
    pub fn stepped_back_words(self, name: &str) -> String {
        let stepped =
            format!("This phone is no longer paired with {name}, where that subagent works");
        match self {
            Self::Removed { acknowledged: true } => stepped,
            Self::Removed {
                acknowledged: false,
            } => format!(
                "{stepped}; {name} did not answer, so it may still list this phone until it is removed there"
            ),
            Self::EndedThere => {
                format!(
                    "{name} removed this phone, where that subagent works; pair with it again to reach it"
                )
            }
        }
    }
}

/// What the redeemer is told of by its hooks: a thin Client offers nothing to
/// pair back, and hears only that a Remote refused its key, ending the
/// Pairing from its side, which it sends on as the Remote's name and the
/// Pairing's generation.
pub(crate) struct Endings {
    ended: tokio::sync::mpsc::UnboundedSender<(String, u64)>,
    /// Told at once, so a Session read on the Remote says why before the
    /// Remote is forgotten.
    listings: crate::listing::WeakListings,
}

impl Endings {
    pub fn new(
        ended: tokio::sync::mpsc::UnboundedSender<(String, u64)>,
        listings: crate::listing::WeakListings,
    ) -> Self {
        Self { ended, listings }
    }
}

impl shaman_pairing::RedeemerHooks for Endings {
    fn offer(
        &self,
        _redeemer: &Redeemer,
        _server_pin: shaman_identity::Fingerprint,
        _ways: &[shaman_protocol::Way],
    ) -> Result<shaman_pairing::StoredMadeOffer, shaman_pairing::PairingFailure> {
        // As a redeemer with no hooks attached answers.
        Err(shaman_pairing::PairingFailure::new(
            shaman_protocol::SessionErrorCode::PairBackNotOfferable,
            "This machine does not offer to be reached",
        ))
    }

    fn redeemed(&self, _redeemer: &Redeemer, _remote: &Remote) {}

    fn told(
        &self,
        _redeemer: &Redeemer,
        _remote: &StoredRemote,
        _client: &shaman_pairing::StrongClient,
        _offer: Option<shaman_pairing::ToldOffer>,
    ) {
    }

    fn refused(&self, redeemer: &Redeemer, pin: shaman_identity::Fingerprint) {
        // The Pairing refused is the one held as it is refused: one made in
        // its place since is not what was refused.
        let refused = redeemer
            .records()
            .into_iter()
            .find(|stored| stored.server_pin == pin && !stored.uncommitted);
        if let Some(stored) = refused {
            self.listings
                .pairing_ended(&stored.remote.fingerprint, stored.generation);
            let _ = self.ended.send((stored.remote.name, stored.generation));
        }
    }

    fn withdrawn(&self, _redeemer: &Redeemer, _pin: shaman_identity::Fingerprint) {}

    fn forgotten(&self, _redeemer: &Redeemer, _remote: &StoredRemote) {}

    fn changed(&self, _redeemer: &Redeemer) {}
}

/// `remote` as the sheet lists it, its ways standing as `standings` last
/// said, and a Relay way as this phone stands at its Relay now.
fn row(
    remote: &Remote,
    standings: Option<&Standings>,
    checking: bool,
    snapshot: &RemoteConnectivitySnapshot,
    relays: &Relays,
) -> ServerRow {
    let default_state = if checking {
        WayState::Checking
    } else {
        WayState::NotChecked
    };
    let ways: Vec<WayRow> = remote
        .ways
        .iter()
        .map(|way| {
            let asked = if checking {
                WayState::Checking
            } else {
                standings
                    .and_then(|standings| standings.iter().find(|(asked, _)| asked == way))
                    .map_or(default_state, |(_, standing)| (*standing).into())
            };
            let unusable = match way {
                Way::Relay(relay) if !canonical_relay(relay) => Some(undiallable(relay)),
                _ => None,
            };
            let (state, login) = match way {
                _ if unusable.is_some() => (WayState::NotAnswering, None),
                Way::Relay(relay) => match relays.standing(relay) {
                    Standing::NoLogin => (WayState::LoginNeeded, Some(relays::login_offer(relay))),
                    Standing::OtherAccount(_) => {
                        (WayState::OtherAccount, Some(relays::log_in_again(relay)))
                    }
                    Standing::Stands if asked == WayState::LoginNeeded => (default_state, None),
                    Standing::Stands => (asked, None),
                },
                _ => (asked, None),
            };
            WayRow {
                address: way.to_string(),
                state,
                words: unusable.unwrap_or_else(|| state.words().to_owned()),
                login,
            }
        })
        .collect();
    let any_wrong_pin = ways.iter().any(|way| way.state == WayState::WrongPin);
    let access_info = RemoteAccess::of(remote);
    let access_remedy =
        (access_info.barred() == Some(Barred::Paused)).then(|| PAUSED_ACCESS_REMEDY.to_owned());
    let saved_identity = remote.identity.as_ref().map(describe_saved_identity);
    ServerRow {
        remote: remote.fingerprint.clone(),
        name: remote.name.clone(),
        fingerprint: remote.fingerprint.clone(),
        access: access_info.summary(),
        access_remedy,
        checking,
        wrong_pin_note: any_wrong_pin.then(|| WRONG_PIN_ATTEMPT_MESSAGE.to_owned()),
        connection: ServerConnectionDetails::from_snapshot(snapshot),
        ways,
        removal: format!(
            "This phone removes {name}, with what it was writing there, and asks {name} to \
             remove this phone too. Seeing it again takes a new invite.",
            name = remote.name
        ),
        identity_algorithm: saved_identity
            .as_ref()
            .and_then(|details| details.algorithm)
            .map(str::to_owned),
        identity_storage_claim: saved_identity.as_ref().map(|details| {
            if let Some(failed) = &details.failed_attempt {
                match &failed.saved_pairing_label {
                    Some(saved) => format!("{saved}\n{}", failed.failed_attempt_message),
                    None => failed.failed_attempt_message.to_owned(),
                }
            } else {
                details.storage_claim.to_owned()
            }
        }),
        identity_unknown: saved_identity.is_some_and(|details| details.unknown),
        network_sharing: NetworkSharingInfo::of(remote),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use shaman_pairing::WayStanding;
    use shaman_protocol::Way;

    use super::{Asked, Standings, land};

    fn standing(standing: WayStanding) -> Standings {
        vec![(Way::Relay("https://relay.example.com".to_owned()), standing)]
    }

    fn shown(shown: &HashMap<String, Asked>) -> Option<Standings> {
        shown.get("desk").and_then(|asked| asked.standings.clone())
    }

    #[test]
    fn a_validated_backup_shows_cellular_cost_without_guessing_a_carrier() {
        use shaman_protocol::{RemoteConnectivitySnapshot, ServingPathKind};
        let mut snapshot = RemoteConnectivitySnapshot {
            selected_work_path: Some(ServingPathKind::DirectQuic),
            ..Default::default()
        };
        let details = super::ServerConnectionDetails::from_snapshot(&snapshot);
        assert_eq!(details.validated_backup, None);
        snapshot.validated_backup = Some(ServingPathKind::RelayQuic);
        let label = super::ServerConnectionDetails::from_snapshot(&snapshot)
            .validated_backup
            .unwrap();
        assert!(!label.contains("WebSocket on this device"));
        assert!(!label.contains("on remote"));
        assert!(label.contains("cellular") && label.contains("Low Data Mode"));
    }

    #[test]
    fn an_asking_that_ends_after_a_later_one_is_not_shown() {
        let mut held = HashMap::new();
        assert!(land(
            &mut held,
            "desk",
            1,
            2,
            standing(WayStanding::Answering)
        ));
        assert!(!land(
            &mut held,
            "desk",
            1,
            1,
            standing(WayStanding::NotDialled)
        ));
        assert_eq!(shown(&held), Some(standing(WayStanding::Answering)));

        assert!(land(
            &mut held,
            "desk",
            1,
            3,
            standing(WayStanding::NotAnswering)
        ));
        assert_eq!(shown(&held), Some(standing(WayStanding::NotAnswering)));
    }

    #[test]
    fn an_asking_begun_before_its_ways_were_forgotten_is_not_shown() {
        let mut held = HashMap::from([(
            "desk".to_owned(),
            Asked {
                generation: 1,
                asking: 4,
                standings: None,
            },
        )]);
        assert!(!land(
            &mut held,
            "desk",
            1,
            4,
            standing(WayStanding::Answering)
        ));
        assert_eq!(shown(&held), None);
        assert!(land(
            &mut held,
            "desk",
            1,
            5,
            standing(WayStanding::Answering)
        ));
        assert_eq!(shown(&held), Some(standing(WayStanding::Answering)));
    }

    #[test]
    fn a_later_pairing_shows_what_it_was_found_to_be_whatever_an_earlier_showed() {
        let mut held = HashMap::new();
        assert!(land(
            &mut held,
            "desk",
            1,
            9,
            standing(WayStanding::Answering)
        ));
        assert!(land(
            &mut held,
            "desk",
            2,
            3,
            standing(WayStanding::NotAnswering)
        ));
        assert_eq!(shown(&held), Some(standing(WayStanding::NotAnswering)));
    }

    #[test]
    fn server_row_preserves_saved_identity_details_offline_and_attributes_storage_claim() {
        use shaman_protocol::{
            IdentityAlgorithmTag, IdentityStrategyTag, Remote, RemoteStatus, SavedIdentityDetails,
        };

        let saved = Remote {
            edit_revision: Default::default(),
            name: "workstation".to_owned(),
            ways: vec![Way::Direct("192.168.1.20:7791".parse().unwrap())],
            fingerprint: "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90"
                .to_owned(),
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: Some(SavedIdentityDetails {
                strategy: IdentityStrategyTag::Hardware,
                algorithm: IdentityAlgorithmTag::MlDsa87,
                unknown_attempt: false,
            }),
            network_sharing: Default::default(),
        };
        let details = super::describe_saved_identity(saved.identity.as_ref().unwrap());
        assert_eq!(details.algorithm, Some("ML-DSA-87"));
        assert_eq!(
            details.storage_claim,
            "This machine reports keeping its key in hardware."
        );
        assert!(!details.unknown);

        // Unknown proof attempt preserves previously authenticated saved pairing details.
        let preserved = super::describe_saved_identity(&SavedIdentityDetails {
            strategy: IdentityStrategyTag::Hardware,
            algorithm: IdentityAlgorithmTag::MlDsa87,
            unknown_attempt: true,
        });
        let attempt = preserved
            .failed_attempt
            .expect("unknown_attempt preserves saved pairing beside update message");
        assert!(
            attempt
                .saved_pairing_label
                .as_deref()
                .unwrap()
                .contains("Saved pairing: ML-DSA-87")
        );
        assert_eq!(
            attempt.failed_attempt_message,
            "Update Shaman on this machine to recognise this identity."
        );

        // Unknown identity reads the exact update message and omits algorithm.
        let unknown = SavedIdentityDetails {
            strategy: IdentityStrategyTag::Unknown,
            algorithm: IdentityAlgorithmTag::Unknown,
            unknown_attempt: false,
        };
        let unknown_display = super::describe_saved_identity(&unknown);
        assert_eq!(unknown_display.algorithm, None);
        assert_eq!(
            unknown_display.storage_claim,
            "Update Shaman on this machine to recognise this identity."
        );
        assert!(unknown_display.unknown);
    }
}
