//! What the Client says of why a Remote cannot be reached, where its user can
//! do something about it rather than wait: in brief, on a line that names the
//! Remote, and in full, with what to do, wherever there is room for it. Each
//! names what is in the way first, so a line cut short still says it. A loss
//! for any other reason says no more than that the Remote is Unreachable.

use crate::protocol::UnreachableReason;

pub(super) fn offer(
    state: &super::state::TuiState,
    origin: &crate::protocol::Outlook,
) -> &'static str {
    state.recovery_action(origin).label()
}

/// `reason` in brief.
pub(super) fn brief(reason: &UnreachableReason) -> String {
    shaman_client_model::connection::unreachable_reason_brief(reason)
}

/// `reason` in full, with what its user can do about it.
pub(super) fn in_full(reason: &UnreachableReason) -> String {
    shaman_client_model::connection::unreachable_reason_in_full(reason)
}
