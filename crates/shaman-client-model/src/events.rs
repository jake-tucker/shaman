//! What a Client is handed of the Servers it reads, which is the model's input
//! (ADR-0084): the events of its own Server's lifecycle and of a Server's
//! Session catalog, how a reader recovering a Server stands, and the events
//! of an open Session's stream and of the tree of Subagents it belongs to.
//!
//! They are defined here, beneath anything that finds or reads a Server, so
//! the model can take them without naming a transport: the readers in
//! `shaman-client` and the managed Client in `shaman-managed-client` hand a
//! Client these very types.

use std::time::Duration;

use crate::another_release::AnotherRelease;

use shaman_protocol::{
    CheckoutStateChanged, Health, ModelCatalog, ServerShutdown, SessionCatalogSnapshot,
    SessionCreated, SessionDeleted, SessionId, SessionLinkedIssuesChanged,
    SessionMonitoringChanged, SessionSettlementChanged, SessionSnapshot,
    SessionStandingInputsChanged, SessionTitleChanged, SessionTitlePendingChanged, SessionUpdate,
    SessionUsageChanged, SessionWorkingChanged, SettingsSnapshot, SkillCatalog, SubagentTreeChange,
    SubagentTreeSnapshot, UnreachableReason, WorkspaceDescriptionChanged, WorkspaceIconChanged,
};

#[cfg(test)]
mod tests;

/// How a reader recovering its Server stands: which attempt it is waiting
/// to make, and how long until it does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryStatus {
    pub attempt: u32,
    pub retry_in: Duration,
    /// Why the Remote recovering cannot be reached, where its user can do
    /// something about it rather than wait; never given for the local Server.
    pub unreachable: Option<UnreachableReason>,
}

/// What an open Session's stream tells its reader: the whole Session, first
/// and again after every reconnection, and then each update to it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionEvent {
    Snapshot(Box<SessionSnapshot>),
    Updated(SessionUpdate),
    /// This Session's stream fell silent past its silence timeout (including
    /// server keepalives) and is being refreshed from a fresh snapshot without
    /// touching sibling streams or the underlying connection.
    Refreshing,
}

impl SessionEvent {
    pub fn snapshot(snapshot: SessionSnapshot) -> Self {
        Self::Snapshot(Box::new(snapshot))
    }
}

/// What a per-tree subscription tells its reader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SubagentTreeEvent {
    /// The whole tree, naming its top-level Session. It arrives first and
    /// again after every reconnection, and replaces whatever tree the reader
    /// held — so a change missed while disconnected is already in it.
    Snapshot(SubagentTreeSnapshot),
    /// One change to the tree the latest snapshot named, in the order the
    /// Server made them. The tree's deletion never arrives as a change: it
    /// arrives as [`Self::Deleted`].
    Changed(SubagentTreeChange),
    /// The top-level Session heading the tree was deleted, and every Session
    /// in the tree with it — whether the Server said so on the live stream or
    /// the subscription found the tree gone when it reconnected. The
    /// subscription has ended.
    Deleted,
    /// The tree cannot be read — its Server holds no such Session, or the
    /// Remote serving it ended the Pairing — and the subscription has ended.
    Failed(String),
    /// The Server sent a change of a kind this build does not know, being
    /// newer than it, and it was passed over (ADR-0078): some of what it
    /// moved may not show. The subscription goes on.
    ChangeSkipped,
}

/// Why an attempt to recover this machine's own Server failed outright.
///
/// Each Client renders this in its own words (the TUI for a terminal, the
/// desktop app for its window).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryFailure {
    /// The Server's executable could not be read to tell its build.
    Unidentified,
    /// The Server's executable could not be launched.
    Unlaunchable,
    /// The launched Server exited before becoming ready.
    Exited,
    /// No Server became ready within the startup timeout.
    TimedOut,
    /// The Channel's Server reported that its start failed.
    ReportedFailed,
    /// The Channel's Server was ready and did not open the streams a Client attaches by.
    StreamsDidNotOpen,
    /// The Channel's Server speaks a wire other than this Client's.
    WireDiffers,
    /// The Server could not be reached for another reason.
    Unreachable,
}

/// What the managed Client tells a Client of its own Server's lifecycle and,
/// stamped with the Origin it came from, of a Server's Session catalog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManagedEvent {
    Connecting,
    Connected(Health),
    /// The server's effective-settings view: pushed right after every connect
    /// and again whenever the server replaces it.
    SettingsSnapshot(SettingsSnapshot),
    /// The server's Model Catalog: pushed right after the Settings snapshot on
    /// every connect, and again whenever a Provider's discovery settles or its
    /// Enablement turns, so a client names Models without asking for them.
    ModelCatalog(ModelCatalog),
    /// A server-authoritative Skill Catalog changed after discovery or
    /// invalidation. Every attached client receives the same state transition.
    SkillCatalogUpdated(SkillCatalog),
    Recovering(RecoveryStatus),
    /// A recovery attempt for this machine's own Server failed outright (for
    /// example, the launched `shaman` exited or did not become ready in time)
    /// while recovery goes on retrying.
    RecoveryAttemptFailed(RecoveryFailure),
    /// The Server's Relays and how each stands: pushed after the Model
    /// Catalog on every connect, and again whenever any of them changes, so a
    /// client follows them without asking. The lifecycle stream is the local
    /// Server's, so they are always its own.
    Relays(shaman_protocol::RelayListing),
    /// How the Server's Serving listener stands: pushed after its Relays on
    /// every connect, and again whenever it changes, so a client offers the
    /// machine's own addresses in an Invite only while the listener listens.
    ServingListener(shaman_protocol::ListenerState, bool),
    /// Live direct TCP addresses observed by the Serving listener's read-only
    /// monitor: pushed after its listener state on every connect and again
    /// whenever they change, so clients detect stale issued invites passively
    /// without calling side-effecting preparation routes.
    ServingDirectAddresses(shaman_protocol::InviteSources),
    /// How the Server's identity key stands: pushed last on every connect,
    /// and again whenever that changes — where it is kept, what replacing
    /// it would end, and why it could not be used, where it could not.
    /// The lifecycle stream is the local Server's, so it is always its own.
    IdentityStanding(shaman_protocol::IdentityStanding),
    /// How the Server's latest Invite stands, as it connects, once one has been
    /// issued (serial zero before the first), and again as that changes.
    InviteStanding(shaman_protocol::InviteStanding),
    /// The offers to pair back the Server holds and has made, as it connects
    /// including empty lists, and again whenever they change.
    PairBack(shaman_protocol::PairBackOffers),
    InteractiveBusy(bool),
    /// The Server's Workspace listing, as its `GET /v1/workspaces` answers
    /// it: pushed on its Session catalog stream after the Model Catalog on
    /// every connect, and again whenever what it lists moves (ADR 0052), so
    /// a client holds each Server's listing before it asks. It arrives from
    /// whichever Server's catalog the client follows.
    WorkspaceListing(shaman_protocol::WorkspaceListing),
    /// Whether the Server has been onboarded: pushed after how its Serving
    /// listener stands on every connect, and again the moment any Client marks
    /// it so, so each closes the Onboarding it offered. A Client reads it in
    /// its health too, but that is read before the stream opens; this is the
    /// word that holds from then on.
    Onboarded(bool),
    /// What this machine remembers was chosen on the Landing: pushed once,
    /// after the Remotes, on every connect. A Client opens by the first it
    /// hears and takes nothing from any later one.
    LandingMemory(Box<shaman_protocol::LandingMemory>),
    /// The Remotes the Server is paired with: pushed after whether it has
    /// been onboarded on every connect, and again whenever one is gained,
    /// renamed, removed or otherwise changes, by whichever Client or command.
    /// The lifecycle stream is the local Server's, so they are always its
    /// own.
    Remotes(Vec<shaman_protocol::Remote>),
    /// The Peers the Server has enrolled: pushed after its Remotes on every
    /// connect, and again whenever one is gained, removed, given another
    /// Grant, found behind, or comes or goes, by whichever Client, command or
    /// Peer. The lifecycle stream is the local Server's, so they are always
    /// its own.
    Peers(Vec<shaman_protocol::Peer>),
    /// The fingerprint of the Server's own identity key, pushed ahead of its
    /// Remotes on every connect where it has made one: what another Server
    /// names it by. The lifecycle stream is the local Server's, so it is
    /// always this machine's own.
    OwnFingerprint(String),
    /// How the Server's updater stands, each time that changes. Never pushed
    /// as the stream opens: a Client reads it from `GET /v1/update` and keeps
    /// it fresh by this. The lifecycle stream is the local Server's, so it is
    /// always its own updater (ADR-0099).
    UpdateStatus(Box<shaman_protocol::update::UpdateSnapshot>),
    /// How the local Windows Server's WSL2 host, distros, active bootstrap
    /// jobs, identity-consent prompts, and delegated updates stand, pushed
    /// whenever they change (Spec #1034 Section 8). Loopback administration
    /// only.
    WslStatus(Box<shaman_protocol::wsl::WslSnapshot>),
    /// A Remote catalog stream resumed after a transient link failure.
    RemoteRecovered,
    /// A Remote rejected further use of its Pairing. Unlike a transient drop,
    /// this ends whatever stands there and must not be retried automatically.
    RemoteFailed {
        status: shaman_protocol::RemoteStatus,
        message: String,
    },
    /// The Remote does not let this side read its Sessions, though its Pairing
    /// stands and it answers, so it is neither out of reach nor recovering:
    /// its catalog says nothing more until it allows it, and then is read
    /// afresh, as [`Self::SessionCatalogReconciled`] says (ADR-0106).
    RemoteForbidden(shaman_protocol::PeerRefusal),
    /// The local Server no longer holds the Remote whose catalog this is: one
    /// removed, or renamed, by whichever Client or command. The stream ends
    /// here and is not tried again, a Remote no longer held being reached by
    /// no retry; what became of it is the Server's listing of its Remotes to
    /// say ([`Self::Remotes`]).
    RemoteRemoved,
    ServerShutdown(ServerShutdown),
    /// A Session joined the catalog. It carries an id and no more, so a
    /// surface listing Sessions answers it by asking for the listing the new
    /// row is drawn from.
    SessionCreated(SessionCreated),
    SessionCatalogInvalidated {
        session_id: SessionId,
    },
    CheckoutStateChanged(CheckoutStateChanged),
    SessionDeleted(SessionDeleted),
    /// A Session's derived Title and Icon landed. It arrives for every Session
    /// the server holds, open or not, because the picker lists Sessions this
    /// client has never opened.
    SessionTitleChanged(SessionTitleChanged),
    /// A Session's initial Title derivation settled without replacing the Title.
    SessionTitlePendingChanged(SessionTitlePendingChanged),
    /// A Session's Issue Links changed. It arrives on the same terms as a
    /// Title change, and for the same reason: every client lists the
    /// Session, and only some have it open.
    SessionLinkedIssuesChanged(SessionLinkedIssuesChanged),
    /// A Session was set aside as done for now, or brought back. It arrives on
    /// the same terms as a Title change, and for the same reason: every client
    /// lists the Session, and only some have it open.
    SessionSettlementChanged(SessionSettlementChanged),
    /// A Session's latest Turn began or settled, moving what a listing says
    /// live work has been running for. It arrives on the same terms as a Title
    /// change, and for the same reason: every client lists the Session, and
    /// only some have it open.
    SessionWorkingChanged(SessionWorkingChanged),
    /// A Session began or stopped Monitoring. It arrives on the same terms as
    /// a Working change, and for the same reason; unlike one it moves no
    /// Session's last activity, since a Watch starting or settling is no work
    /// of the Agent's.
    SessionMonitoringChanged(SessionMonitoringChanged),
    /// A Session's latest Turn Settled, replacing the facts from which every
    /// client derives its Sidebar Standing.
    SessionStandingInputsChanged(SessionStandingInputsChanged),
    /// A Session's total Usage moved, its own Turns and its Subagent subtree
    /// counted together. It arrives on the same terms as a Working change, so
    /// a client listing Sessions it has never opened can state what each of
    /// them has consumed.
    SessionUsageChanged(SessionUsageChanged),
    /// Which pull request a Repository's branch has changed, as its Server
    /// last read it of the Forge.
    BranchPullRequestChanged(shaman_protocol::BranchPullRequestStatus),
    /// A Session's Pull Request Links changed, or what was last read of one.
    SessionLinkedPullRequestsChanged(shaman_protocol::SessionLinkedPullRequestsChanged),
    /// A Workspace's Icon landed, or — once issue #360 lands a way to choose
    /// one — changed. It names no Session, unlike every other catalog event
    /// here: a Workspace may hold no Session this client currently lists, and
    /// the Landing draws its current Workspace's Icon whether or not it ever
    /// has.
    WorkspaceIconChanged(WorkspaceIconChanged),
    /// A Workspace's Description was derived, set, or cleared. Like a
    /// Workspace's Icon it names no Session, and like it, it moves the
    /// catalog: it belongs to the Origin whose stream carried it, and only
    /// that Origin's rows may take it.
    WorkspaceDescriptionChanged(WorkspaceDescriptionChanged),
    SessionCatalogReconciled(SessionCatalogSnapshot),
    /// The Server's catalog sent a change of a kind this build does not
    /// know, being newer than it, and it was passed over (ADR-0078).
    ChangeSkipped,
    Fatal(String),
    /// The Server the managed Client recovered to is of another release, and
    /// speaks a wire the Client does not: the Client follows no Server from
    /// here, and says which side to update.
    AnotherRelease(AnotherRelease),
}

impl ManagedEvent {
    /// Whether this event says anything a client draws the moment it lands. A
    /// Session another client made says an id and no more — the row it becomes
    /// comes with the listing a surface asks for in answer — so a client that
    /// draws on demand pays for the answer rather than for the announcement
    /// (ADR 0007). Everything else moves something on screen as it arrives.
    pub const fn is_drawn_on_arrival(&self) -> bool {
        // A total moving draws nothing yet either: no listing surface states
        // one, and the client with the Session open reads its total off the
        // Session's own stream.
        !matches!(self, Self::SessionCreated(_) | Self::SessionUsageChanged(_))
    }

    /// Catalog and reachability changes that can alter a running model search.
    pub const fn changes_model_mentions(&self) -> bool {
        matches!(
            self,
            Self::ModelCatalog(_)
                | Self::Remotes(_)
                | Self::Recovering(_)
                | Self::RemoteRecovered
                | Self::SessionCatalogReconciled(_)
                | Self::RemoteForbidden(_)
                | Self::RemoteRemoved
                | Self::RemoteFailed { .. }
        )
    }

    /// Whether this event reports the body of work moving: a Session made,
    /// retitled, deleted, set aside, brought back, worked on, left Monitoring,
    /// or a whole catalog reconciled after a reconnection. A surface listing Sessions is
    /// only as truthful as the last such change it was told about, so it asks
    /// the server again for everything the change itself does not say — for a
    /// Turn starting, the last activity the commit moved and the order a
    /// listing keeps by it.
    ///
    /// A total moving is deliberately not one of them: unlike the others it
    /// carries the whole of what it moved and moves nothing a listing is
    /// ordered or drawn by, so there is nothing left to ask the server for.
    pub const fn moves_the_session_catalog(&self) -> bool {
        matches!(
            self,
            Self::SessionCatalogInvalidated { .. }
                | Self::CheckoutStateChanged(_)
                | Self::SessionCreated(_)
                | Self::SessionDeleted(_)
                | Self::SessionTitleChanged(_)
                | Self::SessionTitlePendingChanged(_)
                | Self::SessionLinkedIssuesChanged(_)
                | Self::SessionSettlementChanged(_)
                | Self::SessionWorkingChanged(_)
                | Self::SessionMonitoringChanged(_)
                | Self::SessionStandingInputsChanged(_)
                | Self::WorkspaceIconChanged(_)
                | Self::WorkspaceDescriptionChanged(_)
                | Self::SessionCatalogReconciled(_)
        )
    }
}
