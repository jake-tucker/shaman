//! Who may reach the Broker: the endpoint and per-Session token a Provider
//! start is handed, the registry of tokens still live, and the resolution of a
//! presented token to the Session it names and what that Session's Agent is to
//! the Broker — a Sidekick, or any other Agent (ADR 0042).
//!
//! A Sidekick's handoff also carries what it begins knowing of Memories — the
//! titles of those most recently changed — and the Workspace Roots its Clones
//! are bound to, both read as its token is minted. A token is minted at every
//! start of a Session's Provider — its first, and each relaunch, after a
//! Server stop or a lost connection among them — so a Sidekick is told of
//! Memories and Roots as they stood when its Provider was last started, and
//! one whose Provider runs on is not told of a Memory stored or changed
//! since, which it finds by searching, nor of the Roots changed since, which
//! it reads among the Settings.

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::http::{HeaderMap, header::AUTHORIZATION};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use uuid::Uuid;

use super::{
    BrokerCalls, CallMaker,
    calls::{Harness, Known},
};
use crate::{
    memories::{MemoryIndex, MemoryStore},
    protocol::{
        BrokerForgeWrites, PostureCeiling, PreviewBrowserMode, Session, SessionId, SettingsSnapshot,
    },
    provider::ProviderSubagentId,
    server::{PullRequests, operations::CloneRoots},
    sessions::SessionStore,
    sidekick::SidekickWorkspace,
};

/// The Broker endpoint's URL, on the Server's loopback listener.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrokerEndpoint(String);

impl BrokerEndpoint {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BrokerEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The bearer token naming one Session's Provider connection to the Broker.
/// It is a secret any process holding it could act under, so its `Debug` form
/// never prints it and it has no `Display` form to be logged by accident.
#[derive(Clone, Eq, PartialEq)]
pub struct BrokerToken(String);

impl BrokerToken {
    /// A fresh token: 244 random bits from two version-4 UUIDs, spelled as
    /// hexadecimal so it is a valid header value as it stands.
    fn mint() -> Self {
        Self(format!(
            "{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        ))
    }

    /// The token itself, for the harness that must present it.
    pub fn secret(&self) -> &str {
        &self.0
    }

    /// The `Authorization` header value presenting this token.
    pub fn bearer(&self) -> String {
        format!("Bearer {}", self.0)
    }
}

impl fmt::Debug for BrokerToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BrokerToken(<redacted>)")
    }
}

/// What a Broker caller is to the Broker, which decides the Tools it is
/// offered and what its Agent is told of them (ADR 0042). It is fixed when a
/// Provider start's token is minted, from the Session's stored Workspace and
/// its place in the tree, so nothing about a Session says so and no Provider
/// learns of it: every harness lowers the one `shaman` server and the note it is
/// handed alike.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BrokerRole {
    /// Any Agent of this Server's own but a Sidekick — a Sidekick's own
    /// Subagents among them — offered the Tools through which it reaches any
    /// Provider Shaman hosts, a listing of Workspaces, and a Move of its own
    /// Session and its brokered Subagents' bounded by where it works.
    Agent,
    /// The Agent of a top-level Session in the Sidekick Workspace, offered
    /// besides those the Tools that work across Shaman itself.
    Sidekick,
    /// The Agent of a Subagent a Peer spawned on this Server, or of one
    /// spawned beneath it here: offered an ordinary Agent's Tools, but never
    /// a Remote, since a Pairing reaches one Server and no further (ADR
    /// 0044, ADR 0095).
    PeersSubagent,
}

/// Who heads the tree a Session stands in: one of this Server's own
/// Sessions, or a Subagent a Peer spawned here (ADR 0095).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TreeHead {
    ThisServer,
    Peer,
}

impl BrokerRole {
    /// What a native Subagent of an Agent that is this is.
    const fn beneath(self) -> Self {
        match self {
            Self::Agent | Self::Sidekick => Self::Agent,
            Self::PeersSubagent => Self::PeersSubagent,
        }
    }

    /// What `session`'s Agent is to the Broker on the Server whose Sidekick
    /// Workspace is `sidekick`, in a tree `head` heads.
    pub(crate) fn of(session: &Session, sidekick: &SidekickWorkspace, head: TreeHead) -> Self {
        match head {
            TreeHead::Peer => Self::PeersSubagent,
            TreeHead::ThisServer if sidekick.is_sidekicks(session) => Self::Sidekick,
            TreeHead::ThisServer => Self::Agent,
        }
    }
}

/// What a caller is offered on one request (ADR 0042, ADR 0095): what it is
/// to the Broker, and how far the Subagents it spawns reach as
/// `broker.crossWorkspaceSubagents` stands as it asks — read at every
/// `tools/list` and every `tools/call`, so turning the Setting reaches the
/// very next request of every Agent already started.
///
/// - A Sidekick reaches other Workspaces and the Remotes this Server is
///   paired with, whatever the Setting holds.
/// - Any other Agent of this Server's reaches both while the Setting is on,
///   and neither while it is off.
/// - A Subagent a Peer spawned here, and any beneath it, reaches other
///   Workspaces of this Server as the Setting here says, and never a Remote.
/// - What it is offered of the Tools that reach a Forge is a reading of its
///   own ([`ForgeReach`], ADR-0112).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BrokerProfile {
    role: BrokerRole,
    cross_workspace_subagents: bool,
    forge: ForgeReach,
    preview_browser: PreviewBrowserMode,
}

/// How far a caller reaches a Forge's pull requests, checks and issues
/// (ADR-0112), read as each request is: at every `tools/list` and every
/// `tools/call`, without running anything or asking any host.
///
/// Whatever could not be read of it withholds: a caller Shaman cannot place
/// reaches nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ForgeReach {
    /// Whether any Forge Host is turned on here.
    pub(crate) hosts: bool,
    /// Whether this Server is paired with any Remote, whose own hosts a
    /// Sidekick reaches through it.
    pub(crate) remotes: bool,
    /// Whether the caller's Workspace has a repository of its own on a Forge
    /// Host turned on.
    pub(crate) own_repository: bool,
    /// Whether any of those is one its Session was pinned to as it began: the
    /// only ones it may change. Whether the remote naming it still leads there
    /// is asked again by whatever changes it.
    pub(crate) pinned: bool,
    /// Whether the caller is a Subagent, which holds no links and no Watches.
    pub(crate) subagent: bool,
    /// What `broker.forgeWrites` holds Agents to.
    pub(crate) writes: BrokerForgeWrites,
    /// Whether the caller's own Approval Posture, or that of any Session
    /// above it, lets it change nothing.
    pub(crate) read_only: bool,
    /// The Posture Ceiling below `unrestricted` the Peers whose work the
    /// caller is hold it to, where any do (ADR-0107).
    pub(crate) held_to: Option<PostureCeiling>,
    /// Whether every Peer whose work the caller is lets it read GitHub here,
    /// and change it: so where it is no Peer's (ADR-0114).
    pub(crate) peers_read: bool,
    pub(crate) peers_write: bool,
}

impl ForgeReach {
    /// Of a caller reaching no Forge at all.
    pub(crate) const NONE: Self = Self {
        hosts: false,
        remotes: false,
        own_repository: false,
        pinned: false,
        subagent: true,
        writes: BrokerForgeWrites::ReadOnly,
        read_only: true,
        held_to: None,
        peers_read: false,
        peers_write: false,
    };

    /// Whether the caller may change anything on a Forge.
    pub(crate) const fn may_write(self) -> bool {
        self.hosts
            && self.own_repository
            && self.pinned
            && !self.read_only
            && self.held_to.is_none()
            && self.peers_write
            && !matches!(self.writes, BrokerForgeWrites::ReadOnly)
    }

    /// Whether the caller may merge and approve pull requests.
    pub(crate) const fn may_approve(self) -> bool {
        self.may_write() && matches!(self.writes, BrokerForgeWrites::Full)
    }
}

/// What a caller's [`ForgeReach`] is read from: the Forge Hosts as they stand,
/// the Workspace its Session works in, and how that Session stands.
#[derive(Clone)]
pub(crate) struct ForgeStanding {
    pull_requests: PullRequests,
    sessions: SessionStore,
    /// Whether this Server is paired with any Remote.
    paired: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ForgeStanding {
    pub(crate) fn new(
        pull_requests: PullRequests,
        sessions: SessionStore,
        paired: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            pull_requests,
            sessions,
            paired: Arc::new(paired),
        }
    }

    /// How far the Agent of `session_id` reaches as `settings` stand.
    async fn reach(
        &self,
        session_id: SessionId,
        role: BrokerRole,
        settings: &SettingsSnapshot,
    ) -> ForgeReach {
        let Some(stand) = self.sessions.forge_stand(session_id) else {
            return ForgeReach::NONE;
        };
        // A Sidekick works on no repository of its own.
        let own = match role {
            BrokerRole::Sidekick => Vec::new(),
            BrokerRole::Agent | BrokerRole::PeersSubagent => {
                self.pull_requests.own_repositories(&stand.workspace).await
            }
        };
        let own_repository = !own.is_empty();
        let pinned = own.iter().any(|own| {
            stand.pinned.iter().any(|pinned| {
                pinned.repository.host == own.host.as_str()
                    && pinned.repository.repository == own.repository
            })
        });
        ForgeReach {
            hosts: own_repository || self.pull_requests.forge().any_host_enabled(),
            remotes: role == BrokerRole::Sidekick && (self.paired)(),
            own_repository,
            pinned,
            subagent: stand.subagent || role == BrokerRole::PeersSubagent,
            writes: settings.settings.broker.forge_writes.stricter(stand.writes),
            read_only: stand.read_only,
            held_to: stand.held_to,
            peers_read: stand.peers_read,
            peers_write: stand.peers_write,
        }
    }

    /// Pins `session` to the repositories its Workspace's remotes lead to, for
    /// it and every Subagent beneath it, where nothing has yet: before its
    /// Provider starts, since its Agent may write those remotes itself. One
    /// whose remotes cannot be read is pinned to nothing rather than to whatever
    /// they say later.
    async fn pin(&self, session: &Session) {
        if !self.sessions.wants_a_forge_pin(session.id) {
            return;
        }
        let pinned = match self.pull_requests.pin_of(&session.workspace).await {
            Ok(remotes) => remotes,
            Err(why) => {
                tracing::warn!(session = %session.id, "a Session was pinned to nothing: {why}");
                Vec::new()
            }
        };
        self.sessions.pin_forge_remotes(session.id, pinned);
    }

    /// Why the Agent of `session_id` may change none of its Workspace's
    /// repositories, where that is that its remotes lead elsewhere than they
    /// did as it was pinned: told to the user as it is found.
    pub(super) async fn remotes_moved(&self, session_id: SessionId) -> Option<String> {
        let stand = self.sessions.forge_stand(session_id)?;
        let moved = self.pull_requests.writable(&stand).await.moved?;
        Some(moved.to_agent())
    }

    /// Has what only `gh` can say of the hosts `session`'s Workspace names
    /// learnt behind a Provider's start, so that no listing need ask it.
    fn learn(&self, session: &Session) {
        let pull_requests = self.pull_requests.clone();
        let workspace = session.workspace.clone();
        tokio::spawn(async move { pull_requests.learn_hosts_of(&workspace).await });
    }
}

impl BrokerProfile {
    /// A Sidekick's, which no Setting narrows.
    pub(crate) const SIDEKICK: Self = Self::new(BrokerRole::Sidekick, true);

    /// This profile, as a native Subagent of whoever it is of has it.
    pub(crate) const fn of_a_native_subagent(mut self) -> Self {
        self.forge.subagent = true;
        self
    }

    /// What the Agent of `session_id`, which is `role` to the Broker, is
    /// offered now, as `settings` stand: nothing of a Forge where `forge`
    /// cannot say.
    pub(crate) async fn reading(
        session_id: SessionId,
        role: BrokerRole,
        settings: &watch::Receiver<SettingsSnapshot>,
        forge: Option<&ForgeStanding>,
    ) -> Self {
        let settings = settings.borrow().clone();
        let profile = Self::new(role, settings.settings.broker.cross_workspace_subagents)
            .with_preview_browser(settings.settings.visuals.preview_browser);
        match forge {
            Some(forge) => profile.reaching(forge.reach(session_id, role, &settings).await),
            None => profile,
        }
    }

    /// What an Agent that is `role` to the Broker is offered while
    /// `broker.crossWorkspaceSubagents` holds `cross_workspace_subagents`.
    pub(crate) const fn new(role: BrokerRole, cross_workspace_subagents: bool) -> Self {
        Self {
            role,
            cross_workspace_subagents,
            forge: ForgeReach::NONE,
            preview_browser: PreviewBrowserMode::Automatic,
        }
    }

    /// This profile, with HTML visual authoring governed by `mode`.
    pub(crate) const fn with_preview_browser(mut self, mode: PreviewBrowserMode) -> Self {
        self.preview_browser = mode;
        self
    }

    /// Whether HTML visual authoring tools (`preview_visual` and
    /// `publish_visual`) are offered to callers under the Server's live
    /// `visuals.previewBrowser` setting.
    pub(crate) const fn html_authoring_enabled(self) -> bool {
        !matches!(self.preview_browser, PreviewBrowserMode::Disabled)
    }

    /// This profile, reaching Forges as `forge` says.
    pub(crate) const fn reaching(mut self, forge: ForgeReach) -> Self {
        self.forge = forge;
        self
    }

    pub(crate) const fn forge(self) -> ForgeReach {
        self.forge
    }

    pub(crate) const fn role(self) -> BrokerRole {
        self.role
    }

    pub(crate) const fn is_sidekick(self) -> bool {
        matches!(self.role, BrokerRole::Sidekick)
    }

    /// Whether the caller reaches the Remotes this Server is paired with: is
    /// offered `list_remotes`, and an `origin` on `list_providers`,
    /// `list_workspaces` and `spawn_subagent`.
    pub(crate) const fn reaches_remotes(self) -> bool {
        match self.role {
            BrokerRole::Sidekick => true,
            BrokerRole::Agent => self.cross_workspace_subagents,
            BrokerRole::PeersSubagent => false,
        }
    }

    /// Whether the caller may name another directory of this Server's for a
    /// Subagent to work in: is offered a `directory` on `spawn_subagent`.
    pub(crate) const fn reaches_directories(self) -> bool {
        match self.role {
            BrokerRole::Sidekick => true,
            BrokerRole::Agent | BrokerRole::PeersSubagent => self.cross_workspace_subagents,
        }
    }
}

/// The profiles a test reads a caller as, besides [`BrokerProfile::SIDEKICK`].
#[cfg(test)]
impl BrokerProfile {
    /// An ordinary Agent while `broker.crossWorkspaceSubagents` is on.
    pub(crate) const REACHING: Self = Self::new(BrokerRole::Agent, true);
    /// An ordinary Agent while it is off.
    pub(crate) const CONFINED: Self = Self::new(BrokerRole::Agent, false);
    /// A Subagent a Peer spawned here, while the Setting here is on.
    pub(crate) const PEERS: Self = Self::new(BrokerRole::PeersSubagent, true);
    /// A Subagent a Peer spawned here, while the Setting here is off.
    pub(crate) const CONFINED_PEERS: Self = Self::new(BrokerRole::PeersSubagent, false);
}

/// What a Provider start is handed so its Agent can reach the Broker: the
/// endpoint, and the token naming the Session it runs for. Each start of a
/// Session's Provider is handed a token of its own, which is retired when that
/// Provider connection closes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrokerHandoff {
    endpoint: BrokerEndpoint,
    token: BrokerToken,
    /// What the Session's Agent was offered as its Provider started, which
    /// the note it is told is written for and which no harness reads
    /// otherwise.
    profile: BrokerProfile,
    /// What a Sidekick begins knowing of Memories, as they stood when the
    /// token was minted, and nothing for any other Agent.
    memories: MemoryIndex,
    /// The Workspace Roots a Sidekick's Clones are bound to, as the user had
    /// named them when the token was minted — but one naming Shaman's own data
    /// directory, which no Clone goes in — and none for any other Agent.
    roots: Vec<String>,
    /// Whether the Provider started Moves the Session it runs for to another
    /// directory, which decides what its Agent is told `move_session` reaches.
    own_session: OwnSession,
    /// Whether the Provider started reports its own native Subagents to Shaman,
    /// which decides whether its Agent is steered toward `spawn_subagent` for
    /// all Subagent work.
    native_subagents: NativeSubagents,
    /// Where the Provider started says who makes each Broker call.
    calls: BrokerCalls,
}

/// Whether a Provider Moves a Session of its own to another directory, as
/// every Native Provider does, or leaves it where it is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OwnSession {
    Moves,
    Stays,
}

/// Whether a Provider reports its own native Subagents to Shaman, as every
/// Native Provider does, or leaves Shaman blind to them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NativeSubagents {
    Reported,
    Unreported,
}

/// What the Broker's MCP `initialize` gives a caller as the server's
/// instructions: a few sentences on the Broker, for a harness that already
/// appends the Agent's whole note to its instructions — every Native
/// Provider's — or that note itself, for one that may have had no other way to
/// be told it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum McpInstructions {
    Brief,
    Note,
}

/// What a grant fixes of the Provider it is handed to, beside the Session it
/// runs for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GrantTerms {
    pub(crate) own_session: OwnSession,
    pub(crate) native_subagents: NativeSubagents,
    pub(crate) instructions: McpInstructions,
}

impl BrokerHandoff {
    pub fn endpoint(&self) -> &BrokerEndpoint {
        &self.endpoint
    }

    pub fn token(&self) -> &BrokerToken {
        &self.token
    }

    /// Where the Provider started says which of the Agents on its connection
    /// makes each call it makes of the Broker, where the call cannot.
    pub(crate) fn calls(&self) -> &BrokerCalls {
        &self.calls
    }

    /// The HTTP header presenting the token, as the name and value a harness
    /// sends on every request it makes to the endpoint.
    pub fn authorization_header(&self) -> (&'static str, String) {
        ("Authorization", self.token.bearer())
    }

    /// The note the harness appends to its Agent's instructions, naming each
    /// Tool the Broker offers this Agent as `tool_name` spells the Tool the
    /// Broker serves under the given name. A Sidekick's names the Tools that
    /// are its alone and what it may not do, the Workspace Roots its Clones
    /// are bound to, and the titles of the Memories most recently changed
    /// where there are any; every other Agent's is the same.
    pub fn instruction_note(&self, tool_name: impl Fn(&str) -> String) -> String {
        super::note_for(
            self.profile,
            &self.memories,
            &self.roots,
            self.own_session,
            self.native_subagents,
            tool_name,
        )
    }

    /// What a harness that could not hand its Provider the note as it
    /// started tells the Agent of a conversation it already holds, ahead of
    /// its first Turn there: for a Sidekick, the Workspace Roots and the index
    /// of Memories as they stand now, which replace what it was told when its
    /// conversation began; nothing for any other Agent, whose note says
    /// nothing that changes.
    pub fn refreshed_note(&self, tool_name: impl Fn(&str) -> String) -> Option<String> {
        super::refresh_for(self.profile.role(), &self.memories, &self.roots, tool_name)
    }

    /// The note as the Broker's own MCP `initialize` answers it: naming each
    /// Tool as the Broker serves it.
    fn served_note(&self) -> Arc<str> {
        Arc::from(self.instruction_note(str::to_owned))
    }
}

#[cfg(test)]
impl BrokerHandoff {
    /// A handoff naming `endpoint` with a fresh token no Broker holds, for a
    /// test of how a harness lowers one onto its own seam.
    pub(crate) fn for_tests(endpoint: &str) -> Self {
        Self::for_tests_as(endpoint, BrokerRole::Agent)
    }

    /// As [`Self::for_tests`], handed to an Agent that is `role` to the
    /// Broker.
    pub(crate) fn for_tests_as(endpoint: &str, role: BrokerRole) -> Self {
        Self {
            endpoint: BrokerEndpoint(endpoint.to_owned()),
            token: BrokerToken::mint(),
            profile: BrokerProfile::new(role, true),
            memories: MemoryIndex::default(),
            roots: Vec::new(),
            own_session: OwnSession::Moves,
            native_subagents: NativeSubagents::Reported,
            calls: BrokerCalls::default(),
        }
    }

    /// As [`Self::for_tests_as`], for a Provider that cannot Move its own
    /// Session.
    pub(crate) fn not_moving(mut self) -> Self {
        self.own_session = OwnSession::Stays;
        self
    }
}

/// The Session a Broker call is made for, and so the one every Tool acts for.
/// The token a request presented resolves it before any Tool runs, to the
/// Session that token names; a call that names the Agent making it more
/// exactly is then attributed to that Agent's Session
/// ([`BrokerCaller::attributed`]). This is the one answer a Tool has to "which
/// Session is calling", so none re-reads a header or a call's metadata, and
/// the one answer the Broker has to which Tools that caller is offered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BrokerCaller {
    session_id: SessionId,
    role: BrokerRole,
    /// The Session whose brokered Subagents it works with.
    delegates_as: SessionId,
    /// Why it may be a native Subagent of the Session it stands for, where that
    /// cannot be told.
    unplaced: Option<Unplaced>,
    /// Why a Codex-style thread-attributed call could not be placed with
    /// certainty onto a known Session on this connection.
    uncertain_thread: Option<UncertainThread>,
}

/// Why a call's calling Session could not be confirmed with certainty on a
/// thread-attributed connection (such as Codex).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UncertainThread {
    /// `_meta.threadId` named a thread that is neither the root session's own
    /// confirmed thread nor any known native Subagent riding this connection.
    UnknownThread,
    /// `_meta.threadId` was present but not a string.
    MalformedThread,
    /// A native Subagent is at work on this shared connection and the call did
    /// not identify which thread made it.
    MissingWhileSubagentActive,
}

/// How a call names the Agent that made it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CallNames {
    /// By its Provider's own identity for that Agent (`_meta.threadId`).
    pub(crate) agent: Option<ProviderSubagentId>,
    /// By the root session thread id sent beside `agent` (`_meta.sessionId`).
    pub(crate) root_session: Option<ProviderSubagentId>,
    /// Whether `_meta.threadId` was present with a non-string value.
    pub(crate) malformed_agent: bool,
    /// By the tool use the call is, which its Provider's own stream places.
    pub(crate) tool_use: Option<String>,
}

/// Why a call may be a native Subagent's as well as its parent's: nothing the
/// harness said of it tells, or not in time. It is answered with what a native
/// Subagent may have, which is the least either may.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Unplaced {
    harness: &'static Harness,
    /// Whether it named the tool use the call is, though not yet whose it was.
    named: bool,
}

impl Unplaced {
    /// What is said to whoever called `tool`, which its own subagents may not.
    pub(crate) fn refusal(self, tool: &str) -> String {
        let name = self.harness.name;
        let (since, until) = if self.named {
            (
                format!("{name} has yet to say whose it was"),
                "Call it again".to_owned(),
            )
        } else {
            (
                format!("{name} did not say which of your tool calls it was"),
                format!(
                    "Call it again once none of your own subagents is at work, or have the user {}",
                    self.harness.remedy
                ),
            )
        };
        format!(
            "{tool} was not done: it is not for your own subagents, and Shaman could not tell \
             whether you or one of them made this call, since {since}. {until}."
        )
    }
}

impl BrokerCaller {
    pub(crate) fn session_id(self) -> SessionId {
        self.session_id
    }

    /// The Session whose brokered Subagents the calling Agent spawns, reads,
    /// waits on and stops: its own, or where its Provider has no way to hand a
    /// native Subagent a Report, the one whose connection it rides, which every
    /// Report of one it spawned reaches.
    pub(crate) fn delegates_as(self) -> SessionId {
        self.delegates_as
    }

    /// Why this may be a native Subagent of the Session it stands for, where
    /// that cannot be told.
    pub(crate) fn unplaced(self) -> Option<Unplaced> {
        self.unplaced
    }

    /// Refusal message when `tool` requires certain Session attribution and
    /// Shaman could not confirm which Session on this connection made the call.
    pub(crate) fn uncertain_attribution_refusal(self, tool: &str) -> Option<String> {
        if let Some(unplaced) = self.unplaced {
            let name = unplaced.harness.name;
            let (since, until) = if unplaced.named {
                (
                    format!("{name} has yet to say which session made this tool call"),
                    "Call it again".to_owned(),
                )
            } else {
                (
                    format!("{name} did not say which of your tool calls it was"),
                    format!(
                        "Call it again once none of your own subagents is at work, or have the \
                         user {}",
                        unplaced.harness.remedy
                    ),
                )
            };
            return Some(format!(
                "{tool} was not done: Shaman could not confirm which session made this call, \
                 since {since}. {until}."
            ));
        }
        let reason = match self.uncertain_thread? {
            UncertainThread::UnknownThread => {
                "the call named a thread that is neither this session's confirmed thread nor a \
                 known native subagent riding this connection"
            }
            UncertainThread::MalformedThread => "the call carried an invalid thread identifier",
            UncertainThread::MissingWhileSubagentActive => {
                "a native subagent is at work on this connection and the call did not identify \
                 which thread made it"
            }
        };
        Some(format!(
            "{tool} was not done: Shaman could not confirm which session made this call because \
             {reason}."
        ))
    }

    /// What the calling Agent is to the Broker.
    pub(crate) fn role(self) -> BrokerRole {
        self.role
    }

    /// Who a call presenting this caller's token is made for, given `agent`:
    /// the Provider's own identity for the Agent making the call, where the
    /// call names one — as a Codex thread names itself in every call it
    /// makes. A native Subagent rides its parent's Provider connection, and so
    /// presents the token that connection was handed; when `agent` names a
    /// native Subagent riding this token's connection, the call is that
    /// Subagent's. Anything else — no identity, or one naming no such
    /// Subagent — leaves the call the token's Session's, so a call's metadata
    /// can only narrow its caller to an Agent the token's connection serves,
    /// never reach past it (ADR 0035). A native Subagent is no top-level
    /// Session, so a call narrowed to one is no Sidekick's whatever its
    /// token's Session is; one beneath a Subagent a Peer spawned here stands
    /// in that Peer's tree as surely as its parent does.
    fn attributed(self, agent: Option<&ProviderSubagentId>, sessions: &SessionStore) -> Self {
        let Some(agent) = agent else {
            return self;
        };
        match sessions.native_subagent_riding(self.session_id, agent) {
            Some(session_id) => {
                tracing::debug!(
                    token_session_id = %self.session_id,
                    %session_id,
                    subagent = agent.as_str(),
                    "a Broker call is attributed to the native Subagent that made it"
                );
                Self {
                    session_id,
                    role: self.role.beneath(),
                    delegates_as: session_id,
                    unplaced: None,
                    uncertain_thread: None,
                }
            }
            None => self,
        }
    }

    /// Attributes a call on a connection that does not undertake tool-use
    /// matching (such as Codex), recording [`UncertainThread`] whenever the
    /// calling session cannot be confirmed with certainty so tools like
    /// `preview_visual` never leak into a parent or wrong session.
    fn attributed_with_certainty(self, names: &CallNames, sessions: &SessionStore) -> Self {
        if names.malformed_agent {
            return Self {
                uncertain_thread: Some(UncertainThread::MalformedThread),
                ..self
            };
        }
        if let Some(agent) = names.agent.as_ref() {
            let found = self.attributed(Some(agent), sessions);
            if found.session_id != self.session_id {
                return found;
            }
            // The thread is not a known native subagent. It is confirmed as
            // the root session only when `_meta.sessionId` matches `threadId`.
            if names.root_session.as_ref() == Some(agent) {
                return Self {
                    uncertain_thread: None,
                    ..self
                };
            }
            return Self {
                uncertain_thread: Some(UncertainThread::UnknownThread),
                ..self
            };
        }
        if sessions.has_native_subagent_at_work(self.session_id) {
            return Self {
                uncertain_thread: Some(UncertainThread::MissingWhileSubagentActive),
                ..self
            };
        }
        Self {
            uncertain_thread: None,
            ..self
        }
    }

    /// Who a call presenting this caller's token is made for, as the call
    /// `names` whoever made it and `calls` says whose tool use it is.
    ///
    /// One that names its tool use is the Session's own only once its Provider
    /// has said so. Word of it and the call come by different ways, and so does
    /// word that a native Subagent began: that none is known to be at work says
    /// nothing of a call yet to be told of. Such a call is waited on no longer
    /// than `within`, and then answered as a native Subagent's
    /// ([`BrokerCaller::unplaced`]). One said to be a native Subagent's is never
    /// its parent's, known here or not. A tool use whose call came before is the
    /// Session's own again, as where its harness asks twice, only where it was
    /// and no native Subagent is at work.
    ///
    /// Nothing is ever said of a call that names no tool use, so it is waited on
    /// for nothing: it is the Session's own while no native Subagent is at work,
    /// and answered as one's while one is. An Agent a call names itself is read
    /// only where its Provider undertook to say nothing, as Codex does.
    pub(crate) async fn made_by(
        self,
        names: &CallNames,
        calls: &BrokerCalls,
        sessions: &SessionStore,
        within: Duration,
    ) -> Self {
        let Some(harness) = calls.undertaken() else {
            return self.attributed_with_certainty(names, sessions);
        };
        let has_one_at_work = || {
            sessions.has_native_subagent_at_work(self.session_id)
                || calls.has_one_yet_to_be_known(within, |subagent| {
                    sessions
                        .native_subagent_riding(self.session_id, subagent)
                        .is_some()
                })
        };
        let Some(id) = &names.tool_use else {
            harness.named_none();
            return if has_one_at_work() {
                self.unplaced_by(harness, false)
            } else {
                self
            };
        };
        let deadline = tokio::time::Instant::now() + within;
        let agent = match calls.take_within(id, within).await {
            Known::MadeBy(CallMaker::Own) => return self,
            Known::Came(CallMaker::Own) if !has_one_at_work() => return self,
            Known::MadeBy(CallMaker::Subagent(agent)) => agent,
            Known::Came(_) => return self.unplaced_by(harness, true),
            Known::Untold => {
                tracing::warn!(
                    session_id = %self.session_id,
                    tool_use = id,
                    "{} did not say in time who made a Broker call, so it is answered as though a \
                     native Subagent made it",
                    harness.name
                );
                return self.unplaced_by(harness, true);
            }
        };
        // Its Provider may have said so before its Session was begun.
        loop {
            let found = self.attributed(Some(&agent), sessions);
            if found.session_id != self.session_id {
                return Self {
                    // No Provider whose calls are matched so offers a way to
                    // hand one of its Subagents a Report.
                    delegates_as: self.delegates_as,
                    ..found
                };
            }
            if tokio::time::Instant::now() >= deadline {
                return self.unplaced_by(harness, true);
            }
            tokio::time::sleep(LOOKED_FOR_EVERY.min(within)).await;
        }
    }

    fn unplaced_by(self, harness: &'static Harness, named: bool) -> Self {
        Self {
            role: self.role.beneath(),
            unplaced: Some(Unplaced { harness, named }),
            uncertain_thread: None,
            ..self
        }
    }
}

/// How often a native Subagent just begun is looked for.
const LOOKED_FOR_EVERY: Duration = Duration::from_millis(10);

/// Grants Provider Sessions access to the Broker, and answers which Session a
/// presented token names. Cloned into whatever starts Provider connections and
/// into the endpoint; every clone reads and writes one registry.
#[derive(Clone)]
pub(crate) struct BrokerAccess {
    endpoint: BrokerEndpoint,
    /// Read at every grant and every request rather than once, so turning the
    /// Broker off reaches the next Provider start and the very next request.
    settings: watch::Receiver<SettingsSnapshot>,
    /// Whose Sessions' Agents are Sidekicks.
    sidekick: SidekickWorkspace,
    /// Where a Sidekick's handoff reads what it begins knowing of Memories.
    memories: MemoryStore,
    /// How a Sidekick's handoff tells the Workspace Roots its Clones may go
    /// in from those they may not.
    clone_roots: CloneRoots,
    /// What a caller's reach of a Forge is read from, for the note its Agent
    /// is told; none for a Server built without one.
    forge: Option<ForgeStanding>,
    live: Arc<Mutex<LiveTokens>>,
}

#[derive(Default)]
struct LiveTokens {
    next_id: u64,
    tokens: HashMap<u64, LiveToken>,
}

struct LiveToken {
    token: BrokerToken,
    caller: BrokerCaller,
    /// The note the token's Agent is told, as the Broker's MCP `initialize`
    /// answers it, where it answers that rather than its brief instructions.
    note: Option<Arc<str>>,
    calls: BrokerCalls,
}

/// What a live token names.
pub(crate) struct Presented {
    /// The Session it was minted for.
    pub(crate) caller: BrokerCaller,
    /// The note its Agent is told where the Broker's MCP `initialize` answers
    /// it.
    pub(crate) note: Option<Arc<str>>,
    /// What its Provider says of who makes its calls.
    pub(crate) calls: BrokerCalls,
}

impl BrokerAccess {
    pub(crate) fn new(
        endpoint: String,
        settings: watch::Receiver<SettingsSnapshot>,
        sidekick: SidekickWorkspace,
        memories: MemoryStore,
    ) -> Self {
        Self {
            endpoint: BrokerEndpoint(endpoint),
            settings,
            sidekick,
            memories,
            clone_roots: CloneRoots::new(None, None, std::time::Duration::ZERO),
            forge: None,
            live: Arc::default(),
        }
    }

    /// Has a Sidekick's handoff name only the Workspace Roots its Clones may
    /// go in, as `clone_roots` tells them: never one naming Shaman's own data
    /// directory.
    pub(crate) fn with_clone_roots(mut self, clone_roots: CloneRoots) -> Self {
        self.clone_roots = clone_roots;
        self
    }

    /// Reads how far each Agent reaches a Forge, as it is started, from
    /// `forge`.
    pub(crate) fn with_forge(mut self, forge: ForgeStanding) -> Self {
        self.forge = Some(forge);
        self
    }

    /// Whether the user has left the Broker on.
    pub(crate) fn is_enabled(&self) -> bool {
        self.settings.borrow().settings.broker.enabled
    }

    /// Mints a token naming `session` for one Provider connection, live
    /// until the returned grant is dropped, and fixes what its Agent is to the
    /// Broker from where `session` stands as it is started — in a tree `head`
    /// heads — and its note from what that Agent is offered as
    /// `broker.crossWorkspaceSubagents` stands now — and, for a
    /// Sidekick, what it begins knowing of Memories, from what the Server
    /// keeps now. `terms` fix what the Agent is told `move_session` reaches
    /// and what the Broker's MCP `initialize` tells it. Nothing while the
    /// Broker is off, so a Provider started then is handed no endpoint at all
    /// — a Sidekick's no more than any other.
    pub(crate) async fn grant(
        &self,
        session: &Session,
        head: TreeHead,
        terms: GrantTerms,
    ) -> Option<BrokerGrant> {
        // Whether or not the Broker is on: it may be turned on later, when
        // the Session's Agent has had its remotes to itself.
        if let Some(forge) = &self.forge {
            forge.pin(session).await;
        }
        if !self.is_enabled() {
            return None;
        }
        let session_id = session.id;
        let role = BrokerRole::of(session, &self.sidekick, head);
        if let Some(forge) = &self.forge {
            forge.learn(session);
        }
        let profile =
            BrokerProfile::reading(session_id, role, &self.settings, self.forge.as_ref()).await;
        let (memories, roots) = match role {
            BrokerRole::Sidekick => {
                let roots = self.settings.borrow().settings.workspace.roots.clone();
                (
                    self.memory_index().await,
                    self.clone_roots.open_to_clones(roots).await,
                )
            }
            BrokerRole::Agent | BrokerRole::PeersSubagent => (MemoryIndex::default(), Vec::new()),
        };
        let handoff = BrokerHandoff {
            endpoint: self.endpoint.clone(),
            token: BrokerToken::mint(),
            profile,
            memories,
            roots,
            own_session: terms.own_session,
            native_subagents: terms.native_subagents,
            calls: BrokerCalls::default(),
        };
        let id = {
            let mut live = self.live.lock().expect("Broker token lock is not poisoned");
            let id = live.next_id;
            live.next_id += 1;
            live.tokens.insert(
                id,
                LiveToken {
                    token: handoff.token.clone(),
                    caller: BrokerCaller {
                        session_id,
                        role,
                        delegates_as: session_id,
                        unplaced: None,
                        uncertain_thread: None,
                    },
                    note: match terms.instructions {
                        McpInstructions::Brief => None,
                        McpInstructions::Note => Some(handoff.served_note()),
                    },
                    calls: handoff.calls.clone(),
                },
            );
            id
        };
        Some(BrokerGrant {
            live: self.live.clone(),
            id,
            handoff,
        })
    }

    /// What a Sidekick started now begins knowing of Memories. Where the
    /// Server's own storage cannot say, the Log is told and the Sidekick is
    /// told nothing of Memories, as though there were none, rather than its
    /// start failing: it may still search for them.
    async fn memory_index(&self) -> MemoryIndex {
        self.memories.index().await.unwrap_or_else(|error| {
            tracing::warn!(
                "could not read the Memory index for a Sidekick's instructions: {error}"
            );
            MemoryIndex::default()
        })
    }

    /// What the live token `headers` present as a bearer credential names, or
    /// nothing for a token never minted, one already retired, or none at all.
    /// Every live token is compared in constant time, so how long the answer
    /// takes says nothing about how close a guess came.
    pub(crate) fn presented(&self, headers: &HeaderMap) -> Option<Presented> {
        let presented = headers.get(AUTHORIZATION)?.to_str().ok()?;
        let (scheme, token) = presented.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("bearer") {
            return None;
        }
        let token = token.trim().as_bytes();
        self.live
            .lock()
            .expect("Broker token lock is not poisoned")
            .tokens
            .values()
            .find(|live| bool::from(live.token.0.as_bytes().ct_eq(token)))
            .map(|live| Presented {
                caller: live.caller,
                note: live.note.clone(),
                calls: live.calls.clone(),
            })
    }
}

/// One live token and the handoff carrying it, held beside the Provider
/// connection it was minted for. Dropping it retires the token, so a
/// connection that closes by any path — lost, replaced, or shut down — can
/// never leave its token answering.
pub(crate) struct BrokerGrant {
    live: Arc<Mutex<LiveTokens>>,
    id: u64,
    handoff: BrokerHandoff,
}

impl BrokerGrant {
    pub(crate) fn handoff(&self) -> &BrokerHandoff {
        &self.handoff
    }
}

impl Drop for BrokerGrant {
    fn drop(&mut self) {
        // Never panic in a destructor: a poisoned lock still holds the map.
        let mut live = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        live.tokens.remove(&self.id);
    }
}

impl fmt::Debug for BrokerGrant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrokerGrant")
            .field("handoff", &self.handoff)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;
    use crate::{
        memories::{IndexedMemory, WrittenMemory},
        protocol::{BrokerSettings, EffectiveSettings, Workspace},
        storage::StorageRepository,
    };

    /// The terms a Native Provider is granted the Broker on.
    const TERMS: GrantTerms = GrantTerms {
        own_session: OwnSession::Moves,
        native_subagents: NativeSubagents::Reported,
        instructions: McpInstructions::Brief,
    };

    impl BrokerAccess {
        /// The caller `headers` present, as the Broker's gate reads it.
        fn presented_caller(&self, headers: &HeaderMap) -> Option<BrokerCaller> {
            self.presented(headers).map(|presented| presented.caller)
        }
    }

    fn settings(enabled: bool) -> SettingsSnapshot {
        SettingsSnapshot {
            settings: EffectiveSettings {
                broker: BrokerSettings {
                    enabled,
                    ..BrokerSettings::default()
                },
                ..EffectiveSettings::default()
            },
            ..SettingsSnapshot::default()
        }
    }

    /// The Broker's access on a Server whose data root is a directory of its
    /// own, held for as long as the access is.
    struct Access {
        access: BrokerAccess,
        settings: watch::Sender<SettingsSnapshot>,
        sidekick: SidekickWorkspace,
        memories: MemoryStore,
        _data: tempfile::TempDir,
    }

    impl std::ops::Deref for Access {
        type Target = BrokerAccess;

        fn deref(&self) -> &BrokerAccess {
            &self.access
        }
    }

    async fn access(enabled: bool) -> Access {
        let (settings, receiver) = watch::channel(settings(enabled));
        let data = tempfile::tempdir().expect("create a data root");
        let sidekick = SidekickWorkspace::beside(data.path()).expect("read the data root");
        let memories = MemoryStore::new(
            StorageRepository::open(data.path())
                .await
                .expect("open the data root's database"),
        );
        Access {
            access: BrokerAccess::new(
                "http://127.0.0.1:1/broker".to_owned(),
                receiver,
                sidekick.clone(),
                memories.clone(),
            ),
            settings,
            sidekick,
            memories,
            _data: data,
        }
    }

    /// A top-level Session working anywhere but the Sidekick Workspace.
    fn ordinary() -> Session {
        Session::for_tests(Workspace::directory(std::path::PathBuf::from("elsewhere")))
    }

    fn presenting(authorization: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(authorization).expect("a valid header value"),
        );
        headers
    }

    #[tokio::test]
    async fn a_granted_token_names_its_session_until_the_grant_is_dropped() {
        let access = access(true).await;
        let session = ordinary();
        let session_id = session.id;
        let grant = access
            .grant(&session, TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        let headers = presenting(&grant.handoff().token().bearer());

        assert_eq!(
            access
                .presented_caller(&headers)
                .map(BrokerCaller::session_id),
            Some(session_id)
        );
        assert_eq!(
            access.presented_caller(&presenting(&format!(
                "bearer {}",
                grant.handoff().token().secret()
            ))),
            Some(BrokerCaller {
                session_id,
                role: BrokerRole::Agent,
                delegates_as: session_id,
                unplaced: None,
                uncertain_thread: None,
            }),
            "the authentication scheme is matched regardless of case"
        );
        drop(grant);
        assert_eq!(
            access.presented_caller(&headers),
            None,
            "a retired token names no one"
        );
    }

    #[tokio::test]
    async fn every_grant_mints_a_token_of_its_own() {
        let access = access(true).await;
        let session = ordinary();
        let session_id = session.id;
        let first = access
            .grant(&session, TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        let second = access
            .grant(&session, TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        assert_ne!(first.handoff().token(), second.handoff().token());
        assert_eq!(first.handoff().endpoint(), second.handoff().endpoint());

        drop(first);
        assert_eq!(
            access.presented_caller(&presenting(&second.handoff().token().bearer())),
            Some(BrokerCaller {
                session_id,
                role: BrokerRole::Agent,
                delegates_as: session_id,
                unplaced: None,
                uncertain_thread: None,
            }),
            "retiring one connection's token leaves the next one's live"
        );
    }

    /// A Native Provider appends the Agent's whole note to its instructions itself, so the
    /// Broker's MCP `initialize` tells it only its brief instructions; an ACP Provider, which may
    /// have no other way to be told, is told the note there, naming each Tool bare.
    #[tokio::test]
    async fn only_a_grant_on_terms_asking_for_it_has_initialize_tell_the_note() {
        let access = access(true).await;
        let native = access
            .grant(&ordinary(), TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        let acp = access
            .grant(
                &ordinary(),
                TreeHead::ThisServer,
                GrantTerms {
                    own_session: OwnSession::Stays,
                    native_subagents: NativeSubagents::Unreported,
                    instructions: McpInstructions::Note,
                },
            )
            .await
            .expect("the Broker is on");
        let note = |grant: &BrokerGrant| {
            access
                .presented(&presenting(&grant.handoff().token().bearer()))
                .expect("a live token")
                .note
        };
        assert_eq!(note(&native), None);
        let told = note(&acp).expect("the ACP Provider's Agent is told the note");
        assert!(told.contains(" spawn_subagent, "), "{told}");
        assert!(
            told.contains("your own Provider cannot Move your Session"),
            "{told}"
        );
        assert!(
            told.contains("prefer spawn_subagent for Subagents"),
            "{told}"
        );
    }

    #[tokio::test]
    async fn nothing_is_granted_while_the_broker_is_off() {
        let access = access(false).await;
        assert!(
            access
                .grant(&ordinary(), TreeHead::ThisServer, TERMS)
                .await
                .is_none()
        );
        let sidekick = Session::for_tests(Workspace::directory(
            access
                .sidekick
                .ensure()
                .expect("make the Sidekick Workspace"),
        ));
        assert!(
            access
                .grant(&sidekick, TreeHead::ThisServer, TERMS)
                .await
                .is_none(),
            "a Sidekick's Session is handed nothing either"
        );
        access.settings.send_replace(settings(true));
        assert!(
            access
                .grant(&ordinary(), TreeHead::ThisServer, TERMS)
                .await
                .is_some(),
            "turning the Broker back on reaches the very next grant"
        );
    }

    #[tokio::test]
    async fn an_unknown_or_malformed_credential_names_no_one() {
        let access = access(true).await;
        let grant = access
            .grant(&ordinary(), TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        for refused in [
            "Bearer made-up".to_owned(),
            grant.handoff().token().secret().to_owned(),
            format!("Basic {}", grant.handoff().token().secret()),
            "Bearer".to_owned(),
        ] {
            assert_eq!(
                access.presented_caller(&presenting(&refused)),
                None,
                "{refused:?}"
            );
        }
        assert_eq!(access.presented_caller(&HeaderMap::new()), None);
    }

    #[tokio::test]
    async fn a_handoff_never_prints_its_token() {
        let access = access(true).await;
        let grant = access
            .grant(&ordinary(), TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        let printed = format!("{grant:?}");
        assert!(!printed.contains(grant.handoff().token().secret()));
        assert!(printed.contains("http://127.0.0.1:1/broker"));
    }

    #[tokio::test]
    async fn a_top_level_session_of_the_sidekick_workspace_is_granted_as_a_sidekick() {
        let access = access(true).await;
        let root = access
            .sidekick
            .ensure()
            .expect("make the Sidekick Workspace");
        let sidekick = Session::for_tests(Workspace::directory(root.clone()));
        let subagent = Session {
            parent: Some(sidekick.id),
            ..Session::for_tests(Workspace::directory(root))
        };

        assert_eq!(
            granted_role(&access, &sidekick).await,
            Some(BrokerRole::Sidekick)
        );
        assert_eq!(
            granted_role(&access, &subagent).await,
            Some(BrokerRole::Agent),
            "a Sidekick's Subagent is no Sidekick, though it works in the same directory"
        );
        assert_eq!(
            granted_role(&access, &ordinary()).await,
            Some(BrokerRole::Agent)
        );
    }

    /// A Subagent a Peer spawned here, and any beneath it, is a Peer's
    /// Subagent to the Broker wherever it works — the Sidekick Workspace's
    /// place among them — and a native Subagent's call it carries is too.
    #[tokio::test]
    async fn a_session_in_a_tree_a_peer_heads_is_granted_as_a_peers_subagent() {
        let access = access(true).await;
        let root = access
            .sidekick
            .ensure()
            .expect("make the Sidekick Workspace");
        for session in [
            ordinary(),
            Session::for_tests(Workspace::directory(root.clone())),
        ] {
            let grant = access
                .grant(&session, TreeHead::Peer, TERMS)
                .await
                .expect("the Broker is on");
            assert_eq!(
                access
                    .presented_caller(&presenting(&grant.handoff().token().bearer()))
                    .map(BrokerCaller::role),
                Some(BrokerRole::PeersSubagent)
            );
        }
    }

    /// A Subagent a Peer spawned here, and one spawned beneath it here, are
    /// read off the Session store as standing in that Peer's tree, granted
    /// as a Peer's Subagent, and offered through the very readings the
    /// Broker lists and dispatches by: never `list_remotes` nor an `origin`,
    /// and a `directory` on `spawn_subagent` exactly while this Server's own
    /// `broker.crossWorkspaceSubagents` is on, read as each request is.
    #[tokio::test]
    async fn a_peers_subagents_and_those_beneath_them_reach_no_remote_and_directories_as_set_here()
    {
        use crate::broker::tools::BrokerTool;
        use crate::storage::{RestoredSessions, StorageRepository, StorageWriter};

        let access = access(true).await;
        let workspace = tempfile::tempdir().expect("create a Workspace");
        let mut peers = crate::sessions::restoration_tests::persisted(workspace.path(), None);
        let remote_parent = crate::protocol::RemoteParent {
            peer_fingerprint: "their-key".to_owned(),
            peer_name: "laptop".to_owned(),
            parent_session_id: crate::protocol::SessionId::new(),
            root_session_id: crate::protocol::SessionId::new(),
            delegator_name: None,
            subagent_name: None,
            ancestor_depth: 1,
            origin_max_depth: 4,
            origin_max_concurrent: 10,
            forge: Default::default(),
        };
        peers.snapshot.session.remote_parent = Some(remote_parent.clone());
        peers.summary.session.remote_parent = Some(remote_parent);
        let beneath = crate::sessions::restoration_tests::persisted(
            workspace.path(),
            Some(peers.snapshot.session.id),
        );
        let sessions = [
            peers.snapshot.session.clone(),
            beneath.snapshot.session.clone(),
        ];
        let (writer, sink) = StorageWriter::spawn(
            StorageRepository::open(access._data.path())
                .await
                .expect("open the data root's database"),
        );
        let store = SessionStore::new(
            RestoredSessions {
                readable: vec![peers, beneath],
                ..Default::default()
            },
            sink,
            Vec::new(),
            Default::default(),
        );

        for session in &sessions {
            access.settings.send_modify(|snapshot| {
                snapshot.settings.broker.cross_workspace_subagents = true;
            });
            let head = if store.stands_beneath_a_peer(session.id) {
                TreeHead::Peer
            } else {
                TreeHead::ThisServer
            };
            let grant = access
                .grant(session, head, TERMS)
                .await
                .expect("the Broker is on");
            let caller = access
                .presented_caller(&presenting(&grant.handoff().token().bearer()))
                .expect("a live token");
            assert_eq!(caller.role(), BrokerRole::PeersSubagent);
            let note = grant.handoff().instruction_note(str::to_owned);
            assert!(
                !note.contains("list_remotes") && note.contains("`directory`"),
                "{note}"
            );
            for setting in [true, false] {
                access.settings.send_modify(|snapshot| {
                    snapshot.settings.broker.cross_workspace_subagents = setting;
                });
                let profile = BrokerProfile::reading(
                    caller.session_id(),
                    caller.role(),
                    &access.settings.subscribe(),
                    None,
                )
                .await;
                assert!(!BrokerTool::ListRemotes.is_offered_to(profile));
                let properties =
                    |tool: BrokerTool| tool.input_schema(profile)["properties"].clone();
                for tool in [
                    BrokerTool::ListProviders,
                    BrokerTool::ListWorkspaces,
                    BrokerTool::SpawnSubagent,
                    BrokerTool::MoveSession,
                ] {
                    assert!(properties(tool).get("origin").is_none(), "{}", tool.name());
                }
                assert_eq!(
                    properties(BrokerTool::SpawnSubagent)
                        .get("directory")
                        .is_some(),
                    setting,
                    "a `directory` follows this Server's own Setting"
                );
            }
        }
        drop(store);
        writer.shutdown().await.expect("stop the writer");
    }

    /// How far each profile reaches, as ADR 0042 as amended tables it.
    #[test]
    fn each_profile_reaches_as_its_role_and_the_setting_say() {
        let reach = |role, setting| {
            let profile = BrokerProfile::new(role, setting);
            (profile.reaches_directories(), profile.reaches_remotes())
        };
        assert_eq!(reach(BrokerRole::Sidekick, true), (true, true));
        assert_eq!(reach(BrokerRole::Sidekick, false), (true, true));
        assert_eq!(reach(BrokerRole::Agent, true), (true, true));
        assert_eq!(reach(BrokerRole::Agent, false), (false, false));
        assert_eq!(reach(BrokerRole::PeersSubagent, true), (true, false));
        assert_eq!(reach(BrokerRole::PeersSubagent, false), (false, false));
    }

    /// What `session`'s Agent is to the Broker, as the token a grant for it
    /// mints resolves.
    async fn granted_role(access: &Access, session: &Session) -> Option<BrokerRole> {
        let grant = access
            .grant(session, TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        access
            .presented_caller(&presenting(&grant.handoff().token().bearer()))
            .map(BrokerCaller::role)
    }

    /// A Sidekick's grant carries the titles of the Memories most recently
    /// changed as they stand when it is minted; any other Agent's carries
    /// none, though there are Memories to tell of.
    #[tokio::test]
    async fn a_sidekicks_grant_carries_the_memories_kept_as_it_is_minted_and_no_other_does() {
        let access = access(true).await;
        let root = access
            .sidekick
            .ensure()
            .expect("make the Sidekick Workspace");
        let sidekick = Session::for_tests(Workspace::directory(root));
        let memories = |grant: &BrokerGrant| grant.handoff().memories.clone();

        let before = access
            .grant(&sidekick, TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        assert_eq!(memories(&before), MemoryIndex::default());
        let kept = access
            .memories
            .store(WrittenMemory {
                title: "How the user reviews",
                body: "Never squash.",
                tags: Vec::new(),
            })
            .await
            .expect("store a Memory");
        assert_eq!(
            memories(&before),
            MemoryIndex::default(),
            "a grant already minted is not told of a Memory stored since"
        );
        let after = access
            .grant(&sidekick, TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        assert_eq!(
            memories(&after),
            MemoryIndex {
                recent: vec![IndexedMemory {
                    id: kept.id,
                    title: "How the user reviews".to_owned(),
                }],
                older: 0,
            }
        );
        let ordinary = access
            .grant(&ordinary(), TreeHead::ThisServer, TERMS)
            .await
            .expect("the Broker is on");
        assert_eq!(memories(&ordinary), MemoryIndex::default());
    }

    #[test]
    fn uncertain_attribution_refuses_session_scoped_tools_for_unplaced_and_codex_threads() {
        let session_id = SessionId::new();
        let base = BrokerCaller {
            session_id,
            role: BrokerRole::Agent,
            delegates_as: session_id,
            unplaced: None,
            uncertain_thread: None,
        };
        assert!(
            base.uncertain_attribution_refusal("preview_visual")
                .is_none()
        );

        static CLAUDE_HARNESS: crate::broker::calls::Harness = crate::broker::calls::Harness {
            name: "Claude Code",
            remedy: "update Claude Code",
        };
        for named in [false, true] {
            let unplaced = base.unplaced_by(&CLAUDE_HARNESS, named);
            let refusal = unplaced
                .uncertain_attribution_refusal("preview_visual")
                .expect("unplaced caller must be refused");
            assert!(
                refusal.contains("could not confirm which session made this call"),
                "{refusal}"
            );
            assert!(
                !refusal.contains("not for your own subagents"),
                "preview_visual IS for subagents: {refusal}"
            );
        }

        for reason in [
            UncertainThread::UnknownThread,
            UncertainThread::MalformedThread,
            UncertainThread::MissingWhileSubagentActive,
        ] {
            let uncertain = BrokerCaller {
                uncertain_thread: Some(reason),
                ..base
            };
            let refusal = uncertain
                .uncertain_attribution_refusal("preview_visual")
                .expect("uncertain thread must be refused");
            assert!(
                refusal.contains("could not confirm which session made this call"),
                "{refusal}"
            );
        }
    }
}
