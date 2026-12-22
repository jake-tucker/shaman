//! Local administration shared by both clients.
use shaman_client_model::access::{PeerAnswer, PeerAsk};
use shaman_managed_client::Administration;
use std::time::Duration;

/// Submit the reviewed sources once. A changed offer needs a new decision.
pub async fn issue_invite(
    local: &Administration,
    request: shaman_protocol::IssueInviteRequest,
) -> shaman_client_model::invite_ways::IssueResult {
    use shaman_client_model::invite_ways::IssueFailure;
    local.issue_invite(request).await.map_err(|error| {
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<shaman_protocol::SessionError>())
            .map_or(IssueFailure::Unconfirmed, |e| {
                IssueFailure::Refused(Box::new(e.clone()))
            })
    })
}

/// Never retry a lost activation reply. Both clients follow the authoritative
/// settings and running state on their local event stream.
pub async fn prepare_serving(
    local: &Administration,
    review: &shaman_protocol::ServingReview,
) -> anyhow::Result<shaman_protocol::ServingPreparation> {
    local.prepare_reviewed_serving(review).await
}

/// A missing or superseded review can never become an unguarded CLI rotation.
pub async fn replace_identity(
    local: &Administration,
    review: Option<[u8; 32]>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        review.is_some(),
        "{}",
        shaman_client_model::identity_copy::CHANGED_REVIEW
    );
    local
        .rotate_identity_with(shaman_protocol::IdentityRotateRequest {
            review,
            ..Default::default()
        })
        .await
        .map(drop)
}

/// An unanswered submission is reconciled by its original ID, never submitted again.
pub async fn edit_remote(
    local: &Administration,
    edit: shaman_protocol::RemoteEdit,
) -> crate::RuntimeEvent {
    let id = edit.id;
    let result = match local
        .remote_edit(shaman_protocol::RemoteEditRequest::Apply(edit))
        .await
    {
        Ok(Some(result)) => result,
        _ => local
            .remote_edit(shaman_protocol::RemoteEditRequest::Lookup(id))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| Err(shaman_client_model::remote_edit::UNKNOWN.to_owned())),
    };
    crate::RuntimeEvent::RemoteEdit((id, result))
}

/// Carry the caller's request token unchanged through exactly one local edit.
pub async fn answer_peer<R, E>(
    commands: &Administration,
    ask: PeerAsk<R>,
    failure: impl FnOnce(anyhow::Error) -> E,
) -> PeerAnswer<R, E> {
    match ask {
        PeerAsk::Update {
            request_id,
            peer_id,
            request,
        } => PeerAnswer::Updated {
            request_id,
            result: commands
                .update_peer(&peer_id, &request)
                .await
                .map(drop)
                .map_err(failure),
        },
        PeerAsk::Remove {
            paired_at,
            request_id,
            peer_id,
        } => PeerAnswer::Removed {
            request_id,
            result: commands
                .remove_reviewed_peer(&peer_id, paired_at)
                .await
                .map_err(failure),
        },
        PeerAsk::RemoveRemote { request_id, target } => PeerAnswer::RemoteRemoved {
            request_id,
            result: commands
                .remove_reviewed_remote(&target.name, &target.fingerprint)
                .await
                .map_err(failure),
        },
        PeerAsk::EndInvite { request_id, serial } => PeerAnswer::Removed {
            request_id,
            result: commands.end_invite(serial).await.map_err(failure),
        },
        PeerAsk::RemoveEvery { request_id, review } => PeerAnswer::Removed {
            request_id,
            result: commands
                .remove_reviewed_peers(Some(&review))
                .await
                .map(drop)
                .map_err(failure),
        },
        PeerAsk::SetNetworkSharing {
            request_id,
            peer_id,
            share,
        } => PeerAnswer::NetworkSharingSet {
            request_id,
            result: commands
                .set_peer_network_sharing(&peer_id, share)
                .await
                .map(drop)
                .map_err(failure),
            peer_id,
        },
    }
}

pub async fn check_connectivity(
    commands: &Administration,
    name: &str,
) -> anyhow::Result<shaman_protocol::RemoteHealth> {
    // The server owns the deadline. Let it return results for faster ways
    // even when a slower way needs the entire budget.
    commands.check_connectivity(name).await
}

/// Asks how the Remote `name`, chosen for new Sessions to begin on, stands now:
/// whether either side is too old for the other among the rest, which
/// [`check_connectivity`] does not ask. `None` where it can't be asked.
pub async fn ask_chosen_remote(
    commands: &Administration,
    name: &str,
) -> Option<shaman_protocol::RemoteStatus> {
    // Chosen by its reader, it is woken as the Landing's moving there would.
    match commands.probe_remote_with_wake(name, true).await {
        Ok(health) => Some(health.status),
        Err(error) => {
            tracing::debug!(%error, "could not ask a remote chosen to begin on how it stands");
            None
        }
    }
}

/// How often the Server is told again of a Notice raised that it has yet to
/// hear of: each wait twice the last, from `first`, up to `longest`.
#[derive(Clone, Copy, Debug)]
struct TellingPace {
    first: Duration,
    longest: Duration,
}

const TELLING_PACE: TellingPace = TellingPace {
    first: Duration::from_secs(1),
    longest: Duration::from_secs(30),
};

/// What came of telling the Server once.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Told {
    /// It heard, or there is nothing left to tell it: the Relay or the offer
    /// is gone.
    Heard,
    /// It did not hear — it could not store it, or was not reached — and is
    /// to be told again.
    Unheard,
}

impl Told {
    fn of<T>(result: &anyhow::Result<T>) -> Self {
        match result {
            Ok(_) => Self::Heard,
            Err(error)
                if error
                    .downcast_ref::<shaman_protocol::SessionError>()
                    .is_some_and(|refused| {
                        matches!(
                            refused.code,
                            shaman_protocol::SessionErrorCode::RelayNotFound
                                | shaman_protocol::SessionErrorCode::OfferNotFound
                        )
                    }) =>
            {
                Self::Heard
            }
            Err(_) => Self::Unheard,
        }
    }
}

/// Tells the Server by `tell` until it hears, waiting between tries as
/// `pace` says.
async fn tell_until_heard<Tell, Telling>(mut tell: Tell, pace: TellingPace)
where
    Tell: FnMut() -> Telling,
    Telling: std::future::Future<Output = Told>,
{
    let mut wait = pace.first;
    while tell().await == Told::Unheard {
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(pace.longest);
    }
}

/// Claims of the Client's own Server, as the Client run `claimant`, the Notice
/// of the offer to pair back `id`, again and again while it does not hear, as a
/// Relay's is, answering on `answers` whether it gave it this Client.
pub fn spawn_offer_notice_claim<A: Send + 'static>(
    commands: Administration,
    id: uuid::Uuid,
    claimant: uuid::Uuid,
    answers: tokio::sync::mpsc::UnboundedSender<A>,
    answer: fn(uuid::Uuid, bool) -> A,
) {
    spawn_offer_notice_claim_with_retry(
        commands,
        id,
        claimant,
        answers,
        answer,
        TELLING_PACE.first,
    );
}

/// Same attachment and claimant across lost replies. The first retry delay is injectable.
pub fn spawn_offer_notice_claim_with_retry<A: Send + 'static>(
    commands: Administration,
    id: uuid::Uuid,
    claimant: uuid::Uuid,
    answers: tokio::sync::mpsc::UnboundedSender<A>,
    answer: fn(uuid::Uuid, bool) -> A,
    first: Duration,
) {
    let channel = answers.clone();
    tokio::spawn(async move {
        let claim = || async {
            // The claim reply can arrive after another client answered.
            // Read back before interrupting, then check the live stream too.
            let claim = match commands.claim_offer_notice(id, claimant).await {
                Ok(true) => commands.list_offers().await.map(|offers| {
                    offers
                        .held
                        .iter()
                        .any(|o| shaman_client_model::access::pending_notice(o, id))
                }),
                other => other,
            };
            if let Ok(claimed) = claim {
                let _ = answers.send(answer(id, claimed));
            }
            Told::of(&claim)
        };
        tokio::select! {
            _ = channel.closed() => {}
            _ = tell_until_heard(claim, TellingPace { first, ..TELLING_PACE }) => {}
        }
    });
}

/// Claims of the Client's own Server, as the Client run `claimant`, the
/// Notice of the Relay at `address` coming to need a login in `lapse` — again
/// and again while it does not hear, so a Server that could not store its
/// giving at first is asked once it can, and one that gave it as an answer
/// was lost says so again — answering on `answers` whether it gave it this
/// Client.
pub fn spawn_relay_notice_claim<A: Send + 'static>(
    commands: Administration,
    address: String,
    lapse: uuid::Uuid,
    claimant: uuid::Uuid,
    answers: tokio::sync::mpsc::UnboundedSender<A>,
    answer: fn(String, uuid::Uuid, bool) -> A,
) {
    let channel = answers.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = channel.closed() => {}
            _ = tell_until_heard(
            move || {
                let commands = commands.clone();
                let address = address.clone();
                let answers = answers.clone();
                // Why it was not heard is not Logged: it names the Relay
                // (ADR-0008).
                async move {
                    let claim = commands
                        .claim_relay_login_needed_notice(&address, lapse, claimant)
                        .await;
                    if let Ok(claimed) = claim {
                        let _ = answers.send(answer(address, lapse, claimed));
                    }
                    Told::of(&claim)
                }
            },
            TELLING_PACE,
        ) => {} }
    });
}

#[cfg(test)]
mod relay_notice_tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use shaman_protocol::{SessionError, SessionErrorCode};

    use super::{TellingPace, Told, tell_until_heard};

    /// Claiming a Notice of the Server goes on, at a pace that slows but is
    /// bounded, until it hears — a Server that could not store its giving at
    /// first is asked again until it can — and stops as soon as it has.
    #[tokio::test]
    async fn a_notice_the_server_did_not_hear_claimed_is_claimed_again_until_it_does() {
        let tries = Arc::new(AtomicUsize::new(0));
        let counted = tries.clone();
        tokio::time::timeout(
            Duration::from_secs(5),
            tell_until_heard(
                move || {
                    let tried = counted.fetch_add(1, Ordering::SeqCst) + 1;
                    async move {
                        if tried < 4 {
                            Told::Unheard
                        } else {
                            Told::Heard
                        }
                    }
                },
                TellingPace {
                    first: Duration::from_millis(1),
                    longest: Duration::from_millis(2),
                },
            ),
        )
        .await
        .expect("the server is told until it hears");
        assert_eq!(tries.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn only_a_relay_gone_ends_the_telling_without_the_server_hearing() {
        let refused = |code| {
            Err::<bool, _>(anyhow::Error::new(SessionError::new(
                code,
                "the server's own words",
            )))
        };
        assert_eq!(
            Told::of(&refused(SessionErrorCode::RelayNotFound)),
            Told::Heard
        );
        assert_eq!(
            Told::of(&refused(SessionErrorCode::RelayRecordsUnwritable)),
            Told::Unheard,
            "a server that could not store it is told again"
        );
        assert_eq!(
            Told::of::<bool>(&Err(anyhow::anyhow!(
                "send relay login-needed notice claim"
            ))),
            Told::Unheard,
            "nor a server not reached"
        );
    }
}
