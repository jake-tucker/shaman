//! The loss of this machine's own Server, as the model keeps it: from the
//! Server's going until a Server answers, and after a new instance answers,
//! until each Session it cut off has been judged against that instance.
//!
//! Every request goes through this machine's own Server, a Remote's among
//! them, so the loss cuts off what was asked of any Server. What it cuts off
//! is owed once a Server answers, and is kept here in one record: the open
//! Session reported missing while it was away, the route whose attach failed
//! meanwhile, and the Sessions read from the Server that went, which a new
//! instance may not hold. The Worktree preparation it cut off is marked on
//! the Prompt on its way instead, which it belongs to: a claim let go of, or
//! a Prompt given up, takes it along.
//!
//! That this machine's Server is away is told by this record alone. The
//! recovery a Client draws ([`crate::connection::Connection`]) is another
//! thing: it ends as a Client connects afresh and at a Manual stop, where
//! the loss lasts until a Server answers.

use std::collections::HashSet;

use shaman_protocol::{Outlook, SessionReference};

use super::ClientModel;

/// This machine's own Server lost, and what the loss cut off.
#[derive(Clone, Debug, Default)]
pub(crate) struct OwnServerLoss {
    /// Whether a Server has answered since, as another instance than the
    /// one that went: an answer from the same instance ends the record.
    answered_as_another: bool,
    /// The Sessions of this machine's Server this Client had read from the
    /// one that went, and held as it went, not yet judged against the Server
    /// answering since: the open one, and each it follows a Prompt in or
    /// awaits a withdrawal from. A fresh reading judges one held; one the
    /// Server answering since reports missing is one it does not hold.
    unjudged: HashSet<SessionReference>,
    /// The open Session, reported missing while the Server was away: judged
    /// as a Server answers, since only then is it known whether the Server
    /// it is missing from is the one it was read from.
    missing: Option<SessionReference>,
    /// The route whose attach failed while the Server was away: attached
    /// again as a Server answers.
    reattach: Option<SessionReference>,
}

/// What a Server's answering owes of what the loss cut off.
#[derive(Debug, Default)]
pub(crate) struct OwedOnAnswer {
    /// The open Session reported missing while the Server was away.
    pub(crate) missing: Option<SessionReference>,
    /// The route to attach again.
    pub(crate) reattach: Option<SessionReference>,
}

impl ClientModel {
    /// Whether this machine's own Server is away: lost, and not answered
    /// since.
    pub(crate) fn own_server_away(&self) -> bool {
        self.own_loss
            .as_ref()
            .is_some_and(|loss| !loss.answered_as_another)
    }

    /// This machine's own Server went: a loss, unless one already stands
    /// unanswered, which this is. The Sessions it held for this Client are
    /// noted as cut off, and what this Client follows waiting there is
    /// judged as after a loss when next read.
    pub(crate) fn lose_own_server(&mut self) {
        if self.own_server_away() {
            return;
        }
        let mut unjudged = self.submissions.sessions_waited_on(&Outlook::Local);
        if let Some(open) = self
            .open
            .reference()
            .filter(|open| open.origin == Outlook::Local)
        {
            unjudged.insert(open.clone());
        }
        self.own_loss = Some(OwnServerLoss {
            unjudged,
            ..OwnServerLoss::default()
        });
        self.submissions.note_server_gone(&Outlook::Local);
    }

    /// This machine's own Server went, and with it whatever was in flight:
    /// the loss, and the Worktree preparation in progress, whose answer
    /// will not come, asked again as a Server answers.
    pub(crate) fn cut_off_with_own_server(&mut self) {
        self.lose_own_server();
        self.submissions.interrupt_preparation(None);
    }

    /// Notes that this Client lost its own Server where none of its streams
    /// said so, as a desktop app's run that ends does: a loss, unless one
    /// already stands unanswered, which cuts off what was in flight. What
    /// this Client holds waiting there is judged as after a loss when next
    /// read, the Session open among them, and a Worktree preparation in
    /// progress, whose answer is lost with the run, is asked again as a
    /// Server answers.
    pub fn note_own_server_lost(&mut self) {
        self.cut_off_with_own_server();
    }

    /// A Server answers again, as another instance than the one that went
    /// where `replaced`: answers what the loss owes, the record kept, where
    /// another instance answered, while Sessions it cut off are still to be
    /// judged against it.
    pub(crate) fn own_server_answered(&mut self, replaced: bool) -> OwedOnAnswer {
        let Some(mut loss) = self.own_loss.take() else {
            return OwedOnAnswer::default();
        };
        let owed = OwedOnAnswer {
            missing: loss.missing.take(),
            reattach: loss.reattach.take(),
        };
        if replaced && !loss.unjudged.is_empty() {
            loss.answered_as_another = true;
            self.own_loss = Some(loss);
        }
        owed
    }

    /// The open Session `missing`, reported missing while this machine's
    /// Server is away, is judged as it answers.
    pub(crate) fn hold_missing_until_answer(&mut self, missing: SessionReference) {
        if let Some(loss) = self.own_loss.as_mut() {
            loss.missing = Some(missing);
        }
    }

    /// The route `route`'s attach failed while this machine's Server is
    /// away, and is asked again as it answers.
    pub(crate) fn reattach_on_answer(&mut self, route: SessionReference) {
        if let Some(loss) = self.own_loss.as_mut() {
            loss.reattach = Some(route);
        }
    }

    /// Whether `session` is one the Server now answering does not hold: one
    /// this Client read from this machine's Server that went, not judged
    /// since, which is missing from the other instance that answered after
    /// it. A Session missing from the very Server it was read from was
    /// deleted there, and one this Client never read from the Server that
    /// went is no more than missing. A Session deleted unheard (after the
    /// new instance answers but before its fresh reading, or just before a
    /// crash) reads the same and is judged not held too, keeping the draft:
    /// the Client cannot tell the two apart, and keeping it is the safer
    /// error.
    pub(crate) fn not_held(&self, session: &SessionReference) -> bool {
        self.own_loss
            .as_ref()
            .is_some_and(|loss| loss.answered_as_another && loss.unjudged.contains(session))
    }

    /// `session` has been judged against the Server answering since the
    /// loss: read afresh from it, or found missing. The record goes once
    /// nothing it cut off is left to judge.
    pub(crate) fn judged_since_loss(&mut self, session: &SessionReference) {
        let Some(loss) = self.own_loss.as_mut() else {
            return;
        };
        loss.unjudged.remove(session);
        if loss.answered_as_another && loss.unjudged.is_empty() {
            self.own_loss = None;
        }
    }
}
