//! The small fixed picker for a Session's Provider-native Approval Posture.

use crate::protocol::{
    AcpPermissions, ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode,
    CopilotPermissions, UpdateApprovalPostureRequest,
};

use ratatui::layout::Position;

use super::{list_window::ListWindow, pointer_targets::PointerTargets};

#[derive(Clone, Debug)]
pub(super) enum ApprovalPostureChoice {
    Value {
        label: &'static str,
        value: ApprovalPosture,
    },
    Reset,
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
    /// Every choice by its place, and whether focus stands on it.
    pub(super) fn rows(&self) -> impl Iterator<Item = (usize, ApprovalPostureChoice, bool)> + '_ {
        self.rows
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, row)| (index, row, index == self.selected))
    }
    pub(super) fn choose(&mut self) -> Option<UpdateApprovalPostureRequest> {
        let request = match self.rows.get(self.selected)? {
            ApprovalPostureChoice::Value { value, .. } => UpdateApprovalPostureRequest {
                posture: Some(value.clone()),
            },
            ApprovalPostureChoice::Reset => UpdateApprovalPostureRequest { posture: None },
        };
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
            choice(
                "Sandbox: read-only",
                ApprovalPosture::Codex {
                    approval_policy,
                    sandbox_mode: CodexSandboxMode::ReadOnly,
                },
            ),
            choice(
                "Sandbox: workspace-write",
                ApprovalPosture::Codex {
                    approval_policy,
                    sandbox_mode: CodexSandboxMode::WorkspaceWrite,
                },
            ),
            choice(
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
    ApprovalPostureChoice::Value { label, value }
}
