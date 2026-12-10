//! Classification shared by every stream a reader opens over a transport.

use crate::protocol::{
    PeerCapability, RemoteStatus, SessionError, SessionErrorCode, UnreachableReason,
};

use crate::{
    RecoveryBackoff,
    transport::{self, Transport, TransportResponse},
};

pub(crate) enum RemoteConnectionFailure {
    /// The Remote could not be reached just now, and is tried again later;
    /// where its user can do something about it, why.
    Transient(Option<UnreachableReason>),
    Terminal {
        status: RemoteStatus,
        message: String,
    },
    Rejected(String),
    /// The Server refused this side for what it may not do there: `required`
    /// where it named the Capability wanting, and this build knows it. The
    /// Pairing stands and the Server answers, so it is neither out of reach
    /// nor tried again: the reader is parked until the Server allows it
    /// ([`Parking`]).
    Forbidden {
        code: SessionErrorCode,
        message: String,
        required: Option<PeerCapability>,
    },
    /// The asking side holds no such Remote: one removed or renamed is never
    /// reached by asking again.
    Removed(String),
    /// The Server holds no Session the request named — never did, or no
    /// longer does. A subscription that has already heard from that Session
    /// reads it as the Session having been deleted.
    Missing(String),
    /// The Server the transport was bound to has been replaced, so the
    /// reading ends without complaint, for its reader to open afresh.
    Replaced,
}

/// Where a reader a Server refused for what it may not do there waits, asking
/// nothing, until the Server allows it (ADR-0106).
#[derive(Default)]
pub(crate) struct Parking {
    /// Whether the last thing asked was refused so too, though it was said to
    /// be allowed: a Server that says one thing and does another.
    refused_before: bool,
}

impl Parking {
    /// Waits until the Server `transport` reaches is worth asking again for
    /// what takes `wanted`. Refused again the moment it was said to be
    /// allowed, a reader waits out `backoff` first, so no such Server is asked
    /// without end.
    pub(crate) async fn wait(
        &mut self,
        transport: &dyn Transport,
        wanted: Option<PeerCapability>,
        backoff: &mut RecoveryBackoff,
    ) {
        if std::mem::replace(&mut self.refused_before, true) {
            tokio::time::sleep(backoff.next()).await;
        }
        transport.allowed_again(wanted).await;
    }

    /// Whether the last thing asked was refused so too.
    pub(crate) fn refused_before(&self) -> bool {
        self.refused_before
    }

    /// The Server answered what was asked.
    pub(crate) fn allowed(&mut self) {
        self.refused_before = false;
    }
}

/// What came of a request a reader sent: the answer to read on, or what
/// failed, whether the transport could not reach the Server or the Server
/// refused.
pub(crate) async fn classify(
    response: Result<TransportResponse, SessionError>,
) -> Result<TransportResponse, RemoteConnectionFailure> {
    let response = match response {
        Ok(response) => response,
        // The transport alone can say it will never reach the Server again;
        // a Server's refusal under that code is just a refusal.
        Err(error) if error.code == SessionErrorCode::ServerReplaced => {
            return Err(RemoteConnectionFailure::Replaced);
        }
        // Not reaching the Server is, like a Server failing, worth trying
        // again.
        Err(error) => return Err(failure_of(error, true)),
    };
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    match transport::read_json::<SessionError>(response).await {
        Some(error) => Err(failure_of(error, status.is_server_error())),
        None if status.is_server_error() => Err(RemoteConnectionFailure::Transient(None)),
        None if status == http::StatusCode::NOT_FOUND => Err(RemoteConnectionFailure::Rejected(
            too_old_for_this().message,
        )),
        None => Err(RemoteConnectionFailure::Rejected(format!(
            "Server rejected the request with {status}"
        ))),
    }
}

/// What `error` failed a request for, `server_error` saying whether it is a
/// failure to be tried again whatever its code.
fn failure_of(error: SessionError, server_error: bool) -> RemoteConnectionFailure {
    match error.code {
        SessionErrorCode::PairingAuthenticationFailed => RemoteConnectionFailure::Terminal {
            status: RemoteStatus::Revoked,
            message: "Remote revoked this pairing".to_owned(),
        },
        SessionErrorCode::PeerCapabilityRequired | SessionErrorCode::PeerPostureCeilingExceeded => {
            RemoteConnectionFailure::Forbidden {
                code: error.code,
                message: error.message,
                required: error.required_capability,
            }
        }
        // The Pairing stands, so nothing is tried again until the side
        // behind is updated.
        SessionErrorCode::PairingPeerBehind => RemoteConnectionFailure::Terminal {
            status: RemoteStatus::Ahead,
            message: error.message,
        },
        SessionErrorCode::PairingServerBehind => RemoteConnectionFailure::Terminal {
            status: RemoteStatus::Behind,
            message: error.message,
        },
        SessionErrorCode::PairingConnectionFailed | SessionErrorCode::ServerUnreachable => {
            RemoteConnectionFailure::Transient(error.unreachable)
        }
        // The asking side holds no such Remote: one removed or paired again
        // under another name is never reached by asking again, however the
        // failure came back — a local Server's proxy refusing it, or a
        // Pairing transport failing to reach it.
        SessionErrorCode::RemoteNotFound => RemoteConnectionFailure::Removed(error.message),
        // The Server refused this one command as asked by a Client too old to have meant it, in
        // words naming the side to update; the Pairing stands, and everything else is still
        // asked, unlike a refusal of the side behind.
        SessionErrorCode::ClientTooOld => RemoteConnectionFailure::Rejected(error.message),
        _ if server_error => RemoteConnectionFailure::Transient(error.unreachable),
        SessionErrorCode::SessionNotFound => RemoteConnectionFailure::Missing(error.message),
        _ => RemoteConnectionFailure::Rejected(error.message),
    }
}

/// What a Server answering a bare not-found is refused as: one older than
/// what was asked of it, which knows no such route, since a Server that has
/// the route says in a Session error what it did not find (ADR-0078).
pub(crate) fn too_old_for_this() -> SessionError {
    SessionError::new(
        SessionErrorCode::ServerTooOld,
        crate::protocol::TOO_OLD_FOR_THIS.to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a Server answers with `status` and `body`.
    fn answered(status: u16, body: serde_json::Value) -> Result<TransportResponse, SessionError> {
        let mut response = http::Response::new(transport::full_body(body.to_string()));
        *response.status_mut() = http::StatusCode::from_u16(status).expect("a status");
        Ok(response)
    }

    #[tokio::test]
    async fn a_refusal_under_a_code_a_newer_server_added_is_rejected_in_its_own_words() {
        let refused = classify(answered(
            409,
            serde_json::json!({
                "code": "a_code_added_since_this_build",
                "message": "The Remote is mid-upgrade",
            }),
        ))
        .await;

        assert!(
            matches!(
                refused,
                Err(RemoteConnectionFailure::Rejected(ref message))
                    if message == "The Remote is mid-upgrade"
            ),
            "the message beside the code is what is passed on"
        );
    }

    #[tokio::test]
    async fn a_failure_to_reach_for_a_reason_a_newer_server_added_is_still_tried_again() {
        let failed = classify(answered(
            409,
            serde_json::json!({
                "code": "pairing_connection_failed",
                "message": "The Remote could not be reached",
                "unreachable": { "reason": "a_reason_added_since_this_build" },
            }),
        ))
        .await;

        assert!(
            matches!(failed, Err(RemoteConnectionFailure::Transient(None))),
            "the reason this build does not know reads as none, and the failure as one to reach"
        );
    }

    /// A Remote the asking side no longer holds is refused the same whether
    /// a local Server's proxy said so or a Pairing transport did: what reads
    /// it ends rather than trying a Remote that is gone again and again.
    #[tokio::test]
    async fn a_remote_no_longer_held_is_refused_however_the_failure_came_back() {
        let error = || SessionError::new(SessionErrorCode::RemoteNotFound, "Remote not found");
        let through_the_proxy = classify(answered(
            404,
            serde_json::to_value(error()).expect("encode the refusal"),
        ))
        .await;
        let over_a_pairing = classify(Err(error())).await;

        for (way, failure) in [
            ("through the proxy", through_the_proxy),
            ("over a Pairing", over_a_pairing),
        ] {
            assert!(
                matches!(
                    failure,
                    Err(RemoteConnectionFailure::Removed(ref message))
                        if message == "Remote not found"
                ),
                "{way}, the Remote's absence is its removal, not a failure to reach"
            );
        }
    }

    /// A Client too old for one command it sent is refused that command alone, in the Server's
    /// own words, however the refusal came back: never tried again as a failure to reach, as one
    /// a Pairing transport carries back otherwise is, and no refusal of the side behind.
    #[tokio::test]
    async fn a_client_too_old_for_one_command_is_refused_it_alone_in_the_servers_words() {
        let message = "Update Shaman on this client to change this provider's approval posture.";
        let error = || SessionError::new(SessionErrorCode::ClientTooOld, message.to_owned());
        let through_the_proxy = classify(answered(
            400,
            serde_json::to_value(error()).expect("encode the refusal"),
        ))
        .await;
        let over_a_pairing = classify(Err(error())).await;

        for (way, refused) in [
            ("through the proxy", through_the_proxy),
            ("over a Pairing", over_a_pairing),
        ] {
            assert!(
                matches!(
                    refused,
                    Err(RemoteConnectionFailure::Rejected(ref said)) if said == message
                ),
                "{way}, the command is refused in the Server's words, and nothing more"
            );
        }
    }

    /// A Remote refusing this side what it may not do there answers, so it is
    /// neither out of reach nor tried again; what it names that this build
    /// does not know leaves its words to say why (ADR-0078).
    #[tokio::test]
    async fn a_refusal_of_what_this_side_may_not_do_is_neither_transient_nor_terminal() {
        let said = "Reading sessions is not allowed on that server.";
        for (code, named, expected) in [
            (
                "peer_capability_required",
                serde_json::json!({ "required_capability": "sessions:read" }),
                Some(PeerCapability::SessionsRead),
            ),
            (
                "peer_capability_required",
                serde_json::json!({ "required_capability": "terminal:open" }),
                None,
            ),
            ("peer_capability_required", serde_json::json!({}), None),
            (
                "peer_posture_ceiling_exceeded",
                serde_json::json!({ "posture_ceiling": "supervised" }),
                None,
            ),
        ] {
            let mut body = serde_json::json!({ "code": code, "message": said });
            body.as_object_mut()
                .unwrap()
                .extend(named.as_object().unwrap().clone());
            let refused = classify(answered(403, body.clone())).await;
            let Err(RemoteConnectionFailure::Forbidden {
                code: refused_under,
                message,
                required,
            }) = refused
            else {
                panic!("{body} is a refusal to park on");
            };
            assert_eq!(refused_under.wire_name(), code);
            assert_eq!(message, said);
            assert_eq!(required, expected, "{body}");
        }
    }

    /// A refusal that says which side of the Pairing is behind ends the
    /// reading under the status naming the side to update, in the words
    /// the refusal gave.
    #[tokio::test]
    async fn a_refusal_naming_the_side_behind_ends_the_reading_under_that_side() {
        for (code, status) in [
            ("pairing_peer_behind", RemoteStatus::Ahead),
            ("pairing_server_behind", RemoteStatus::Behind),
        ] {
            let refused = classify(answered(
                409,
                serde_json::json!({ "code": code, "message": "update Shaman" }),
            ))
            .await;
            assert!(
                matches!(
                    refused,
                    Err(RemoteConnectionFailure::Terminal { status: ended, ref message })
                        if ended == status && message == "update Shaman"
                ),
                "{code}"
            );
        }
    }

    /// A Server that answers a route it does not have with a bare not-found
    /// is older than what was asked of it.
    #[tokio::test]
    async fn a_not_found_saying_nothing_reads_as_that_server_being_too_old_for_this() {
        let mut response = http::Response::new(transport::full_body(String::new()));
        *response.status_mut() = http::StatusCode::NOT_FOUND;

        let refused = classify(Ok(response)).await;

        assert!(
            matches!(
                refused,
                Err(RemoteConnectionFailure::Rejected(ref message))
                    if message == "That server is too old for this; update Shaman there"
            ),
            "the reader is told which side to update"
        );
    }

    #[tokio::test]
    async fn only_the_transport_can_say_the_server_was_replaced() {
        let refused = classify(answered(
            409,
            serde_json::json!({
                "code": "server_replaced",
                "message": "A Server claiming what no Server sends",
            }),
        ))
        .await;
        assert!(
            matches!(
                refused,
                Err(RemoteConnectionFailure::Rejected(ref message))
                    if message == "A Server claiming what no Server sends"
            ),
            "a Server's answer under that code is a refusal like any other"
        );

        let replaced = classify(Err(SessionError::new(
            SessionErrorCode::ServerReplaced,
            "replaced",
        )))
        .await;
        assert!(matches!(replaced, Err(RemoteConnectionFailure::Replaced)));
    }
}
