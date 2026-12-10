//! What crosses a Pairing of ACP Providers (ADR-0078, ADR-0091), read in
//! each direction: a side reads what a newer Serving Server adds as the
//! fallbacks it was built with, an ACP Provider's catalog round-trips, and a
//! posture a Peer sent back unread is refused in words naming the side to
//! update.

use serde_json::{Value, json};
use shaman_protocol::{
    AcpPermissions, ApprovalPosture, CLIENT_TOO_OLD_FOR_THIS_POSTURE, ModelCatalog,
    ModelOptionRole, ProviderCapabilities, ProviderId, ProviderKind, SessionError,
    SessionErrorCode,
};

/// A Serving Server's catalog holding a Native Provider
/// and an ACP Provider that takes no steer, whose Model carries a Mode.
fn catalog_since() -> Value {
    json!({
        "providers": [
            {
                "provider": "claude",
                "display_name": "Claude",
                "status": {"state": "fresh"},
                "models": [],
                "approval_posture": {"provider": "claude", "permission_mode": "default"},
                "kind": "native",
                "capabilities": serde_json::to_value(ProviderCapabilities {
                    supports_subagent_stop: true,
                    ..ProviderCapabilities::default()
                }).unwrap()
            },
            {
                "provider": "gemini",
                "display_name": "Gemini CLI",
                "status": {"state": "fresh"},
                "models": [{
                    "provider": "gemini",
                    "id": "gemini-3-pro",
                    "display_name": "Gemini 3 Pro",
                    "description": "",
                    "is_default": true,
                    "availability": "available",
                    "details": serde_json::to_value(shaman_protocol::ModelDetails::default()).unwrap(),
                    "options": [{
                        "id": "mode",
                        "label": "Mode",
                        "description": null,
                        "role": "mode",
                        "kind": {
                            "type": "select",
                            "default": "default",
                            "choices": [{"id": "default", "label": "Default", "description": null,
                                         "availability": "available"}]
                        }
                    }]
                }],
                "approval_posture": serde_json::to_value(ApprovalPosture::Acp {
                    provider_id: ProviderId::new("gemini"),
                    permissions: AcpPermissions::Ask,
                }).unwrap(),
                "kind": "acp",
                "capabilities": serde_json::to_value(ProviderCapabilities {
                    supports_steer: false,
                    ..ProviderCapabilities::default()
                }).unwrap()
            }
        ]
    })
}

#[test]
fn a_command_sent_back_unread_is_refused_in_words_naming_the_side_to_update() {
    let refusal = serde_json::to_value(SessionError {
        issue: None,
        git_action: None,
        code: SessionErrorCode::ClientTooOld,
        message: CLIENT_TOO_OLD_FOR_THIS_POSTURE.to_owned(),
        unreachable: None,
        identity_problem: None,
        forge: None,
    })
    .unwrap();
    let read: SessionError = serde_json::from_value(refusal).expect("the refusal reads");
    assert_eq!(read.code, SessionErrorCode::ClientTooOld);
    let words = read.message.to_lowercase();
    assert!(
        words.contains("update shaman on this client")
            && !words.contains("version")
            && !words.contains("floor"),
        "naming the side to update: {}",
        read.message
    );
}

#[test]
fn a_side_reads_what_a_newer_one_adds_to_an_acp_catalog_as_its_fallbacks() {
    let newer = json!({
        "providers": [{
            "provider": "later",
            "display_name": "Later",
            "status": {"state": "fresh"},
            "models": [{
                "provider": "later",
                "id": "m",
                "display_name": "M",
                "description": "",
                "is_default": true,
                "availability": "available",
                "details": serde_json::to_value(shaman_protocol::ModelDetails::default()).unwrap(),
                "options": [{
                    "id": "posture",
                    "label": "Posture",
                    "description": null,
                    "role": "something_newer",
                    "kind": {"type": "toggle", "default": false}
                }]
            }],
            "approval_posture": {"provider": "something_newer", "level": 3},
            "kind": "something_newer",
            "capabilities": {"supports_steer": false, "something_newer": true}
        }]
    });
    let read: ModelCatalog = serde_json::from_value(newer).expect("read whole");
    let later = &read.providers[0];
    assert_eq!(later.kind, Some(ProviderKind::Unknown));
    assert_eq!(later.approval_posture, Some(ApprovalPosture::Unknown));
    assert_eq!(later.models[0].options[0].role, ModelOptionRole::Unknown);
    assert_eq!(
        later.capabilities,
        Some(ProviderCapabilities {
            supports_steer: false,
            ..ProviderCapabilities::default()
        }),
        "what it does not name reads as each capability's default"
    );
}

#[test]
fn a_mode_and_an_acp_posture_round_trip() {
    let read: ModelCatalog = serde_json::from_value(catalog_since()).expect("a catalog");
    let gemini = &read.providers[1];
    assert_eq!(gemini.kind, Some(ProviderKind::Acp));
    assert_eq!(gemini.models[0].options[0].role, ModelOptionRole::Mode);
    assert!(
        gemini.models[0].options[0].role.is_the_users_alone(),
        "a Mode is the user's alone"
    );
    assert_eq!(
        gemini.approval_posture,
        Some(ApprovalPosture::Acp {
            provider_id: ProviderId::new("gemini"),
            permissions: AcpPermissions::Ask,
        })
    );
    assert!(
        !gemini
            .capabilities
            .as_ref()
            .expect("it says what it can do")
            .supports_steer
    );
}
