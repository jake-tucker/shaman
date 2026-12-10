//! How a Session stands to the Broker's Forge Tools (ADR-0112): the Workspace
//! it works in, the repositories it was pinned to, whether it is a
//! Subagent's, and how far its Agent may change anything at all.
//!
//! All of it is read of the whole tree. A Session is read-only where its own
//! Approval Posture says so, or that of any Session above it: a Subagent on
//! another Provider reads its spawner's posture through a table that cannot
//! say read-only (ADR-0036), and one that may change nothing must not change
//! it by delegating. A posture only a newer Server knows is read-only, as is
//! none at all and a Session Shaman cannot place. Above a Subagent a Peer
//! spawned here stands that Peer's own tree, which says the same of itself
//! ([`SpawnerForgeReach`]).
//!
//! What a tree may change is pinned as its top-level Session begins, before
//! its Agent has run: whoever may write a Repository's configuration says
//! where its remotes lead, and that is the Agent too. A Subagent is held to
//! the pin of the Session heading its tree. One working in another Workspace
//! than that Session is held, besides, to what the latest top-level Session of
//! that Workspace was pinned to, and never to what is found there as it is
//! spawned, since the Agent spawning it may have made the place up.

use serde::{Deserialize, Serialize};

use crate::protocol::{
    AcpPermissions, ApprovalPosture, BrokerForgeWrites, ClaudePermissionMode, CodexSandboxMode,
    CopilotPermissions, ModelOptionValue, PinnedForgeRepository, Session, SessionId,
    SpawnerForgeReach, Workspace, WorkspaceId,
};

use super::{SessionStore, SessionStoreState};

/// The modes of ACP Providers that change nothing, as each names its own:
/// compared in lower case, with nothing but letters. A mode by any other name
/// may change things: an ACP Provider names its modes as it likes, and most
/// name one that does.
const READ_ONLY_MODES: [&str; 8] = [
    "plan",
    "planning",
    "readonly",
    "ask",
    "chat",
    "architect",
    "review",
    "reviewer",
];

/// What the option choosing such a mode is called, compared the same way.
const MODE_OPTIONS: [&str; 5] = [
    "mode",
    "agentmode",
    "sessionmode",
    "permissionmode",
    "approvalmode",
];

/// A remote of a Repository as a Session was pinned to it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct PinnedRemote {
    pub(crate) repository: PinnedForgeRepository,
    /// Everywhere it led then, its `pushurl` and every rewrite of either
    /// followed: each as the repository it is of, or as the URL itself where
    /// it is of none.
    #[serde(default)]
    pub(crate) leads_to: Vec<String>,
}

/// How a Session stands to the Broker's Forge Tools.
#[derive(Clone, Debug)]
pub(crate) struct ForgeStand {
    pub(crate) workspace: Workspace,
    /// Where its Agent works now.
    pub(crate) directory: std::path::PathBuf,
    pub(crate) subagent: bool,
    pub(crate) read_only: bool,
    /// What the Servers above this one hold it to, beside this one's Setting.
    pub(crate) writes: BrokerForgeWrites,
    /// The remotes it was pinned to.
    pub(crate) pinned: Vec<PinnedRemote>,
    /// Whether its Agent runs what it likes as its user does. One that does
    /// not must have nothing it wrote run for it by this Server.
    pub(crate) unrestricted: bool,
}

/// Whether an Agent under `posture` may change nothing.
fn changes_nothing(posture: &ApprovalPosture) -> bool {
    match posture {
        ApprovalPosture::Codex { sandbox_mode, .. } => matches!(
            sandbox_mode,
            CodexSandboxMode::ReadOnly | CodexSandboxMode::Unknown
        ),
        ApprovalPosture::Claude { permission_mode } => {
            *permission_mode == ClaudePermissionMode::Unknown
        }
        ApprovalPosture::Copilot { permissions } => *permissions == CopilotPermissions::Unknown,
        ApprovalPosture::Acp { permissions, .. } => *permissions == AcpPermissions::Unknown,
        ApprovalPosture::Unknown => true,
    }
}

/// Whether the Agent of `session` may, by its own posture, change nothing. One
/// with no posture is under one nobody can say, so it may not.
fn holds_read_only(session: &Session) -> bool {
    session
        .approval_posture
        .as_ref()
        .is_none_or(|posture| changes_nothing(&posture.value))
        || runs_in_a_read_only_mode(session)
}

/// `name` in lower case, with nothing but letters.
fn letters(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Whether `session` runs on an ACP Provider in a mode that changes nothing,
/// which such a Provider says as a Model Option rather than a posture
/// (ADR-0093). The option being there and saying no mode that can be read is
/// one too.
fn runs_in_a_read_only_mode(session: &Session) -> bool {
    let Some(selection) = &session.agent_selection else {
        return false;
    };
    if crate::protocol::NATIVE_PROVIDER_IDS.contains(&selection.provider.as_str()) {
        return false;
    }
    selection.options.iter().any(|option| {
        let named = letters(option.id.as_str());
        let mode = match &option.value {
            // A mode may be named by a URL, whose last part says which.
            ModelOptionValue::Select { choice } => letters(
                choice
                    .as_str()
                    .rsplit(['/', '#'])
                    .next()
                    .unwrap_or_default(),
            ),
            _ => String::new(),
        };
        if mode.is_empty() {
            return MODE_OPTIONS.contains(&named.as_str());
        }
        named.ends_with("mode") && READ_ONLY_MODES.contains(&mode.as_str())
    })
}

impl SessionStore {
    /// How `session_id` stands now; none for a Session not held here.
    pub(crate) fn forge_stand(&self, session_id: SessionId) -> Option<ForgeStand> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let session = &state.sessions.get(&session_id)?.snapshot.session;
        Some(ForgeStand {
            workspace: session.workspace.clone(),
            directory: session.execution_directory.path.clone(),
            subagent: session.is_subagent(),
            read_only: state.tree_is_read_only(session_id),
            writes: state.writes_allowed_above(session_id),
            pinned: state.pinned_above(session_id),
            unrestricted: session
                .approval_posture
                .as_ref()
                .is_some_and(|posture| super::posture::runs_unrestricted(&posture.value)),
        })
    }

    /// Whether the Agent of `session_id` runs what it likes as its user does:
    /// what nobody else's may have this Server run for it (ADR-0112). Not one
    /// whose posture cannot be told.
    pub(crate) fn runs_unrestricted(&self, session_id: SessionId) -> bool {
        self.forge_stand(session_id)
            .is_some_and(|stand| stand.unrestricted)
    }

    /// Whether `session_id` is to be pinned to what it may change on a Forge,
    /// and has yet to be: a top-level Session of this Server's own.
    pub(crate) fn wants_a_forge_pin(&self, session_id: SessionId) -> bool {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        !state.forge_pins.contains_key(&session_id)
            && state
                .sessions
                .get(&session_id)
                .is_some_and(|record| heads_a_tree_here(&record.snapshot.session))
    }

    /// Pins `session_id`, and every Subagent beneath it, to `remotes`, unless
    /// it is pinned already.
    pub(crate) fn pin_forge_remotes(&self, session_id: SessionId, remotes: Vec<PinnedRemote>) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.sessions.contains_key(&session_id) && !state.forge_pins.contains_key(&session_id) {
            self.storage.pin_forge_remotes(session_id, remotes.clone());
            state.forge_pins.insert(session_id, remotes);
        }
    }

    /// Takes up how far the Session on a Peer that spawned `session_id` here,
    /// and those above it there, may change things on a Forge: kept with the
    /// Subagent, for its Server to hold it to through any restart.
    pub(super) fn note_spawner_forge_reach(&self, session_id: SessionId, forge: SpawnerForgeReach) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(record) = state.sessions.get_mut(&session_id) else {
            return;
        };
        let mut moved = false;
        for parent in [
            record.snapshot.session.remote_parent.as_mut(),
            record.summary.session.remote_parent.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            moved |= *parent.forge != forge;
            *parent.forge = forge.clone();
        }
        if moved {
            record.unsaved.note_summary();
        }
    }
}

/// Whether `session` heads a tree of this Server's own.
fn heads_a_tree_here(session: &Session) -> bool {
    session.parent.is_none() && session.remote_parent.is_none()
}

impl SessionStoreState {
    /// The Session heading the tree `session_id` stands in, as far as this
    /// Server holds it; none where the tree cannot be followed to its head.
    fn head_of(&self, session_id: SessionId) -> Option<(SessionId, &Session)> {
        let mut at = session_id;
        for _ in 0..=self.sessions.len() {
            let session = &self.sessions.get(&at)?.snapshot.session;
            match session.parent {
                Some(parent) => at = parent,
                None => return Some((at, session)),
            }
        }
        None
    }

    /// Whether `session_id` or any Session above it may change nothing. One
    /// whose tree cannot be followed to its head may not.
    pub(super) fn tree_is_read_only(&self, session_id: SessionId) -> bool {
        let mut at = session_id;
        for _ in 0..=self.sessions.len() {
            let Some(record) = self.sessions.get(&at) else {
                return true;
            };
            let session = &record.snapshot.session;
            if holds_read_only(session)
                || session
                    .remote_parent
                    .as_ref()
                    .is_some_and(|parent| parent.forge.read_only)
            {
                return true;
            }
            match session.parent {
                Some(parent) => at = parent,
                None => return false,
            }
        }
        true
    }

    /// What the Servers above this one let the tree of `session_id` change.
    fn writes_allowed_above(&self, session_id: SessionId) -> BrokerForgeWrites {
        match self.head_of(session_id) {
            None => BrokerForgeWrites::ReadOnly,
            Some((_, head)) => head
                .remote_parent
                .as_ref()
                .map_or(BrokerForgeWrites::Full, |parent| parent.forge.writes),
        }
    }

    /// The remotes `session_id` is held to: those the Session heading its tree
    /// was pinned to, here or on its Peer, and where it works in another
    /// Workspace than that one, what the latest top-level Session there was.
    fn pinned_above(&self, session_id: SessionId) -> Vec<PinnedRemote> {
        let Some((head_id, head)) = self.head_of(session_id) else {
            return Vec::new();
        };
        let mut pinned = match &head.remote_parent {
            Some(parent) => parent
                .forge
                .repositories
                .iter()
                .map(|repository| PinnedRemote {
                    repository: repository.clone(),
                    leads_to: Vec::new(),
                })
                .collect(),
            None => self.forge_pins.get(&head_id).cloned().unwrap_or_default(),
        };
        let works_in = &self.sessions[&session_id].snapshot.session.workspace.id;
        if head.remote_parent.is_some() || head.workspace.id != *works_in {
            pinned.extend(self.latest_pin_in(works_in));
        }
        pinned
    }

    /// What the latest top-level Session of this Server's own working in
    /// `workspace` was pinned to.
    fn latest_pin_in(&self, workspace: &WorkspaceId) -> Vec<PinnedRemote> {
        self.forge_pins
            .iter()
            .filter_map(|(session_id, pinned)| {
                let record = self.sessions.get(session_id)?;
                let session = &record.snapshot.session;
                (heads_a_tree_here(session) && session.workspace.id == *workspace)
                    .then_some((record.summary.created_at, pinned))
            })
            .max_by_key(|(created_at, _)| *created_at)
            .map(|(_, pinned)| pinned.clone())
            .unwrap_or_default()
    }

    /// How far a Subagent on a Remote may change things on a Forge beneath
    /// `spawner`, `forge_writes` being this Server's own Setting: no further
    /// than `spawner` itself, whatever its Remote's own Setting says.
    pub(super) fn forge_reach_beneath(
        &self,
        spawner: SessionId,
        forge_writes: BrokerForgeWrites,
    ) -> SpawnerForgeReach {
        let mut repositories = Vec::new();
        for remote in self.pinned_above(spawner) {
            if !repositories.contains(&remote.repository) {
                repositories.push(remote.repository);
            }
        }
        SpawnerForgeReach {
            read_only: self.tree_is_read_only(spawner),
            writes: forge_writes.stricter(self.writes_allowed_above(spawner)),
            repositories,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        AgentSelection, ApprovalPostureApplication, CodexApprovalPolicy, ModelId,
        ModelOptionChoiceId, ModelOptionId, ModelOptionSelection, ProviderId,
        SessionApprovalPosture,
    };

    fn session() -> Session {
        Session::for_tests(Workspace::directory(std::env::temp_dir()))
    }

    fn under(value: ApprovalPosture) -> Session {
        Session {
            approval_posture: Some(SessionApprovalPosture {
                value,
                pinned: true,
                application: ApprovalPostureApplication::Applying,
                clamped: false,
            }),
            ..session()
        }
    }

    fn codex(sandbox_mode: CodexSandboxMode) -> ApprovalPosture {
        ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::Never,
            sandbox_mode,
        }
    }

    fn choosing(provider: &str, option: &str, value: ModelOptionValue) -> Session {
        Session {
            agent_selection: Some(AgentSelection {
                provider: ProviderId::new(provider),
                model: ModelId::new("m"),
                options: vec![ModelOptionSelection {
                    id: ModelOptionId::new(option),
                    value,
                }],
            }),
            ..under(ApprovalPosture::Acp {
                provider_id: ProviderId::new(provider),
                permissions: AcpPermissions::AllowAll,
            })
        }
    }

    fn in_mode(provider: &str, option: &str, mode: &str) -> Session {
        choosing(
            provider,
            option,
            ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new(mode),
            },
        )
    }

    /// A posture is read-only however far its Provider has taken it up, and
    /// one this build cannot read is.
    #[test]
    fn an_agent_whose_posture_changes_nothing_or_cannot_be_read_is_read_only() {
        for read_only in [
            codex(CodexSandboxMode::ReadOnly),
            codex(CodexSandboxMode::Unknown),
            ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Unknown,
            },
            ApprovalPosture::Unknown,
        ] {
            assert!(holds_read_only(&under(read_only.clone())), "{read_only:?}");
        }
        for writes in [
            codex(CodexSandboxMode::WorkspaceWrite),
            ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Default,
            },
            ApprovalPosture::Copilot {
                permissions: CopilotPermissions::Ask,
            },
        ] {
            assert!(!holds_read_only(&under(writes.clone())), "{writes:?}");
        }
        assert!(
            holds_read_only(&session()),
            "one with no posture is under one nobody can say"
        );
    }

    /// ACP Providers say read-only as a mode, each by its own name.
    #[test]
    fn an_acp_agent_in_a_mode_that_changes_nothing_is_read_only() {
        for mode in [
            "plan",
            "read-only",
            "Read only",
            "readonly",
            "architect",
            "Review",
            "Ask",
            "https://agentclientprotocol.com/protocol/session-modes#plan",
        ] {
            assert!(holds_read_only(&in_mode("gemini", "mode", mode)), "{mode}");
        }
        assert!(!holds_read_only(&in_mode("gemini", "mode", "auto_edit")));
        assert!(!holds_read_only(&in_mode("gemini", "effort", "plan")));
        assert!(
            !holds_read_only(&in_mode("claude", "mode", "plan")),
            "a Native Provider says it as a posture"
        );
    }

    /// The mode being there and saying nothing that can be read is one that
    /// changes nothing; any name this build does not know is one that may.
    #[test]
    fn a_mode_that_cannot_be_read_is_read_only_and_an_unknown_name_is_not() {
        for unreadable in [
            ModelOptionValue::Toggle { enabled: true },
            ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new("#1"),
            },
        ] {
            let held = holds_read_only(&choosing("gemini", "session-mode", unreadable.clone()));
            assert!(held, "{unreadable:?}");
            assert!(!holds_read_only(&choosing(
                "gemini", "thinking", unreadable
            )));
        }
        assert!(!holds_read_only(&in_mode("gemini", "mode", "yolo")));
    }

    /// The one that may write says so; one that says nothing may not.
    #[test]
    fn what_a_peer_leaves_unsaid_of_its_tree_withholds_everything() {
        let silent = serde_json::from_str::<SpawnerForgeReach>("{}").unwrap();
        assert_eq!(silent, SpawnerForgeReach::default());
        assert!(silent.read_only && silent.repositories.is_empty());
        assert_eq!(silent.writes, BrokerForgeWrites::ReadOnly);
        let newer = r#"{ "read_only": false, "writes": "onTuesdays" }"#;
        let newer = serde_json::from_str::<SpawnerForgeReach>(newer).unwrap();
        assert_eq!(newer.writes, BrokerForgeWrites::ReadOnly);
        for (here, above, held_to) in [
            (
                BrokerForgeWrites::Full,
                BrokerForgeWrites::NoMergeOrApprove,
                BrokerForgeWrites::NoMergeOrApprove,
            ),
            (
                BrokerForgeWrites::NoMergeOrApprove,
                BrokerForgeWrites::Full,
                BrokerForgeWrites::NoMergeOrApprove,
            ),
            (
                BrokerForgeWrites::ReadOnly,
                BrokerForgeWrites::Full,
                BrokerForgeWrites::ReadOnly,
            ),
        ] {
            assert_eq!(here.stricter(above), held_to);
        }
    }
}
