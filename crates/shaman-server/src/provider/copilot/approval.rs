//! Copilot permission notifications correlated with the SDK's async permission handler.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use copilot_sdk::{
    PermissionDecision, PermissionDecisionApproveOnce, PermissionDecisionContext,
    PermissionDecisionOutcome, PermissionDecisionReject, PermissionDecisionSource,
    PermissionDecisionSurface, PermissionRequestData, PermissionRequestKind, RequestId, SessionId,
    handler::{PermissionHandler, PermissionResult},
    rpc::{
        PermissionDecisionApproveForSession, PermissionDecisionApproveForSessionApproval,
        PermissionDecisionApproveForSessionApprovalCommands,
        PermissionDecisionApproveForSessionApprovalCustomTool,
        PermissionDecisionApproveForSessionApprovalMcp,
        PermissionDecisionApproveForSessionApprovalRead, PermissionDecisionRequest,
        PermissionsSetModeRequest,
    },
    session::Session as NativeSession,
    session_events::{
        AssistedApprovalAssessment, AssistedApprovalCompletedRecommendation,
        AssistedApprovalRecommendation, PermissionAssistedApproval, PermissionMode,
    },
};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, mpsc};

use crate::{
    broker::BROKER_SERVER_NAME,
    protocol::{
        Approval, ApprovalId, ApprovalSubject, CommandAction, CopilotPermissions, Decision,
    },
    provider::{AttributedProviderEvent, ProviderError, ProviderEvent, ProviderEventAttribution},
};

use super::super::command_presentation::{PresentedCommand, present_command_for_approval};
use super::{copilot_error, tools::tool_activity_id};

#[derive(Clone)]
pub(super) struct CopilotApprovals {
    shared: Arc<Shared>,
}

struct Shared {
    events: mpsc::UnboundedSender<Result<AttributedProviderEvent, ProviderError>>,
    pending: Mutex<Pending>,
    settlements: Arc<AsyncMutex<()>>,
    permissions: Mutex<CopilotPermissions>,
    /// Whether the reader accepted writes for the rest of this open Copilot session (ADR-0085).
    /// Held in memory only: never stored, never cleared by a Turn's settle, interrupt, or posture
    /// change, and gone when this Copilot session closes.
    writes_approved_for_session: AtomicBool,
    /// The mode Copilot's permission service last reported applying, held across the request
    /// that changes it so postures adopted in quick succession reach Copilot in order.
    native_mode: AsyncMutex<Option<PermissionMode>>,
    execution_directory: PathBuf,
}

#[derive(Default)]
struct Pending {
    requests: HashMap<RequestId, PermissionRequestData>,
    observations: HashMap<RequestId, ProviderEventAttribution>,
    approvals: HashMap<ApprovalId, NativeApproval>,
}

struct NativeApproval {
    request_id: RequestId,
    data: PermissionRequestData,
    attribution: ProviderEventAttribution,
}

pub(super) struct NativeDecisionDelivery {
    pub(super) settlement: OwnedMutexGuard<()>,
}

impl CopilotApprovals {
    pub(super) fn new(
        events: mpsc::UnboundedSender<Result<AttributedProviderEvent, ProviderError>>,
        permissions: CopilotPermissions,
        execution_directory: PathBuf,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                events,
                pending: Mutex::new(Pending::default()),
                settlements: Arc::new(AsyncMutex::new(())),
                permissions: Mutex::new(permissions),
                writes_approved_for_session: AtomicBool::new(false),
                native_mode: AsyncMutex::new(None),
                execution_directory,
            }),
        }
    }

    pub(super) fn observe(
        &self,
        request_id: RequestId,
        attribution: ProviderEventAttribution,
    ) -> Option<AttributedProviderEvent> {
        let mut pending = self
            .shared
            .pending
            .lock()
            .expect("Copilot Approval lock is not poisoned");
        pending.observations.insert(request_id.clone(), attribution);
        pair_request(&mut pending, &request_id, &self.shared.execution_directory)
    }

    pub(super) fn complete(&self, request_id: &RequestId) -> Option<AttributedProviderEvent> {
        let mut pending = self
            .shared
            .pending
            .lock()
            .expect("Copilot Approval lock is not poisoned");
        pending.requests.remove(request_id);
        pending.observations.remove(request_id);
        let id = pending
            .approvals
            .iter()
            .find_map(|(id, native)| (&native.request_id == request_id).then_some(*id))?;
        let attribution = pending
            .approvals
            .remove(&id)
            .expect("matched Copilot Approval exists")
            .attribution;
        Some(AttributedProviderEvent {
            attribution,
            event: ProviderEvent::ApprovalWithdrawn { id },
        })
    }

    pub(super) fn clear(&self) {
        let mut pending = self
            .shared
            .pending
            .lock()
            .expect("Copilot Approval lock is not poisoned");
        *pending = Pending::default();
    }

    /// Answers requests under `permissions` from now on, and asks Copilot for the mode they
    /// need: Auto needs Copilot's safety judge to review each request, and every other posture
    /// needs it idle, since Shaman decides those requests alone. A refusal is not the posture's
    /// failure: without the judge's recommendation every request asks, which is where a posture
    /// Copilot cannot honour should err.
    pub(super) async fn adopt_posture(
        &self,
        native: &NativeSession,
        permissions: CopilotPermissions,
    ) {
        let mut applied = self.shared.native_mode.lock().await;
        *self
            .shared
            .permissions
            .lock()
            .expect("Copilot Approval Posture lock is not poisoned") = permissions;
        let mode = match permissions {
            CopilotPermissions::Auto => PermissionMode::Assisted,
            CopilotPermissions::Ask | CopilotPermissions::AllowAll => PermissionMode::Manual,
            CopilotPermissions::Unknown => PermissionMode::Manual,
        };
        if applied.as_ref() == Some(&mode) {
            return;
        }
        match native
            .rpc()
            .permissions()
            .set_mode(PermissionsSetModeRequest {
                assisted_approval_model: None,
                mode: mode.clone(),
                source: None,
            })
            .await
        {
            Ok(result) => {
                if result.mode != mode {
                    tracing::warn!(
                        "Copilot applied permission mode {:?} where Shaman asked for {mode:?}",
                        result.mode
                    );
                }
                *applied = Some(result.mode);
            }
            Err(error) => {
                tracing::warn!("Copilot refused permission mode {mode:?}: {error}");
                *applied = None;
            }
        }
    }

    pub(super) fn settle(&self, attribution: &ProviderEventAttribution) {
        let mut pending = self
            .shared
            .pending
            .lock()
            .expect("Copilot Approval lock is not poisoned");
        let settled_requests = pending
            .observations
            .iter()
            .filter_map(|(request, owner)| (owner == attribution).then_some(request.clone()))
            .collect::<Vec<_>>();
        for request in settled_requests {
            pending.observations.remove(&request);
            pending.requests.remove(&request);
        }
        pending
            .approvals
            .retain(|_, approval| &approval.attribution != attribution);
    }

    pub(super) async fn wait_for_settled_decision(&self) {
        drop(self.shared.settlements.lock().await);
    }

    pub(super) async fn submit(
        &self,
        native: &NativeSession,
        id: ApprovalId,
        decision: Decision,
    ) -> Result<NativeDecisionDelivery, ProviderError> {
        let approval = self
            .shared
            .pending
            .lock()
            .expect("Copilot Approval lock is not poisoned")
            .approvals
            .remove(&id)
            .ok_or_else(|| ProviderError::decision_rejected("Copilot Approval is unavailable"))?;
        // A write answered Accept for Session reaches Copilot as approved once so Copilot keeps
        // asking before every later write (carrying its whole, uncut diff), while Shaman keeps
        // the write approval in memory and approves later write requests itself (ADR-0085).
        let keep_writes = decision == Decision::AcceptForSession
            && approval.data.kind == Some(PermissionRequestKind::Write);
        let result = if keep_writes {
            PermissionDecision::ApproveOnce(PermissionDecisionApproveOnce::default())
        } else {
            native_decision(decision, &approval.data)
        };
        let settlement = self.shared.settlements.clone().lock_owned().await;
        // Enable the kept write approval ahead of sending the RPC so an immediate follow-up
        // write request (such as the next file of an `apply_patch`) is already covered before the
        // RPC reply finishes unwinding; roll it back if Copilot refuses or had already resolved
        // the request.
        let previously_approved_writes = if keep_writes {
            self.shared
                .writes_approved_for_session
                .swap(true, Ordering::AcqRel)
        } else {
            false
        };
        let applied = match native
            .rpc()
            .permissions()
            .handle_pending_permission_request(PermissionDecisionRequest {
                decision_context: None,
                request_id: approval.request_id,
                result,
            })
            .await
        {
            Ok(applied) => applied,
            Err(error) => {
                if keep_writes && !previously_approved_writes {
                    self.shared
                        .writes_approved_for_session
                        .store(false, Ordering::Release);
                }
                return Err(copilot_error(format!(
                    "Copilot Approval delivery failed: {error}"
                )));
            }
        };
        if !applied.success {
            if keep_writes && !previously_approved_writes {
                self.shared
                    .writes_approved_for_session
                    .store(false, Ordering::Release);
            }
            return Err(ProviderError::decision_withdrawn(
                "Copilot Approval was already resolved",
            ));
        }
        Ok(NativeDecisionDelivery { settlement })
    }
}

#[async_trait::async_trait]
impl PermissionHandler for CopilotApprovals {
    async fn handle(
        &self,
        _session_id: SessionId,
        request_id: RequestId,
        data: PermissionRequestData,
    ) -> PermissionResult {
        // A Broker Tool never asks an Approval (ADR 0035), whatever the Session's posture: its
        // calls are Shaman's own to permit, and Copilot asks this handler before every one of them,
        // a native Subagent's included (docs/validation/0408-copilot-mcp-tool-timeout.md). Only a
        // managed policy demanding an explicit human decision still takes the path it always has.
        if is_broker_call(&data) && data.managed_approval_required != Some(true) {
            return PermissionResult::approve_once();
        }
        let managed_settings_enabled = data.managed_settings_enabled
            || request(&data)["managedSettingsEnabled"]
                .as_bool()
                .unwrap_or(false);
        let permissions = *self
            .shared
            .permissions
            .lock()
            .expect("Copilot Approval Posture lock is not poisoned");
        let auto_approves = permissions == CopilotPermissions::AllowAll
            || (data.kind == Some(PermissionRequestKind::Write)
                && self
                    .shared
                    .writes_approved_for_session
                    .load(Ordering::Acquire));
        let managed_user_decision = auto_approves && managed_settings_enabled;
        if !managed_user_decision && data.managed_approval_required == Some(true) {
            return PermissionResult::no_result();
        }
        if auto_approves && !managed_user_decision {
            return PermissionResult::approve_once();
        }
        if !managed_user_decision
            && permissions == CopilotPermissions::Auto
            && judge_approves(&data)
        {
            return PermissionResult::approve_once().with_context(PermissionDecisionContext {
                outcome: PermissionDecisionOutcome::AutoApproved,
                response_capability: None,
                source: PermissionDecisionSource::AssistedApproval,
                surface: PermissionDecisionSurface::Sdk,
                user_feedback: None,
            });
        }
        // Deliver the paired Approval while still holding `pending` so a concurrent
        // `complete(&request_id)` cannot enqueue `ApprovalWithdrawn` ahead of this
        // `ApprovalRequested`.
        let mut pending = self
            .shared
            .pending
            .lock()
            .expect("Copilot Approval lock is not poisoned");
        pending.requests.insert(request_id.clone(), data);
        if let Some(event) =
            pair_request(&mut pending, &request_id, &self.shared.execution_directory)
        {
            let _ = self.shared.events.send(Ok(event));
        }
        PermissionResult::no_result()
    }
}

fn pair_request(
    pending: &mut Pending,
    request_id: &RequestId,
    execution_directory: &Path,
) -> Option<AttributedProviderEvent> {
    if !pending.requests.contains_key(request_id) || !pending.observations.contains_key(request_id)
    {
        return None;
    }
    let data = pending
        .requests
        .remove(request_id)
        .expect("checked request exists");
    let attribution = pending
        .observations
        .remove(request_id)
        .expect("checked observation exists");
    let approval = Approval {
        id: ApprovalId::new(),
        subject: subject(&data, execution_directory),
        reason: reason(&data),
    };
    // Every tool execution's row is named by its tool call alone, so the Approval links to
    // whichever row the call became — a Command, or a Tool Call — without guessing which.
    let tool_activity_id = data.tool_call_id.as_deref().map(tool_activity_id);
    pending.approvals.insert(
        approval.id,
        NativeApproval {
            request_id: request_id.clone(),
            data,
            attribution: attribution.clone(),
        },
    );
    Some(AttributedProviderEvent {
        attribution,
        event: ProviderEvent::ApprovalRequested {
            approval,
            tool_activity_id,
        },
    })
}

fn request(data: &PermissionRequestData) -> &Value {
    data.extra.get("permissionRequest").unwrap_or(&data.extra)
}

/// Whether `data` asks to call one of the Broker's Tools: an MCP call to the server Shaman handed
/// every Session the Broker as.
fn is_broker_call(data: &PermissionRequestData) -> bool {
    data.kind == Some(PermissionRequestKind::Mcp)
        && request(data)["serverName"] == BROKER_SERVER_NAME
}

/// Whether Copilot's safety judge reviewed `data` and recommends approving it. Every other
/// outcome — doubt, exclusion, a judge that failed, or no review at all — leaves it to the user.
///
/// Copilot reports the verdict as an assessment beside the request, not inside it, and that
/// assessment is the whole answer wherever it is present: one Shaman cannot read approves nothing.
/// A CLI from before the assessment reported the verdict inside the request instead, which is
/// read only when no assessment came.
fn judge_approves(data: &PermissionRequestData) -> bool {
    match data.assisted_approval_assessment() {
        Ok(Some(AssistedApprovalAssessment::Completed(judged))) => {
            judged.recommendation == AssistedApprovalCompletedRecommendation::Approve
        }
        Ok(Some(_)) | Err(_) => false,
        Ok(None) => request(data)
            .get("assistedApproval")
            .and_then(|judged| PermissionAssistedApproval::deserialize(judged).ok())
            .is_some_and(|judged| judged.recommendation == AssistedApprovalRecommendation::Approve),
    }
}

fn reason(data: &PermissionRequestData) -> Option<String> {
    let request = request(data);
    request
        .get("intention")
        .or_else(|| request.get("warning"))
        .or_else(|| request.get("requestSandboxBypassReason"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn subject(data: &PermissionRequestData, execution_directory: &Path) -> ApprovalSubject {
    let value = request(data);
    match data.kind {
        Some(PermissionRequestKind::Shell) => {
            let PresentedCommand { command, cwd } = present_command_for_approval(
                value["fullCommandText"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            );
            ApprovalSubject::Command {
                command,
                cwd: cwd.or_else(|| Some(execution_directory.to_owned())),
                actions: value["commands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|command| command["identifier"].as_str())
                    .map(|command| CommandAction::Unknown {
                        command: command.to_owned(),
                    })
                    .collect(),
            }
        }
        Some(PermissionRequestKind::Write) => ApprovalSubject::FileChange {
            paths: value["fileName"]
                .as_str()
                .map(PathBuf::from)
                .into_iter()
                .collect(),
            grant_root: None,
        },
        Some(PermissionRequestKind::Read) => ApprovalSubject::Read {
            path: value["path"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_default(),
        },
        Some(PermissionRequestKind::Url) => ApprovalSubject::Network {
            host_or_url: value["url"].as_str().unwrap_or_default().to_owned(),
        },
        Some(PermissionRequestKind::Mcp) => ApprovalSubject::OtherTool {
            name: format!(
                "MCP {}/{}",
                value["serverName"].as_str().unwrap_or_default(),
                value["toolName"].as_str().unwrap_or_default()
            ),
            input: value.get("args").cloned().unwrap_or(Value::Null),
        },
        Some(PermissionRequestKind::CustomTool) => ApprovalSubject::OtherTool {
            name: value["toolName"]
                .as_str()
                .or_else(|| value["name"].as_str())
                .unwrap_or("custom tool")
                .to_owned(),
            input: value.get("input").cloned().unwrap_or_else(|| value.clone()),
        },
        _ => ApprovalSubject::OtherTool {
            name: value["kind"].as_str().unwrap_or("unknown").to_owned(),
            input: value.clone(),
        },
    }
}

fn native_decision(decision: Decision, data: &PermissionRequestData) -> PermissionDecision {
    match decision {
        Decision::Accept => {
            PermissionDecision::ApproveOnce(PermissionDecisionApproveOnce::default())
        }
        Decision::Decline | Decision::DeclineAndInterrupt => {
            PermissionDecision::Reject(PermissionDecisionReject::default())
        }
        Decision::AcceptForSession => session_decision(data),
        // Refused before it reaches a Provider; declined were it ever to.
        Decision::Unknown => PermissionDecision::Reject(PermissionDecisionReject::default()),
    }
}

fn session_decision(data: &PermissionRequestData) -> PermissionDecision {
    let value = request(data);
    let approval = match data.kind {
        Some(PermissionRequestKind::Shell) => {
            Some(PermissionDecisionApproveForSessionApproval::Commands(
                PermissionDecisionApproveForSessionApprovalCommands {
                    command_identifiers: value["commands"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|command| command["identifier"].as_str().map(str::to_owned))
                        .collect(),
                    ..Default::default()
                },
            ))
        }
        Some(PermissionRequestKind::Read) => {
            Some(PermissionDecisionApproveForSessionApproval::Read(
                PermissionDecisionApproveForSessionApprovalRead::default(),
            ))
        }
        // Writes are kept in memory by Shaman and answered `approve-once` (ADR-0085), never
        // handed to Copilot as a session-wide write rule.
        Some(PermissionRequestKind::Mcp) => Some(PermissionDecisionApproveForSessionApproval::Mcp(
            PermissionDecisionApproveForSessionApprovalMcp {
                server_name: value["serverName"].as_str().unwrap_or_default().to_owned(),
                tool_name: value["toolName"].as_str().map(str::to_owned),
                ..Default::default()
            },
        )),
        Some(PermissionRequestKind::CustomTool) => {
            Some(PermissionDecisionApproveForSessionApproval::CustomTool(
                PermissionDecisionApproveForSessionApprovalCustomTool {
                    tool_name: value["toolName"]
                        .as_str()
                        .or_else(|| value["name"].as_str())
                        .unwrap_or("custom tool")
                        .to_owned(),
                    ..Default::default()
                },
            ))
        }
        _ => None,
    };
    let domain = (data.kind == Some(PermissionRequestKind::Url))
        .then(|| value["url"].as_str().map(url_domain))
        .flatten();
    PermissionDecision::ApproveForSession(PermissionDecisionApproveForSession {
        approval,
        domain,
        ..Default::default()
    })
}

fn url_domain(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned))
        .unwrap_or_else(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn asked(data: Value) -> PermissionRequestData {
        serde_json::from_value(data).expect("permission request data")
    }

    /// A read as Copilot CLI 1.0.117 asks it in assisted mode: the verdict beside the request and
    /// on the derived prompt, and nowhere inside the request itself.
    #[test]
    fn the_judge_approves_through_the_assessment_beside_the_request() {
        assert!(judge_approves(&asked(json!({
            "requestId": "read",
            "permissionMode": "assisted",
            "permissionRequest": {
                "kind": "read",
                "path": "/workspace/Cargo.toml",
                "intention": "Read file: /workspace/Cargo.toml"
            },
            "promptRequest": {
                "kind": "read",
                "path": "/workspace/Cargo.toml",
                "intention": "Read file: /workspace/Cargo.toml",
                "assistedApproval": {
                    "recommendation": "approve",
                    "reason": "The decision model found no risk that needs review.",
                    "evaluation": {
                        "reasonCode": "judge-verdict",
                        "judgeStatus": "completed",
                        "evaluationStage": "judge",
                        "judgeAttempted": true
                    }
                }
            },
            "assistedApprovalAssessment": {
                "status": "completed",
                "recommendation": "approve",
                "rationale": "The decision model found no risk that needs review."
            }
        }))));
    }

    #[test]
    fn every_assessment_but_an_approval_leaves_the_request_to_the_user() {
        for assessment in [
            json!({ "status": "completed", "recommendation": "requireApproval" }),
            json!({ "status": "completed", "recommendation": "a verdict from the future" }),
            json!({ "status": "excluded", "reason": "path-not-authorized" }),
            json!({ "status": "not-run", "reason": "inactive" }),
            json!({ "status": "failed", "reason": "timeout" }),
            json!({ "status": "unavailable" }),
            json!({ "status": "a status from the future", "recommendation": "approve" }),
        ] {
            // The verdict inside the request is the older report of the same review, so it never
            // overrules an assessment that came.
            let data = asked(json!({
                "permissionRequest": {
                    "kind": "read",
                    "path": "/workspace/Cargo.toml",
                    "assistedApproval": { "recommendation": "approve" }
                },
                "assistedApprovalAssessment": assessment
            }));
            assert!(!judge_approves(&data), "{assessment} must ask");
        }
    }

    #[test]
    fn a_cli_without_the_assessment_is_read_through_the_verdict_inside_the_request() {
        let judged = |recommendation: &str| {
            asked(json!({
                "permissionRequest": {
                    "kind": "read",
                    "path": "/workspace/Cargo.toml",
                    "assistedApproval": { "recommendation": recommendation }
                }
            }))
        };
        assert!(judge_approves(&judged("approve")));
        assert!(!judge_approves(&judged("requireApproval")));
        assert!(!judge_approves(&judged("excluded")));
        assert!(!judge_approves(&asked(json!({
            "permissionRequest": { "kind": "read", "path": "/workspace/Cargo.toml" }
        }))));
    }
}
