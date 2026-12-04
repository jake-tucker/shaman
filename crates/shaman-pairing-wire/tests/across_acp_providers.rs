//! What crosses a Pairing between a side older than ACP Providers, from the
//! floor up to [`ACP_PROVIDERS_SINCE`], and one since (ADR-0078, ADR-0091),
//! read in each direction: an older side reads what a newer Serving Server
//! writes of an ACP Provider as the fallbacks it was built with, and a newer
//! side reads an older Serving Server's catalog as saying nothing of kinds or
//! capabilities, which it fills in for Native Providers itself.
//!
//! The older side is stood in for by the shapes it was built with, written
//! here by hand: each holds what such a side reads of a value, its fallback
//! for a kind it does not know included, and nothing it was built without.

use serde_json::{Value, json};
use shaman_protocol::{
    ACP_APPROVAL_POSTURE_SINCE, ACP_PROVIDERS_SINCE, AcpPermissions, ApprovalPosture,
    CLIENT_TOO_OLD_FOR_THIS_POSTURE, ClaudePermissionMode, ModelCatalog, ModelOptionRole,
    PROTOCOL_FLOOR, ProviderCapabilities, ProviderId, ProviderKind, SessionError, SessionErrorCode,
};

/// What a side older than ACP Providers was built to read.
#[allow(dead_code)]
mod older {
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    pub struct ModelCatalog {
        pub providers: Vec<ProviderModelCatalog>,
    }

    /// A catalog's entry, which knows neither a kind nor capabilities.
    #[derive(Debug, Deserialize)]
    pub struct ProviderModelCatalog {
        pub provider: String,
        pub display_name: String,
        pub models: Vec<ModelDescriptor>,
        pub status: serde_json::Value,
        #[serde(default)]
        pub approval_posture: Option<ApprovalPosture>,
    }

    #[derive(Debug, Deserialize)]
    pub struct ModelDescriptor {
        pub id: String,
        pub options: Vec<ModelOptionDescriptor>,
    }

    #[derive(Debug, Deserialize)]
    pub struct ModelOptionDescriptor {
        pub id: String,
        pub label: String,
        pub role: ModelOptionRole,
    }

    /// Every role but `mode`.
    #[derive(Debug, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    pub enum ModelOptionRole {
        ReasoningEffort,
        Speed,
        Context,
        Verbosity,
        RoutingTier,
        Other,
        #[serde(other)]
        Unknown,
    }

    /// Every posture but an ACP Provider's.
    #[derive(Debug, Deserialize, PartialEq, Eq)]
    #[serde(tag = "provider", rename_all = "snake_case")]
    pub enum ApprovalPosture {
        Codex {
            approval_policy: String,
            sandbox_mode: String,
        },
        Claude {
            permission_mode: String,
        },
        Copilot {
            permissions: String,
        },
        #[serde(other)]
        Unknown,
    }

    #[derive(Debug, Deserialize)]
    pub struct SessionError {
        pub code: SessionErrorCode,
        pub message: String,
    }

    /// The codes it knows, `client_too_old` not among them.
    #[derive(Debug, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    pub enum SessionErrorCode {
        InvalidCommand,
        ServerTooOld,
        #[serde(other)]
        Other,
    }
}

/// A Serving Server's catalog since ACP Providers, holding a Native Provider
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

// The sides judged across here: ACP Providers came above the floor, and
// their Approval Postures with them or after.
const _: () = assert!(
    PROTOCOL_FLOOR < ACP_PROVIDERS_SINCE && ACP_PROVIDERS_SINCE <= ACP_APPROVAL_POSTURE_SINCE
);

#[test]
fn a_side_older_than_acp_providers_reads_their_catalog_as_its_fallbacks_and_ignores_the_rest() {
    // What a newer Serving Server writes is what its own types write.
    let written: ModelCatalog = serde_json::from_value(catalog_since()).expect("a catalog");
    let written = serde_json::to_value(&written).unwrap();

    let read: older::ModelCatalog =
        serde_json::from_value(written).expect("an older side reads the catalog whole");
    let [claude, gemini] = read.providers.as_slice() else {
        panic!("both Providers stand: {read:?}");
    };
    assert_eq!(claude.provider, "claude");
    assert_eq!(
        claude.approval_posture,
        Some(older::ApprovalPosture::Claude {
            permission_mode: "default".to_owned()
        })
    );
    assert_eq!(gemini.display_name, "Gemini CLI");
    assert_eq!(
        gemini.approval_posture,
        Some(older::ApprovalPosture::Unknown),
        "an ACP Provider's posture is one it does not know"
    );
    assert_eq!(
        gemini.models[0].options[0].role,
        older::ModelOptionRole::Unknown,
        "a Mode is a role it does not know"
    );
}

#[test]
fn a_command_an_older_side_sent_back_unread_is_refused_in_words_it_reads_as_ever() {
    let refusal = serde_json::to_value(SessionError {
        code: SessionErrorCode::ClientTooOld,
        message: CLIENT_TOO_OLD_FOR_THIS_POSTURE.to_owned(),
        unreachable: None,
        identity_problem: None,
    })
    .unwrap();
    let read: older::SessionError =
        serde_json::from_value(refusal).expect("an older side reads the refusal");
    assert_eq!(read.code, older::SessionErrorCode::Other);
    assert_eq!(
        read.message, CLIENT_TOO_OLD_FOR_THIS_POSTURE,
        "its message is shown as it is"
    );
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
fn a_side_since_acp_providers_reads_an_older_servers_catalog_as_saying_neither_kind_nor_capabilities()
 {
    // As a Serving Server from the floor up to ACP Providers writes it.
    let older = json!({
        "providers": [{
            "provider": "claude",
            "display_name": "Claude",
            "status": {"state": "fresh"},
            "models": [],
            "approval_posture": {
                "provider": "claude",
                "permission_mode": "default"
            }
        }, {
            "provider": "copilot",
            "display_name": "Copilot",
            "status": {"state": "fresh"},
            "models": []
        }]
    });
    let read: ModelCatalog = serde_json::from_value(older).expect("read whole");
    for provider in &read.providers {
        assert_eq!(provider.kind, None, "{}", provider.provider);
        assert_eq!(provider.capabilities, None, "{}", provider.provider);
    }
    assert_eq!(
        read.providers[0].approval_posture,
        Some(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default
        })
    );
    assert_eq!(read.providers[1].approval_posture, None);
}

#[test]
fn a_side_since_acp_providers_reads_what_a_newer_one_adds_as_its_fallbacks() {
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
fn a_mode_and_an_acp_posture_round_trip_on_a_side_since_acp_providers() {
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
