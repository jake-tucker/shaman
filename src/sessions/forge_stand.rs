//! How a Session stands to the Broker's Forge Tools (ADR-0112): the Workspace
//! it works in, whose repositories alone its Agent may change, whether it is
//! a Subagent's, and whether its Agent may change anything at all.
//!
//! A Session is read-only where its own Approval Posture says so, or that of
//! any Session above it: a Subagent on another Provider reads its spawner's
//! posture through a table that cannot say read-only (ADR-0036), and one that
//! may change nothing must not change it by delegating. A posture only a newer
//! Server knows is read-only, as is a Session Shaman cannot place.

use crate::protocol::{
    AcpPermissions, ApprovalPosture, ClaudePermissionMode, CodexSandboxMode, CopilotPermissions,
    InheritedApprovalPosture, ModelOptionValue, Session, SessionId, Workspace,
};

use super::{SessionStore, SessionStoreState};

/// The modes of ACP Providers that change nothing, as each names its own:
/// compared in lower case, with nothing but letters.
const READ_ONLY_MODES: [&str; 4] = ["plan", "readonly", "ask", "chat"];

/// How a Session stands to the Broker's Forge Tools.
#[derive(Clone, Debug)]
pub(crate) struct ForgeStand {
    pub(crate) workspace: Workspace,
    /// Where its Agent works now.
    pub(crate) directory: std::path::PathBuf,
    pub(crate) subagent: bool,
    pub(crate) read_only: bool,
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

/// Whether a spawner on a Peer, or any Session above it there, may change
/// nothing, as `posture` says it: by its value alone where the Peer is older
/// than the saying of it.
pub(crate) fn spawner_is_read_only(posture: Option<&InheritedApprovalPosture>) -> bool {
    posture.is_some_and(|posture| posture.read_only || changes_nothing(&posture.value))
}

/// Whether the Agent of `session` may, by its own posture, change nothing.
fn holds_read_only(session: &Session) -> bool {
    session
        .approval_posture
        .as_ref()
        .is_some_and(|posture| changes_nothing(&posture.value))
        || runs_in_a_read_only_mode(session)
}

/// Whether `session` runs on an ACP Provider in a mode that changes nothing,
/// which such a Provider says as a Model Option rather than a posture
/// (ADR-0093).
fn runs_in_a_read_only_mode(session: &Session) -> bool {
    let Some(selection) = &session.agent_selection else {
        return false;
    };
    if crate::protocol::NATIVE_PROVIDER_IDS.contains(&selection.provider.as_str()) {
        return false;
    }
    selection.options.iter().any(|option| {
        let ModelOptionValue::Select { choice } = &option.value else {
            return false;
        };
        // A mode may be named by a URL, whose last part says which.
        let mode = choice
            .as_str()
            .rsplit(['/', '#'])
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|character| character.is_ascii_alphabetic())
            .collect::<String>()
            .to_ascii_lowercase();
        option.id.as_str().to_ascii_lowercase().ends_with("mode")
            && READ_ONLY_MODES.contains(&mode.as_str())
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
        })
    }

    /// Takes up whether the Session on a Peer that spawned `session_id` here,
    /// or any above it there, may change nothing: kept with the Subagent, for
    /// its Server to hold it to through any restart.
    pub(crate) fn note_spawner_read_only(&self, session_id: SessionId, read_only: bool) {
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
            moved |= parent.read_only != read_only;
            parent.read_only = read_only;
        }
        if moved {
            record.unsaved.note_summary();
        }
    }
}

impl SessionStoreState {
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
                    .is_some_and(|parent| parent.read_only)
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

    fn in_mode(provider: &str, option: &str, mode: &str) -> Session {
        Session {
            agent_selection: Some(AgentSelection {
                provider: ProviderId::new(provider),
                model: ModelId::new("m"),
                options: vec![ModelOptionSelection {
                    id: ModelOptionId::new(option),
                    value: ModelOptionValue::Select {
                        choice: ModelOptionChoiceId::new(mode),
                    },
                }],
            }),
            ..session()
        }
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
        assert!(!holds_read_only(&session()));
    }

    /// ACP Providers say read-only as a mode, each by its own name.
    #[test]
    fn an_acp_agent_in_a_mode_that_changes_nothing_is_read_only() {
        for mode in [
            "plan",
            "read-only",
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

    #[test]
    fn a_peers_spawner_is_read_only_as_it_says_or_as_its_posture_does() {
        let said = |value, read_only| {
            spawner_is_read_only(Some(&InheritedApprovalPosture {
                value,
                pinned: false,
                read_only,
            }))
        };
        assert!(said(codex(CodexSandboxMode::WorkspaceWrite), true));
        assert!(said(codex(CodexSandboxMode::ReadOnly), false));
        assert!(!said(codex(CodexSandboxMode::WorkspaceWrite), false));
        assert!(!spawner_is_read_only(None));
    }
}
