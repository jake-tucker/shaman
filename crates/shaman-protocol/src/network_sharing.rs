//! Per-directed-pairing network sharing consent state (Spec #1276 Phase 3,
//! #1249, #1274, #1291).
//!
//! For each directed pairing `A -> B`, both endpoints independently choose
//! whether the pairing's existence and connection details may be disclosed to
//! authorised `network:read` viewers (including while idle). Either endpoint
//! can veto disclosure locally at any time, withdrawal takes effect locally
//! immediately, and confirmed agreement at both ends is required before the
//! pairing is effectively shared.

use serde::{Deserialize, Serialize};

/// First pairing protocol version supporting authenticated per-pairing network
/// sharing consent exchange over `GET /v1/pairing/updates` and
/// `POST /v1/pairing/network-sharing` (ADR-0078, #1291).
pub const NETWORK_SHARING_SINCE: u32 = 157;

/// First pairing protocol version supporting two-phase reviewed network
/// sharing during pairing (`EnrollmentResponse.serving_share`,
/// `EnrollmentRequest.network_sharing`, and independent reverse pair-back
/// offer choices; ADR-0078, #1274, #1292).
pub const PAIRING_SHARING_REVIEW_SINCE: u32 = 163;

/// Persistent per-directed-pairing sharing consent state held independently on
/// each endpoint of a directed pairing (`Peer` on the Serving Server, `Remote`
/// on the redeeming machine, keyed by directed endpoint identities).
///
/// Unknown or unconfirmed state always stays private.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkSharingState {
    /// This machine's local choice for disclosing this directed pairing.
    #[serde(default)]
    pub local_share: bool,
    /// Monotonic local change sequence number (`0` = default / never changed).
    #[serde(default)]
    pub local_seq: u64,
    /// Highest [`Self::local_seq`] confirmed received by the other endpoint.
    #[serde(default)]
    pub acked_local_seq: u64,
    /// The other endpoint's last reported sharing choice for this directed
    /// pairing, or `None` if not yet known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_share: Option<bool>,
    /// Highest monotonic sequence number received from the other endpoint.
    /// Guards against stale updates and delayed acknowledgements.
    #[serde(default)]
    pub remote_seq: u64,
    /// Whether the other endpoint is known to support per-pairing network
    /// sharing (`Some(true)` = supported, `Some(false)` = older build that
    /// needs updating, `None` = not yet observed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_supported: Option<bool>,
}

impl NetworkSharingState {
    /// Whether this state is completely untouched (default private, nothing
    /// observed or pending). Used to keep serialized legacy/default records
    /// concise.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Updates this machine's local sharing choice. Returns `true` if the
    /// choice changed (incrementing [`Self::local_seq`] so the change is
    /// tracked as pending until confirmed by the other endpoint).
    pub fn set_local_share(&mut self, share: bool) -> bool {
        if self.local_share == share {
            return false;
        }
        self.local_share = share;
        self.local_seq = self.local_seq.saturating_add(1);
        true
    }

    /// Applies the other endpoint's reported choice `(share, seq)`.
    ///
    /// Ignores stale updates (`seq < self.remote_seq`) once any remote choice
    /// has been observed, and marks [`Self::remote_supported`] as `Some(true)`.
    /// Returns `true` if any stored field changed.
    pub fn apply_remote_choice(&mut self, share: bool, seq: u64) -> bool {
        let mut changed = false;
        if self.remote_supported != Some(true) {
            self.remote_supported = Some(true);
            changed = true;
        }
        match self.remote_share {
            Some(_) if seq < self.remote_seq => return changed,
            Some(current) if seq == self.remote_seq => {
                // Same sequence number: only update if not already equal (and
                // prefer private on any contradictory duplicate at seq 0).
                if current != share && !share {
                    self.remote_share = Some(false);
                    changed = true;
                }
                return changed;
            }
            _ => {
                if self.remote_share != Some(share) || self.remote_seq != seq {
                    self.remote_share = Some(share);
                    self.remote_seq = seq;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Preserves this machine's own local sharing choice across a retained
    /// pairing's re-enrollment while resetting all knowledge of the other
    /// endpoint's choice, sequence number, and prior acknowledgements so both
    /// ends must re-confirm agreement on the new pairing lifetime (#1291).
    pub fn retain_local_for_reenrollment(&self) -> Self {
        self.for_reenrollment(None)
    }

    /// Computes the state for a retained or fresh pairing's re-enrollment,
    /// resetting remote knowledge and prior acknowledgements while applying an
    /// optional explicitly reviewed choice `reviewed` via
    /// [`Self::set_local_share`] so any flip monotonically advances
    /// [`Self::local_seq`] (#1291, #1294).
    pub fn for_reenrollment(&self, reviewed: Option<bool>) -> Self {
        let mut next = Self {
            local_share: self.local_share,
            local_seq: self.local_seq,
            acked_local_seq: 0,
            remote_share: None,
            remote_seq: 0,
            remote_supported: None,
        };
        if let Some(desired) = reviewed {
            next.set_local_share(desired);
            if desired && next.local_seq == 0 {
                next.local_seq = 1;
            }
        } else if next.local_share {
            next.local_seq = next.local_seq.max(1);
        } else {
            next.local_seq = 0;
        }
        next
    }

    /// Applies an acknowledgement `ack_seq` from the other endpoint for this
    /// machine's local choice.
    ///
    /// Monotonically advances [`Self::acked_local_seq`] only for valid
    /// acknowledgements within `1..=self.local_seq`: stale acknowledgements
    /// (`<= acked_local_seq`) and mismatched/future acknowledgements
    /// (`> local_seq`, e.g. from a prior epoch) are rejected so they can never
    /// falsely clear a pending withdrawal. Returns `true` if
    /// [`Self::acked_local_seq`] advanced.
    pub fn apply_ack(&mut self, ack_seq: u64) -> bool {
        if ack_seq > self.local_seq || ack_seq <= self.acked_local_seq {
            return false;
        }
        self.acked_local_seq = ack_seq;
        true
    }

    /// Records whether the other endpoint supports per-pairing network
    /// sharing. Returns `true` if the stored value changed.
    pub fn mark_remote_supported(&mut self, supported: bool) -> bool {
        let next = Some(supported);
        if self.remote_supported == next {
            return false;
        }
        self.remote_supported = next;
        if !supported {
            self.remote_share = None;
        }
        true
    }

    /// Whether this machine has a local sharing choice change not yet
    /// confirmed received by the other endpoint.
    pub const fn has_pending_local_sync(&self) -> bool {
        self.acked_local_seq < self.local_seq
    }

    /// Whether this machine has withdrawn sharing locally and is still waiting
    /// for confirmation that the other endpoint received the withdrawal.
    pub const fn has_pending_withdrawal(&self) -> bool {
        !self.local_share && self.acked_local_seq < self.local_seq
    }

    /// Whether this directed pairing is effectively shared right now:
    /// - the pairing is not paused,
    /// - the other endpoint is not known to lack support,
    /// - this machine's local choice is on,
    /// - the other endpoint's confirmed choice is on, and
    /// - the other endpoint has confirmed receiving this machine's current
    ///   choice (`acked_local_seq >= local_seq`).
    ///
    /// Going offline alone does not erase confirmed agreement.
    pub const fn is_confirmed_shared(&self, paused: bool) -> bool {
        !paused
            && !matches!(self.remote_supported, Some(false))
            && self.local_share
            && matches!(self.remote_share, Some(true))
            && self.acked_local_seq >= self.local_seq
    }
}

/// Loopback administration request body for
/// `PUT /v1/pairing/peers/{peer_id}/network-sharing` and
/// `PUT /v1/pairing/remotes/{name}/network-sharing`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetNetworkSharingRequest {
    pub share: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_and_unconfirmed_states_stay_private() {
        let mut state = NetworkSharingState::default();
        assert!(!state.is_confirmed_shared(false));
        assert!(!state.has_pending_local_sync());
        assert!(!state.has_pending_withdrawal());

        // Enabling locally without remote agreement or ack stays private.
        assert!(state.set_local_share(true));
        assert_eq!(state.local_seq, 1);
        assert!(state.has_pending_local_sync());
        assert!(!state.has_pending_withdrawal());
        assert!(!state.is_confirmed_shared(false));

        // Remote says true, but has not yet acked our local_seq=1: still not confirmed.
        assert!(state.apply_remote_choice(true, 1));
        assert!(!state.is_confirmed_shared(false));

        // Remote acks local_seq=1: now confirmed shared!
        assert!(state.apply_ack(1));
        assert!(!state.has_pending_local_sync());
        assert!(state.is_confirmed_shared(false));
        // Paused suspends effective sharing while preserving choices.
        assert!(!state.is_confirmed_shared(true));
    }

    #[test]
    fn offline_withdrawal_takes_effect_immediately_and_rejects_stale_acks() {
        let mut state = NetworkSharingState::default();
        state.set_local_share(true);
        state.apply_remote_choice(true, 1);
        state.apply_ack(1);
        assert!(state.is_confirmed_shared(false));

        // Withdraw locally while offline.
        assert!(state.set_local_share(false));
        assert_eq!(state.local_seq, 2);
        assert!(!state.is_confirmed_shared(false));
        assert!(state.has_pending_withdrawal());

        // Stale ack for seq 1 must not clear pending withdrawal.
        assert!(!state.apply_ack(1));
        assert!(state.has_pending_withdrawal());
        assert!(!state.is_confirmed_shared(false));

        // Out-of-range / mismatched future ack beyond local_seq is rejected
        // and must NOT falsely clear pending withdrawal.
        assert!(!state.apply_ack(99));
        assert_eq!(state.acked_local_seq, 1);
        assert!(state.has_pending_withdrawal());

        // Exact ack for seq 2 clears pending withdrawal while staying private.
        assert!(state.apply_ack(2));
        assert_eq!(state.acked_local_seq, 2);
        assert!(!state.has_pending_withdrawal());
        assert!(!state.is_confirmed_shared(false));
    }

    #[test]
    fn retain_local_for_reenrollment_preserves_local_choice_and_resets_remote_state() {
        let mut state = NetworkSharingState::default();
        state.set_local_share(true);
        state.apply_remote_choice(true, 5);
        state.apply_ack(1);
        assert!(state.is_confirmed_shared(false));

        let retained = state.retain_local_for_reenrollment();
        assert!(retained.local_share);
        assert_eq!(retained.local_seq, 1);
        assert_eq!(retained.acked_local_seq, 0);
        assert_eq!(retained.remote_share, None);
        assert_eq!(retained.remote_seq, 0);
        assert_eq!(retained.remote_supported, None);
        assert!(!retained.is_confirmed_shared(false));

        // A freshly re-paired other endpoint starting at seq 0 can veto immediately.
        let mut retained = retained;
        assert!(retained.apply_remote_choice(false, 0));
        assert_eq!(retained.remote_share, Some(false));
        assert!(!retained.is_confirmed_shared(false));
    }

    #[test]
    fn stale_remote_update_cannot_resurrect_withdrawn_remote_agreement() {
        let mut state = NetworkSharingState::default();
        state.set_local_share(true);
        state.apply_ack(1);
        assert!(state.apply_remote_choice(true, 1));
        assert!(state.is_confirmed_shared(false));

        // Remote withdraws at seq 2.
        assert!(state.apply_remote_choice(false, 2));
        assert!(!state.is_confirmed_shared(false));

        // Late/reordered seq 1 saying true is ignored.
        assert!(!state.apply_remote_choice(true, 1));
        assert_eq!(state.remote_share, Some(false));
        assert_eq!(state.remote_seq, 2);
        assert!(!state.is_confirmed_shared(false));
    }

    #[test]
    fn reviewed_redemption_bumps_seq_when_re_enabling_previously_declined_choice() {
        let mut state = NetworkSharingState::default();
        // Enable (seq 1), decline (seq 2), enable (seq 3), decline (seq 4).
        state.set_local_share(true);
        state.set_local_share(false);
        state.set_local_share(true);
        state.set_local_share(false);
        state.apply_ack(4);
        assert!(!state.local_share);
        assert_eq!(state.local_seq, 4);

        // Re-pairing with reviewed=Some(true) must bump local_seq beyond 4 so
        // the other endpoint does not reject the update as stale.
        let re_enabled = state.for_reenrollment(Some(true));
        assert!(re_enabled.local_share);
        assert_eq!(re_enabled.local_seq, 5);
        assert_eq!(re_enabled.acked_local_seq, 0);
        assert_eq!(re_enabled.remote_share, None);

        // Applying again with the same reviewed choice is idempotent.
        let idempotent = re_enabled.for_reenrollment(Some(true));
        assert_eq!(idempotent, re_enabled);
    }

    #[test]
    fn unsupported_remote_stays_private() {
        let mut state = NetworkSharingState::default();
        state.set_local_share(true);
        state.mark_remote_supported(false);
        assert!(!state.is_confirmed_shared(false));
    }
}
