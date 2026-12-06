//! What the Client says of why a Remote cannot be reached, where its user can
//! do something about it rather than wait: in brief, on a line that names the
//! Remote, and in full, with what to do, wherever there is room for it. Each
//! names what is in the way first, so a line cut short still says it. A loss
//! for any other reason says no more than that the Remote is Unreachable.

use crate::protocol::UnreachableReason;

/// What the offer to try again says where a login is what is in the way.
pub(super) const LOG_IN_TO_TRY_AGAIN: &str = "Log in to try again";

/// What the offer to try again a Remote out of reach for `reason` says: where
/// a login is what is in the way, that it is needed, since that offer leads
/// to the login rather than trying again at once.
pub(super) fn offer(reason: Option<&UnreachableReason>) -> &'static str {
    match reason {
        Some(UnreachableReason::RelayLoginNeeded { .. }) => LOG_IN_TO_TRY_AGAIN,
        Some(
            UnreachableReason::RelayCapReached { .. }
            | UnreachableReason::RelayDifferentAccounts { .. }
            | UnreachableReason::WslDistroMissing { .. }
            | UnreachableReason::WslServerStopped { .. }
            | UnreachableReason::WslDistroStopped { .. }
            | UnreachableReason::WslUnavailable { .. },
        )
        | None => "Try again",
        Some(UnreachableReason::Unknown) => "Try again",
    }
}

/// `reason` in brief.
pub(super) fn brief(reason: &UnreachableReason) -> String {
    shaman_client_model::connection::unreachable_reason_brief(reason)
}

/// `reason` in full, with what its user can do about it.
pub(super) fn in_full(reason: &UnreachableReason) -> String {
    shaman_client_model::connection::unreachable_reason_in_full(reason)
}
