//! The steers one stretch of Copilot's loop has been sent and has not yet taken up.
//!
//! Copilot never refuses a steer. It answers `session.send` with the id of the message it
//! accepted, and names that id again in the `user.message` it writes as a loop takes the message
//! up. A steer that reaches it from the loop's final message on is taken up only after the loop
//! has reported idle, in a run of its own that begins a few milliseconds later, as CLI 1.0.117
//! was seen to do (#813). So an idle that comes while a steer is still untaken does not end the
//! Turn the steer joined: the run it begins is that Turn's, and its idle settles it.
//!
//! The Claude adapter keeps its Turn open the same way (`claude/turn_in_flight.rs`), but there
//! Shaman mints the id it writes the message under, so the message is waited on from the moment
//! it is written. Here the id is Copilot's, and it comes back on the send's answer, which the SDK
//! hands to Shaman apart from the timeline that names it again: a steer is waited on from the
//! moment it is admitted, while its send is out, and a report read before the answer that names
//! the id is kept for the answer to find.
//!
//! Copilot reports what became of a message it accepted in one of three ways, each by the id, and
//! each releases the steer:
//!
//! - a `user.message` as a loop takes it up, which runs, and whose run's idle settles the Turn;
//! - a `session.warning` of type `policy_blocked`, written in place of any `user.message` where a
//!   policy — a hook of the user's among them — blocked it, which runs nothing, and after which
//!   Copilot goes idle: that idle settles the Turn;
//! - a `session.error` naming it as the message whose request failed, which may come before any
//!   `user.message`, and which fails the Turn: Copilot goes idle after it, as it does whenever its
//!   loop stops, and that idle settles the Turn.
//!
//! Every release so leaves the Turn to the next idle. A Turn settled at a release would leave
//! Copilot's idle after it to settle whichever Turn began next; one waiting on an idle that never
//! comes is still settled by the reader's interrupt. The SDK's own `send_and_wait` takes the first
//! two as the request starting and finishes on the `session.idle` after, but finishes at once on
//! the error, which says nothing of whether an idle follows it.
//! A steer blocked after Copilot answered its send stands delivered in the Turn it joined, since
//! that answer is what the Session was told (#902).
//!
//! A send Copilot answers with no id leaves nothing to wait on: no report could be told for it,
//! and the Turn settles on its idle as it did before Copilot named its messages.
//!
//! An idle read once the reader's interrupt has sent its abort settles the Turn whatever steer is
//! outstanding, and an abort that ends in no idle within the interrupt's bound leaves the
//! interrupt to settle the Turn as interrupted. A steer admitted before it whose
//! send reaches Copilot only after the abort is then run by Copilot with no Turn to show it in,
//! and stands delivered in the interrupted Turn: Copilot's wire puts no order between a send and
//! an abort, and a Prompt's own send has the same race.

/// What one stretch of the loop still waits on of the steers sent into it.
#[derive(Debug, Default)]
pub(super) struct UntakenSteers {
    /// Steers admitted whose `session.send` has not been answered.
    sending: usize,
    /// The ids Copilot answered steers with that no `user.message` has named yet.
    accepted: Vec<String>,
    /// The ids `user.message` named while a send was out, which its answer may name.
    taken_early: Vec<String>,
}

impl UntakenSteers {
    /// A steer is about to be sent.
    pub(super) fn admit(&mut self) {
        self.sending += 1;
    }

    /// Copilot answered the send of one admitted steer: with the id it accepted the message
    /// under, or with nothing to wait on, where the send failed or named no id.
    pub(super) fn answered(&mut self, accepted: Option<&str>) {
        self.sending = self.sending.saturating_sub(1);
        if let Some(id) = accepted.filter(|id| !id.is_empty()) {
            match self.taken_early.iter().position(|taken| taken == id) {
                Some(taken) => {
                    self.taken_early.swap_remove(taken);
                }
                None => self.accepted.push(id.to_owned()),
            }
        }
        if self.sending == 0 {
            self.taken_early.clear();
        }
    }

    /// Copilot has reported what became of the message it accepted under `id`: a loop took it
    /// up, or it was blocked or failed before any loop could. Answers whether it is one this
    /// stretch waits on, or may be once a send still out is answered: either way it is waited on
    /// no longer.
    pub(super) fn reported(&mut self, id: &str) -> bool {
        if let Some(accepted) = self.accepted.iter().position(|accepted| accepted == id) {
            self.accepted.swap_remove(accepted);
            return true;
        }
        if self.sending > 0 {
            self.taken_early.push(id.to_owned());
            return true;
        }
        false
    }

    /// Whether nothing sent into the stretch is still waited on.
    pub(super) fn is_empty(&self) -> bool {
        self.sending == 0 && self.accepted.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::UntakenSteers;

    #[test]
    fn a_steer_is_waited_on_from_its_admission_until_a_loop_takes_it_up() {
        let mut steers = UntakenSteers::default();
        assert!(steers.is_empty());
        steers.admit();
        assert!(!steers.is_empty(), "its send is out");
        steers.answered(Some("m-steer"));
        assert!(
            !steers.is_empty(),
            "Copilot accepted it and has not taken it up"
        );
        assert!(steers.reported("m-steer"));
        assert!(steers.is_empty());
    }

    #[test]
    fn a_take_up_read_ahead_of_the_sends_answer_is_found_by_the_answer() {
        let mut steers = UntakenSteers::default();
        steers.admit();
        assert!(steers.reported("m-steer"), "the send is still out");
        assert!(!steers.is_empty(), "the send has not been answered");
        steers.answered(Some("m-steer"));
        assert!(
            steers.is_empty(),
            "the answer names the message already taken up"
        );
    }

    #[test]
    fn a_send_that_fails_or_names_no_id_leaves_nothing_to_wait_on() {
        let mut steers = UntakenSteers::default();
        steers.admit();
        steers.answered(None);
        assert!(steers.is_empty());
        steers.admit();
        steers.answered(Some(""));
        assert!(steers.is_empty());
    }

    #[test]
    fn a_message_no_steer_of_the_stretch_was_sent_as_is_none_of_its_own() {
        let mut steers = UntakenSteers::default();
        assert!(!steers.reported("m-prompt"));
        steers.admit();
        steers.answered(Some("m-steer"));
        assert!(!steers.reported("m-other"));
        assert!(!steers.is_empty());
    }

    #[test]
    fn what_was_read_ahead_is_forgotten_once_no_send_is_out() {
        let mut steers = UntakenSteers::default();
        steers.admit();
        steers.reported("m-unrelated");
        steers.answered(Some("m-steer"));
        steers.admit();
        steers.answered(Some("m-unrelated"));
        assert!(steers.reported("m-steer"));
        assert!(
            !steers.is_empty(),
            "an id read while the first send was out is not kept for a later one"
        );
        assert!(steers.reported("m-unrelated"));
        assert!(steers.is_empty());
    }

    #[test]
    fn several_steers_are_each_waited_on_until_each_is_taken_up() {
        let mut steers = UntakenSteers::default();
        steers.admit();
        steers.admit();
        steers.answered(Some("m-one"));
        steers.answered(Some("m-two"));
        assert!(steers.reported("m-two"));
        assert!(!steers.is_empty());
        assert!(steers.reported("m-one"));
        assert!(steers.is_empty());
    }
}
