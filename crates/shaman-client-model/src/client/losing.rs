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

/// This machine's own Server lost, and what the loss cut off. A loss that
/// comes while Sessions an earlier one cut off are still owed judgment folds
/// into it: they were read from a Server that has gone, whatever answers
/// next.
#[derive(Clone, Debug, Default)]
pub(crate) struct OwnServerLoss {
    /// Whether the Server is away: lost, and not answered since.
    away: bool,
    /// Whether a Server has answered, since the Sessions still to judge were
    /// read, as another instance than the one they were read from: an
    /// answer from the same instance, with none such, ends the record.
    replaced: bool,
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
        self.own_loss.as_ref().is_some_and(|loss| loss.away)
    }

    /// This machine's own Server went: a loss, unless one already stands
    /// unanswered, which this is. The Sessions it held for this Client are
    /// noted as cut off, beside any an earlier loss cut off that are still to
    /// be judged, and what this Client follows waiting there is judged as
    /// after a loss when next read.
    pub(crate) fn lose_own_server(&mut self) {
        if self.own_server_away() {
            return;
        }
        let mut cut_off = self.submissions.sessions_waited_on(&Outlook::Local);
        if let Some(open) = self
            .open
            .reference()
            .filter(|open| open.origin == Outlook::Local)
        {
            cut_off.insert(open.clone());
        }
        let loss = self.own_loss.get_or_insert_with(OwnServerLoss::default);
        loss.away = true;
        loss.unjudged.extend(cut_off);
        self.submissions.note_server_gone(&Outlook::Local);
        self.notifications_mut().note_own_server_lost();
    }

    /// Notes that this Client lost its own Server, with whatever was in
    /// flight there: a loss, unless one already stands unanswered, and the
    /// Worktree preparation in progress, whose answer will not come, asked
    /// again as a Server answers. A Server's streams say so as it is
    /// replaced; a desktop app's run that ends says so where none of them
    /// did. What this Client holds waiting there is judged as after a loss
    /// when next read, the Session open among them.
    pub fn note_own_server_lost(&mut self) {
        self.lose_own_server();
        self.submissions.interrupt_preparation(None);
    }

    /// Notes that the run this Client read its own Server through ended, as
    /// a desktop app's does: its Server lost, as
    /// [`Self::note_own_server_lost`] says, and the Session a claim asked for
    /// of it, whose answer that run can no longer take, asked again of the
    /// Server the next run reaches as it answers. A Client whose requests
    /// outlive its Server's loss is answered for that creation, a refusal
    /// among the answers, and notes no such thing.
    pub fn note_run_ended(&mut self) {
        self.note_own_server_lost();
        self.submissions.cut_off_creation();
        self.integrations.note_run_ended();
        self.issues.note_run_ended();
        self.pull_requests.note_run_ended();
        self.pull_request_work.note_run_ended();
    }

    /// A Server answers again, as another instance than the one that went
    /// where `replaced`: answers what the loss owes, the record kept while
    /// Sessions it cut off are still to be judged against a Server other
    /// than the one they were read from, this answer's or an earlier one's.
    /// Answers too whether the loss is over: whether nothing it cut off is
    /// owed judgment any longer.
    pub(crate) fn own_server_answered(&mut self, replaced: bool) -> (OwedOnAnswer, bool) {
        let Some(mut loss) = self.own_loss.take() else {
            return (OwedOnAnswer::default(), true);
        };
        let owed = OwedOnAnswer {
            missing: loss.missing.take(),
            reattach: loss.reattach.take(),
        };
        loss.away = false;
        loss.replaced |= replaced;
        let over = !loss.replaced || loss.unjudged.is_empty();
        if !over {
            self.own_loss = Some(loss);
        }
        (owed, over)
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
            .is_some_and(|loss| !loss.away && loss.replaced && loss.unjudged.contains(session))
    }

    /// `session` has been judged against the Server answering since the
    /// loss: read afresh from it, or found missing. The record goes once
    /// nothing it cut off is left to judge.
    pub(crate) fn judged_since_loss(&mut self, session: &SessionReference) {
        let Some(loss) = self.own_loss.as_mut() else {
            return;
        };
        loss.unjudged.remove(session);
        if !loss.away && loss.unjudged.is_empty() {
            self.own_loss = None;
        }
    }

    /// Re-keys any Session held across a loss in one atomic pass when Remotes
    /// are renamed.
    pub(crate) fn rename_own_loss_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        let Some(loss) = self.own_loss.as_mut() else {
            return;
        };
        renames.rekey_reference_set(&mut loss.unjudged);
        if let Some(missing) = &mut loss.missing {
            renames.apply_reference(missing);
        }
        if let Some(reattach) = &mut loss.reattach {
            renames.apply_reference(reattach);
        }
    }

    /// Drops any Session held across a loss belonging to a removed Remote.
    pub(crate) fn forget_own_loss_origin(&mut self, origin: &Outlook) {
        let Some(loss) = self.own_loss.as_mut() else {
            return;
        };
        loss.unjudged.retain(|session| session.origin != *origin);
        if loss
            .missing
            .as_ref()
            .is_some_and(|session| session.origin == *origin)
        {
            loss.missing = None;
        }
        if loss
            .reattach
            .as_ref()
            .is_some_and(|session| session.origin == *origin)
        {
            loss.reattach = None;
        }
        if !loss.away && loss.unjudged.is_empty() {
            self.own_loss = None;
        }
    }
}
