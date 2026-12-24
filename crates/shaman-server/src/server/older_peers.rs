//! What a Server refuses of a side older than what it sends back: an
//! Approval Posture that side could only have read as its fallback for a
//! kind it does not know (ADR-0093).
//!
//! Such a posture, once typed, reads exactly as one a newer side sent that
//! this Server does not know, which is this Server's to update. So the
//! posture is judged as it was spelled, before it is typed: only a spelling
//! that cannot be a newer side's choice is the sender's to update.

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::protocol::{CreateSessionRequest, UpdateApprovalPostureRequest};

/// A Session command carrying an Approval Posture, and the field of its
/// JSON it carries one under, where the posture is judged as it was spelled.
pub(super) trait CarriesPosture: DeserializeOwned {
    const POSTURE_FIELD: &'static str;
}

impl CarriesPosture for CreateSessionRequest {
    const POSTURE_FIELD: &'static str = "approval_posture";
}

impl CarriesPosture for UpdateApprovalPostureRequest {
    const POSTURE_FIELD: &'static str = "posture";
}

/// How every fallback for a kind this build does not know is spelled, for a
/// posture and each value in it.
const FALLBACK: &str = "unknown";

/// Whether `raw`, an Approval Posture as a request spelled it, is one its
/// sender sent back unread rather than chose: one spelled as a fallback,
/// whoever sent it, since no newer side names a kind so. A posture this
/// Server does not know spelled any other way is a newer side's choice, and
/// this Server is the one too old for it; one no side could read is no
/// posture at all, refused as the malformed command it is.
pub(super) fn posture_sent_back_unread(raw: Option<&Value>) -> bool {
    let Some(raw) = raw.filter(|raw| !raw.is_null()) else {
        return false;
    };
    // An ACP Provider's ID is its user's to name, `unknown` among them, so
    // it is no kind a fallback could stand for.
    raw.as_object().is_some_and(|posture| {
        posture
            .iter()
            .any(|(field, value)| field != "provider_id" && value == FALLBACK)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{CarriesPosture, posture_sent_back_unread};
    use crate::protocol::{
        ApprovalPosture, CopilotPermissions, CreateSessionRequest, ExecutionDirectory,
        InitialPrompt, PromptId, UpdateApprovalPostureRequest,
    };

    #[test]
    fn a_posture_spelled_as_the_fallback_is_sent_back_unread() {
        let unknown = json!({ "provider": "unknown" });
        assert!(posture_sent_back_unread(Some(&unknown)));
    }

    #[test]
    fn a_value_spelled_as_the_fallback_is_sent_back_unread() {
        let value = json!({ "provider": "copilot", "permissions": "unknown" });
        assert!(posture_sent_back_unread(Some(&value)));
    }

    #[test]
    fn an_acp_provider_named_as_the_fallback_is_named_so() {
        let named = json!({ "provider": "acp", "provider_id": "unknown", "permissions": "ask" });
        assert!(!posture_sent_back_unread(Some(&named)));
    }

    /// The field each command is judged under is the one it carries its
    /// posture in, so renaming either breaks this rather than the guard.
    #[test]
    fn each_command_carries_its_posture_under_its_posture_field() {
        let posture = ApprovalPosture::Copilot {
            permissions: CopilotPermissions::Ask,
        };
        let spelled = serde_json::to_value(&posture).unwrap();
        let update = UpdateApprovalPostureRequest {
            posture: Some(posture.clone()),
        };
        assert_eq!(
            serde_json::to_value(update).unwrap()[UpdateApprovalPostureRequest::POSTURE_FIELD],
            spelled
        );
        let beginning = CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory {
                path: std::env::temp_dir(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "work".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: Some(posture),
        };
        assert_eq!(
            serde_json::to_value(beginning).unwrap()[CreateSessionRequest::POSTURE_FIELD],
            spelled
        );
    }

    #[test]
    fn a_newer_sides_posture_this_server_does_not_know_is_this_servers_to_update() {
        let newer = json!({ "provider": "gemini_native", "mode": "careful" });
        assert!(!posture_sent_back_unread(Some(&newer)));
        let newer_value = json!({ "provider": "copilot", "permissions": "askOnce" });
        assert!(!posture_sent_back_unread(Some(&newer_value)));
    }

    #[test]
    fn a_known_posture_or_none_is_not_sent_back_unread() {
        let known = json!({ "provider": "copilot", "permissions": "allowAll" });
        let acp = json!({ "provider": "acp", "provider_id": "gemini", "permissions": "dontAsk" });
        assert!(!posture_sent_back_unread(Some(&known)));
        assert!(!posture_sent_back_unread(Some(&acp)));
        assert!(!posture_sent_back_unread(None));
        assert!(!posture_sent_back_unread(Some(&json!(null))));
        let malformed = json!({ "provider": "codex" });
        assert!(!posture_sent_back_unread(Some(&malformed)));
    }
}
