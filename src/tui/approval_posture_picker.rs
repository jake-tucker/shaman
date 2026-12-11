//! The small fixed picker for a Session's Provider-native Approval Posture.

use crate::protocol::{
    AcpPermissions, ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode,
    CopilotPermissions, UpdateApprovalPostureRequest,
};

use ratatui::layout::Position;

use shaman_client_model::{model_picker::posture_held_to, remote_access::RemoteAccess};

use super::{list_window::ListWindow, pointer_targets::PointerTargets};

/// What bounds the choices: what the Session's Server lets this side do there,
/// and the posture its Setting gives the Session's Provider, where it is known.
#[derive(Clone, Debug)]
pub(super) struct PostureBounds {
    pub(super) access: RemoteAccess,
    pub(super) setting: Option<ApprovalPosture>,
}

/// A choice as a frame draws it.
#[derive(Clone, Debug)]
pub(super) struct PostureRow {
    /// Its place among the choices.
    pub(super) index: usize,
    pub(super) label: &'static str,
    /// Whether focus stands on it.
    pub(super) focused: bool,
    /// Why it may not be chosen, where it may not.
    pub(super) why_not_allowed: Option<String>,
}

#[derive(Clone, Debug)]
enum ApprovalPostureChoice {
    Value {
        label: &'static str,
        value: ApprovalPosture,
        /// Which of the posture's dimensions it is a value of: Codex's approval
        /// policy and then its sandbox, and every other Provider's only one.
        dimension: usize,
    },
    Reset,
}

impl ApprovalPostureChoice {
    const fn label(&self) -> &'static str {
        match self {
            Self::Value { label, .. } => label,
            Self::Reset => "Follow server settings (reset)",
        }
    }

    /// What choosing it asks for within `bounds`, or why it may not be.
    fn request(&self, bounds: &PostureBounds) -> Result<UpdateApprovalPostureRequest, String> {
        let posture = match self {
            Self::Value {
                value, dimension, ..
            } => Some(posture_held_to(&bounds.access, value, *dimension)?),
            Self::Reset => {
                let why = bounds
                    .setting
                    .as_ref()
                    .and_then(|setting| bounds.access.why_posture_not_allowed(setting));
                if let Some(why) = why {
                    return Err(why);
                }
                None
            }
        };
        Ok(UpdateApprovalPostureRequest { posture })
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ApprovalPosturePicker {
    rows: Vec<ApprovalPostureChoice>,
    selected: usize,
    open: bool,
    window: ListWindow,
    /// Where the last frame drew each choice's row, by its place.
    targets: PointerTargets<usize>,
}

impl ApprovalPosturePicker {
    pub(super) fn open(&mut self, current: &ApprovalPosture) {
        self.rows = rows(current);
        self.selected = self
            .rows
            .iter()
            .position(
                |row| matches!(row, ApprovalPostureChoice::Value { value, .. } if value == current),
            )
            .unwrap_or(0);
        self.open = true;
        self.window.open();
    }

    pub(super) const fn is_open(&self) -> bool {
        self.open
    }
    pub(super) fn close(&mut self) {
        self.open = false;
    }
    pub(super) fn previous(&mut self) {
        if !self.rows.is_empty() {
            self.selected = self.selected.checked_sub(1).unwrap_or(self.rows.len() - 1);
            self.window.reveal();
        }
    }
    pub(super) fn next(&mut self) {
        if !self.rows.is_empty() {
            self.selected = (self.selected + 1) % self.rows.len();
            self.window.reveal();
        }
    }
    pub(super) fn window(&self) -> &ListWindow {
        &self.window
    }
    pub(super) fn targets(&self) -> &PointerTargets<usize> {
        &self.targets
    }
    /// Moves focus onto the choice drawn under the pointer, answering whether
    /// it moved. What was pointed at is in view already, so the window holds.
    pub(super) fn point_at(&mut self, position: Position) -> bool {
        match self.targets.at(position) {
            Some(index) if index != self.selected => {
                self.selected = index;
                self.window.hold();
                true
            }
            _ => false,
        }
    }
    /// Every choice as `bounds` leaves it.
    pub(super) fn rows(&self, bounds: &PostureBounds) -> Vec<PostureRow> {
        self.rows
            .iter()
            .enumerate()
            .map(|(index, row)| PostureRow {
                index,
                label: row.label(),
                focused: index == self.selected,
                why_not_allowed: row.request(bounds).err(),
            })
            .collect()
    }
    /// Takes the choice focus stands on, closing the picker; one `bounds` does
    /// not allow is not taken, and leaves it open saying why.
    pub(super) fn choose(
        &mut self,
        bounds: &PostureBounds,
    ) -> Option<UpdateApprovalPostureRequest> {
        let request = self.rows.get(self.selected)?.request(bounds).ok()?;
        self.close();
        Some(request)
    }
}

fn rows(current: &ApprovalPosture) -> Vec<ApprovalPostureChoice> {
    let mut rows = match *current {
        ApprovalPosture::Codex {
            approval_policy,
            sandbox_mode,
        } => vec![
            choice(
                "Approval policy: untrusted",
                ApprovalPosture::Codex {
                    approval_policy: CodexApprovalPolicy::Untrusted,
                    sandbox_mode,
                },
            ),
            choice(
                "Approval policy: on-request",
                ApprovalPosture::Codex {
                    approval_policy: CodexApprovalPolicy::OnRequest,
                    sandbox_mode,
                },
            ),
            choice(
                "Approval policy: never",
                ApprovalPosture::Codex {
                    approval_policy: CodexApprovalPolicy::Never,
                    sandbox_mode,
                },
            ),
            sandbox(
                "Sandbox: read-only",
                ApprovalPosture::Codex {
                    approval_policy,
                    sandbox_mode: CodexSandboxMode::ReadOnly,
                },
            ),
            sandbox(
                "Sandbox: workspace-write",
                ApprovalPosture::Codex {
                    approval_policy,
                    sandbox_mode: CodexSandboxMode::WorkspaceWrite,
                },
            ),
            sandbox(
                "Sandbox: danger-full-access",
                ApprovalPosture::Codex {
                    approval_policy,
                    sandbox_mode: CodexSandboxMode::DangerFullAccess,
                },
            ),
        ],
        ApprovalPosture::Claude { .. } => [
            ("Permission mode: default", ClaudePermissionMode::Default),
            (
                "Permission mode: acceptEdits",
                ClaudePermissionMode::AcceptEdits,
            ),
            ("Permission mode: dontAsk", ClaudePermissionMode::DontAsk),
            (
                "Permission mode: bypassPermissions",
                ClaudePermissionMode::BypassPermissions,
            ),
            ("Permission mode: auto", ClaudePermissionMode::Auto),
        ]
        .into_iter()
        .map(|(label, permission_mode)| choice(label, ApprovalPosture::Claude { permission_mode }))
        .collect(),
        ApprovalPosture::Copilot { .. } => vec![
            choice(
                "Permissions: ask",
                ApprovalPosture::Copilot {
                    permissions: CopilotPermissions::Ask,
                },
            ),
            choice(
                "Permissions: auto",
                ApprovalPosture::Copilot {
                    permissions: CopilotPermissions::Auto,
                },
            ),
            choice(
                "Permissions: allowAll",
                ApprovalPosture::Copilot {
                    permissions: CopilotPermissions::AllowAll,
                },
            ),
        ],
        ApprovalPosture::Acp {
            ref provider_id, ..
        } => AcpPermissions::ALL
            .into_iter()
            .map(|permissions| {
                choice(
                    acp_label(permissions),
                    ApprovalPosture::Acp {
                        provider_id: provider_id.clone(),
                        permissions,
                    },
                )
            })
            .collect(),
        ApprovalPosture::Unknown => Vec::new(),
    };
    rows.push(ApprovalPostureChoice::Reset);
    rows
}

/// How the picker names an ACP Provider's `permissions`, spelled as its
/// Setting spells them, as every other row is.
const fn acp_label(permissions: AcpPermissions) -> &'static str {
    match permissions {
        AcpPermissions::Ask => "Permissions: ask",
        AcpPermissions::DontAsk => "Permissions: dontAsk",
        AcpPermissions::AllowAll => "Permissions: allowAll",
        AcpPermissions::Unknown => "Permissions: unknown",
    }
}

const fn choice(label: &'static str, value: ApprovalPosture) -> ApprovalPostureChoice {
    ApprovalPostureChoice::Value {
        label,
        value,
        dimension: 0,
    }
}

/// A choice of Codex's sandbox, its posture's second dimension.
const fn sandbox(label: &'static str, value: ApprovalPosture) -> ApprovalPostureChoice {
    ApprovalPostureChoice::Value {
        label,
        value,
        dimension: 1,
    }
}
