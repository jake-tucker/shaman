//! What a Server refuses of a side older than what it sends back: an
//! Approval Posture that side could only have read as its fallback for a
//! kind it does not know, such as an ACP Provider's to a Peer older than
//! [`ACP_APPROVAL_POSTURE_SINCE`] (ADR-0093).
//!
//! Such a posture, once typed, reads exactly as one a newer side sent that
//! this Server does not know, which is this Server's to update. So the
//! posture is judged as it was spelled, before it is typed: only a spelling
//! that cannot be a newer side's choice is the sender's to update.

use serde_json::Value;

use crate::protocol::{ACP_APPROVAL_POSTURE_SINCE, ApprovalPosture};

/// How every fallback for a kind this build does not know is spelled, for a
/// posture and each value in it.
const FALLBACK: &str = "unknown";

/// Whether `raw`, an Approval Posture as a request spelled it, is one its
/// sender sent back unread rather than chose: one spelled as a fallback —
/// whoever sent it, since no newer side names a kind so — or, from a Peer
/// stating `peer` older than [`ACP_APPROVAL_POSTURE_SINCE`], any posture this
/// Server does not know, which that Peer cannot have chosen either. A posture
/// this Server does not know from any other side is a newer side's choice,
/// and this Server is the one too old for it.
pub(super) fn posture_sent_back_unread(raw: Option<&Value>, peer: Option<u32>) -> bool {
    let Some(raw) = raw.filter(|raw| !raw.is_null()) else {
        return false;
    };
    // An ACP Provider's ID is its user's to name, `unknown` among them, so
    // it is no kind a fallback could stand for.
    let spelled_as_fallback = raw.as_object().is_some_and(|posture| {
        posture
            .iter()
            .any(|(field, value)| field != "provider_id" && value == FALLBACK)
    });
    spelled_as_fallback
        || peer.is_some_and(|peer| peer < ACP_APPROVAL_POSTURE_SINCE)
            && !serde_json::from_value::<ApprovalPosture>(raw.clone())
                .is_ok_and(|posture| posture.is_known())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::posture_sent_back_unread;
    use crate::protocol::ACP_APPROVAL_POSTURE_SINCE;

    const OLDER_PEER: Option<u32> = Some(ACP_APPROVAL_POSTURE_SINCE - 1);
    const CURRENT_PEER: Option<u32> = Some(ACP_APPROVAL_POSTURE_SINCE);
    const CLIENT: Option<u32> = None;

    #[test]
    fn a_posture_spelled_as_the_fallback_is_sent_back_unread_whoever_sends_it() {
        let unknown = json!({ "provider": "unknown" });
        for sender in [OLDER_PEER, CURRENT_PEER, CLIENT] {
            assert!(
                posture_sent_back_unread(Some(&unknown), sender),
                "{sender:?}"
            );
        }
    }

    #[test]
    fn a_value_spelled_as_the_fallback_is_sent_back_unread() {
        let value = json!({ "provider": "copilot", "permissions": "unknown" });
        assert!(posture_sent_back_unread(Some(&value), CURRENT_PEER));
    }

    #[test]
    fn an_acp_provider_named_as_the_fallback_is_named_so() {
        let named = json!({ "provider": "acp", "provider_id": "unknown", "permissions": "ask" });
        assert!(!posture_sent_back_unread(Some(&named), CURRENT_PEER));
    }

    #[test]
    fn an_older_peers_posture_this_server_does_not_know_is_the_peers_to_update() {
        let newer = json!({ "provider": "gemini_native", "mode": "careful" });
        assert!(posture_sent_back_unread(Some(&newer), OLDER_PEER));
    }

    #[test]
    fn a_newer_sides_posture_this_server_does_not_know_is_this_servers_to_update() {
        let newer = json!({ "provider": "gemini_native", "mode": "careful" });
        assert!(!posture_sent_back_unread(Some(&newer), CURRENT_PEER));
        assert!(!posture_sent_back_unread(Some(&newer), Some(u32::MAX)));
        assert!(!posture_sent_back_unread(Some(&newer), CLIENT));
        let newer_value = json!({ "provider": "copilot", "permissions": "askOnce" });
        assert!(!posture_sent_back_unread(Some(&newer_value), CURRENT_PEER));
    }

    #[test]
    fn a_known_posture_or_none_is_not_sent_back_unread() {
        let known = json!({ "provider": "copilot", "permissions": "allowAll" });
        let acp = json!({ "provider": "acp", "provider_id": "gemini", "permissions": "dontAsk" });
        for sender in [OLDER_PEER, CURRENT_PEER, CLIENT] {
            assert!(!posture_sent_back_unread(Some(&known), sender));
            assert!(!posture_sent_back_unread(Some(&acp), sender));
            assert!(!posture_sent_back_unread(None, sender));
            assert!(!posture_sent_back_unread(Some(&json!(null)), sender));
        }
    }
}
