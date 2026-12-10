//! Reports: the accounts Shaman gives an Agent unasked, as that Agent's own
//! input — at the head of a Turn's input beside a Prompt, alone to wake a
//! Continuation, or as a steer of a Turn still working — through the start
//! and steer every Provider already takes (ADR 0035). There are three: the
//! Subagent Report a delegating Agent is given when a brokered Subagent's Turn
//! settles — and a Sidekick besides when a Questionnaire is asked anywhere
//! beneath a brokered Subagent it delegated to (see
//! [`SubagentQuestionnaire`]) — the Sidekick Report a Sidekick is given of a
//! Session it set to work (see [`SidekickReport`]), and the note of a Move an
//! Agent is given at the head of its first Turn after its Session Moved (see
//! [`MoveNote`]); and beside them what a Session started from issues tells
//! its Agent of them, at the head of its first Turn alone (see
//! [`IssueContext`]).
//!
//! The Session store builds a Report where what it tells of happens; it is
//! rendered here, once, into the words every harness sends, so an Agent reads
//! the same Report whichever Provider it runs on. A Report stands nowhere in
//! any Transcript: what it tells of is recorded where it happened.

use std::fmt;

use crate::protocol::{
    ExecutionDirectory, PULL_REQUEST_CONTEXT_BODY_BYTES, PullRequestChecksState,
    PullRequestMergeability, PullRequestReviewDecision, PullRequestState, QuestionnaireId,
    SessionId, SessionPullRequestLink,
};

mod issues;
mod quoted;
mod sidekick;

pub use issues::{IssueAccount, IssueContext, IssueReading};
pub use sidekick::{
    FinalMessage, SettledMessage, SidekickIntervention, SidekickOriginLoss, SidekickOriginLost,
    SidekickReport, SidekickReportOccasion, SidekickReportSubject, SidekickTurnOutcome,
};

/// One account Shaman gives an Agent as its own input, whichever it is: every
/// harness carries the one as it carries the other, in the words each
/// renders itself as.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Report {
    /// Of a brokered Subagent's settled stretch of work, to the Agent that
    /// delegated it.
    Subagent(SubagentReport),
    /// That nothing more is owed of a brokered Subagent's delegated work,
    /// to the Agent that delegated it.
    SubagentWorkEnded(SubagentWorkEnded),
    /// Of a Questionnaire asked beneath a brokered Subagent a Sidekick
    /// delegated to, to that Sidekick.
    SubagentQuestionnaire(SubagentQuestionnaire),
    /// Of a Session a Sidekick set to work, to that Sidekick.
    Sidekick(SidekickReport),
    /// Of the Session's own Move, to its Agent, ahead of everything else its
    /// first Turn after the Move carries.
    Move(MoveNote),
    /// Of the issues a Session was started from, to its Agent, at the head
    /// of its first Turn alone (ADR-0110).
    IssueContext(IssueContext),
    /// Of the pull request a Session was begun to work on, to its Agent, at
    /// the head of its first Turn.
    PullRequest(PullRequestContext),
}

impl From<PullRequestContext> for Report {
    fn from(context: PullRequestContext) -> Self {
        Self::PullRequest(context)
    }
}

impl From<SubagentReport> for Report {
    fn from(report: SubagentReport) -> Self {
        Self::Subagent(report)
    }
}

impl From<SubagentWorkEnded> for Report {
    fn from(report: SubagentWorkEnded) -> Self {
        Self::SubagentWorkEnded(report)
    }
}

impl From<SubagentQuestionnaire> for Report {
    fn from(report: SubagentQuestionnaire) -> Self {
        Self::SubagentQuestionnaire(report)
    }
}

impl From<SidekickReport> for Report {
    fn from(report: SidekickReport) -> Self {
        Self::Sidekick(report)
    }
}

impl From<MoveNote> for Report {
    fn from(note: MoveNote) -> Self {
        Self::Move(note)
    }
}

impl From<IssueContext> for Report {
    fn from(context: IssueContext) -> Self {
        Self::IssueContext(context)
    }
}

impl fmt::Display for Report {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Subagent(report) => report.fmt(formatter),
            Self::SubagentWorkEnded(report) => report.fmt(formatter),
            Self::SubagentQuestionnaire(report) => report.fmt(formatter),
            Self::Sidekick(report) => report.fmt(formatter),
            Self::Move(note) => note.fmt(formatter),
            Self::IssueContext(context) => context.fmt(formatter),
            Self::PullRequest(context) => context.fmt(formatter),
        }
    }
}

/// The Report an Agent is given of its Session's own Move (ADR 0059): that its
/// Execution Directory changed from where it last worked to where the Session
/// stands now, however many Moves came between, and that its Subagents did not
/// follow, since a Move leaves them working where they were.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MoveNote {
    pub from: ExecutionDirectory,
    pub to: ExecutionDirectory,
    /// Whether the note is the whole input of a Continuation Shaman began for
    /// it: the Move was asked for from the Session itself, by its Agent, which
    /// ended its Turn for it to apply, or by a native Subagent whose call its
    /// Provider gives no name to. So the Agent is told to carry on, in words
    /// true of either, rather than left to wonder what woke it.
    pub continues: bool,
}

/// The one text the note is delivered as, whichever harness carries it.
impl fmt::Display for MoveNote {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let from = self.from.path.display();
        let to = self.to.path.display();
        write!(
            formatter,
            "Note from Shaman: this Session Moved, and its Execution Directory changed from {from} to \
             {to}. Work in {to} from now on, not in {from}. Subagents spawned before the Move still \
             work where they were, so for work here spawn new ones, or Move those with \
             move_session, rather than continuing them there."
        )?;
        if self.continues {
            formatter.write_str(
                " This Move was asked for with move_session from within this Session, and Shaman \
                 began this Turn itself so that the work in hand carries on here.",
            )?;
        }
        Ok(())
    }
}

/// What an Agent is told, at the head of its Session's first Turn, of the
/// pull request the Session was begun to work on, checked out: which it is,
/// where it stands, and what its author wrote of it, cut short at
/// [`PULL_REQUEST_CONTEXT_BODY_BYTES`]. It stands in no Transcript: the
/// Message its Prompt becomes is the user's words alone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullRequestContext {
    pub number: u64,
    /// `owner/name`.
    pub repository: String,
    pub title: String,
    pub url: Option<String>,
    pub base_branch: String,
    pub head_branch: String,
    pub state: PullRequestState,
    pub is_draft: bool,
    pub checks_state: PullRequestChecksState,
    pub review_decision: PullRequestReviewDecision,
    pub mergeability: PullRequestMergeability,
    pub body: String,
}

impl PullRequestContext {
    /// The context a link carries of its pull request, with `body`, cut
    /// short; none for a link nothing was read of.
    pub fn of_link(link: &SessionPullRequestLink, body: &str) -> Option<Self> {
        let snapshot = link.snapshot.as_ref()?;
        Some(Self {
            number: link.pull_request.number,
            repository: link.pull_request.repository.clone(),
            title: snapshot.title.clone(),
            url: link.url.clone(),
            base_branch: snapshot.base_branch.clone(),
            head_branch: snapshot.head_branch.clone(),
            state: snapshot.state,
            is_draft: snapshot.is_draft,
            checks_state: snapshot.checks_state,
            review_decision: snapshot.review_decision,
            mergeability: snapshot.mergeability,
            body: bounded_body(body),
        })
    }
}

/// `body` cut to at most [`PULL_REQUEST_CONTEXT_BODY_BYTES`], at a character
/// boundary, and saying so where it was cut.
fn bounded_body(body: &str) -> String {
    let body = body.trim();
    if body.len() <= PULL_REQUEST_CONTEXT_BODY_BYTES {
        return body.to_owned();
    }
    const CUT: &str = "\n[…cut short]";
    let mut end = PULL_REQUEST_CONTEXT_BODY_BYTES - CUT.len();
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{CUT}", &body[..end])
}

/// The words a kind is spelled in, as the wire spells it.
fn spelled<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(|word| word.replace('_', " ")))
        .unwrap_or_else(|| "unknown".to_owned())
}

impl fmt::Display for PullRequestContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            formatter,
            "Note from Shaman: this Session was begun to work on pull request #{} of {}, checked \
             out here.",
            self.number, self.repository
        )?;
        writeln!(formatter, "Title: {}", self.title)?;
        if let Some(url) = &self.url {
            writeln!(formatter, "URL: {url}")?;
        }
        writeln!(
            formatter,
            "Branches: {} ← {}",
            self.base_branch, self.head_branch
        )?;
        let draft = if self.is_draft { ", draft" } else { "" };
        writeln!(formatter, "State: {}{draft}", spelled(&self.state))?;
        writeln!(
            formatter,
            "Checks: {}; review: {}; mergeability: {}",
            spelled(&self.checks_state),
            spelled(&self.review_decision),
            spelled(&self.mergeability)
        )?;
        if self.body.is_empty() {
            formatter.write_str("Description: (none)")
        } else {
            write!(formatter, "Description:\n{}", self.body)
        }
    }
}

/// How the stretch of work a Subagent Report tells of settled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubagentReportOutcome {
    /// The Subagent finished the work it was delegated.
    Completed,
    /// Its Turn failed: its Provider said so, its Provider was lost under it,
    /// or Shaman stopped before it finished (ADR 0029).
    Failed,
    /// It was stopped on its own — by the user, or by an Agent's
    /// `stop_subagent` — since the Agent that delegated it planned on the
    /// result. One stopped by an interrupt of a Session above it reports
    /// nothing, the Agent that would hear of it having been interrupted too.
    Stopped,
}

/// The account of one brokered Subagent's settled stretch of work, as the
/// Agent that delegated it receives it: which Subagent, how it settled, how
/// long it worked, and a bounded excerpt of the final Message it wrote there —
/// the rest readable through the Broker's `read_subagent`. The stretch is the
/// Turn a Delegation began, or a Continuation of the work one set going, and
/// the Report says besides what of that work it left running, of which
/// another Report follows (CONTEXT.md: Subagent Report).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentReport {
    /// The Subagent's own Session, which is the id every Broker Tool takes.
    pub subagent: SessionId,
    /// The name its row carries, as its spawn gave it.
    pub name: String,
    pub outcome: SubagentReportOutcome,
    /// How long the stretch worked, as its settled row says; `None` where
    /// Shaman never learned when it ended (ADR 0029).
    pub duration_ms: Option<u64>,
    /// What the stretch failed with, where it failed and the Subagent's
    /// Transcript says why: the text of the error row that settled it, cut
    /// like the excerpt. `None` for any other outcome, and for a failure
    /// nothing explained.
    pub error: Option<String>,
    /// The start of the final Message the Subagent wrote in the stretch, at
    /// most [`Self::EXCERPT_CHARS`] characters of it; `None` when it wrote
    /// none.
    pub excerpt: Option<String>,
    /// Whether the excerpt stops short of the whole Message.
    pub truncated: bool,
    /// Which stretch of the work the delegating Agent set going it was.
    pub stretch: SubagentStretch,
    /// What of that work the stretch left running.
    pub left_running: LeftRunning,
    /// How many Delegations the delegating Agent queued behind the
    /// Subagent's work were dropped before they began (ADR 0035): the
    /// stretch failed or was stopped with them still waiting, or — for a
    /// [`SubagentStretch::Unbegun`] Report standing alone — they were
    /// dropped where no Report of a stretch of the Agent's own could tell it. A Delegation never begun reached no one, so the Agent that
    /// queued it is told it was dropped, and may send it again.
    pub dropped_queued_delegations: usize,
    /// The Remote the Subagent lives on, by the name the delegating Agent's
    /// Server knows it by; `None` for one of that Server's own (ADR-0095).
    pub origin: Option<String>,
}

/// Which stretch of the work a Delegation set going a Subagent Report tells
/// of.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SubagentStretch {
    /// The Turn the Delegation began: a spawn's, or a resume's.
    #[default]
    Delegated,
    /// A Continuation of the work it set going, which something that work
    /// left running woke the Subagent into.
    Continuation,
    /// Delegations the delegating Agent queued behind the Subagent's work
    /// that never began a stretch of their own, and were dropped: their turn
    /// came once that work had settled and been reported, and none could
    /// begin; or a stop or failure that dropped them told the Agent in no
    /// Report of a stretch of its own. Its Report stands alone, so the Agent
    /// waiting on them is never left waiting.
    Unbegun,
}

/// What of the work a Delegation set going a settled stretch left running,
/// each piece of which may wake its Subagent into a Continuation that
/// another Report tells of.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LeftRunning {
    /// What each Watch of that work, live still, is doing, in its
    /// Provider's own words, earliest first.
    pub watches: Vec<String>,
    /// The names of the Subagents the Subagent delegated to that are still
    /// working.
    pub subagents: Vec<String>,
    /// Whether the stretch asked for a Move of the Subagent's own Session,
    /// which wakes it into a Continuation once it applies.
    pub moving: bool,
    /// How many Delegations the delegating Agent queued behind the stretch
    /// wait to begin, each a stretch of its own, the first as this one
    /// settles (ADR 0035).
    pub queued_delegations: usize,
}

impl LeftRunning {
    /// Whether nothing of the work runs on, nor waits to begin.
    pub fn is_empty(&self) -> bool {
        self.watches.is_empty()
            && self.subagents.is_empty()
            && !self.moving
            && self.queued_delegations == 0
    }
}

impl SubagentReport {
    /// The most characters of the final Message a Report carries. Enough for
    /// the answer most delegated work ends with, while a Subagent that writes
    /// a report of its own cannot flood the context of the Agent it reports
    /// to: the whole Message stays one `read_subagent` away.
    pub const EXCERPT_CHARS: usize = 4_000;

    /// The Report of a stretch that settled with `outcome` after
    /// `duration_ms`, excerpting `final_message` — the last Message the
    /// Subagent wrote there — to [`Self::EXCERPT_CHARS`], cut on a character
    /// boundary, and carrying `error` — what a failed stretch failed with —
    /// cut the same way.
    pub fn new(
        subagent: SessionId,
        name: impl Into<String>,
        outcome: SubagentReportOutcome,
        duration_ms: Option<u64>,
        final_message: Option<&str>,
        error: Option<&str>,
    ) -> Self {
        let (excerpt, truncated) =
            match final_message.map(|message| bounded(message, Self::EXCERPT_CHARS)) {
                None => (None, false),
                Some((excerpt, truncated)) => (Some(excerpt.to_owned()), truncated),
            };
        let error = error.map(|error| bounded(error, Self::EXCERPT_CHARS).0.to_owned());
        Self {
            subagent,
            name: name.into(),
            outcome,
            duration_ms,
            error,
            excerpt,
            truncated,
            stretch: SubagentStretch::Delegated,
            left_running: LeftRunning::default(),
            dropped_queued_delegations: 0,
            origin: None,
        }
    }

    /// This Report, of a Subagent living on the Remote `origin`.
    #[must_use]
    pub fn on_remote(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    /// The Report standing alone for `dropped` Delegations the delegating
    /// Agent queued behind the brokered Subagent `subagent`'s work that could
    /// not begin when their turn came, after that work had settled and been
    /// reported, failing with `error`: so the Agent waiting on them hears
    /// they never will (ADR 0035).
    pub fn queued_delegations_dropped(
        subagent: SessionId,
        name: impl Into<String>,
        dropped: usize,
        error: &str,
    ) -> Self {
        let mut report = Self::new(
            subagent,
            name,
            SubagentReportOutcome::Failed,
            None,
            None,
            Some(error),
        );
        report.stretch = SubagentStretch::Unbegun;
        report.dropped_queued_delegations = dropped;
        report
    }

    /// This Report, saying besides that `dropped` Delegations the delegating
    /// Agent queued behind the stretch were dropped before they began.
    #[must_use]
    pub fn dropping_queued(mut self, dropped: usize) -> Self {
        self.dropped_queued_delegations = dropped;
        self
    }

    /// This Report of `stretch`, saying besides what of the work it
    /// `left_running`.
    #[must_use]
    pub fn left_working(mut self, stretch: SubagentStretch, left_running: LeftRunning) -> Self {
        self.stretch = stretch;
        self.left_running = left_running;
        self
    }

    /// Whether this Report says another follows: anything of the work it
    /// tells of runs on.
    pub fn promises_another(&self) -> bool {
        !self.left_running.is_empty()
    }
}

/// The one text a Report is delivered as, whichever harness carries it: what
/// it is and from whom, the Subagent by name and by the id the Broker's Tools
/// take — to read the rest of what it wrote, and to send it more — how its
/// stretch settled and after how long, what it failed with where it failed
/// and the Transcript says why, and its final Message as far as the excerpt
/// reaches, saying where the rest is when it was cut.
impl fmt::Display for SubagentReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let settled = match self.outcome {
            SubagentReportOutcome::Completed => "completed",
            SubagentReportOutcome::Failed => "failed",
            SubagentReportOutcome::Stopped => "was stopped",
        };
        write!(
            formatter,
            "Subagent report from Shaman: the subagent \"{}\" you delegated to through the broker{} ",
            one_line(&self.name),
            on_the_remote(self.origin.as_deref()),
        )?;
        match self.stretch {
            SubagentStretch::Continuation => write!(
                formatter,
                "has settled a continuation of the work you delegated to it, which {settled}"
            )?,
            SubagentStretch::Unbegun => {
                formatter.write_str("could not begin the work you queued for it")?;
            }
            SubagentStretch::Delegated => formatter.write_str(settled)?,
        }
        if let Some(duration_ms) = self.duration_ms {
            write!(formatter, " after {}", duration(duration_ms))?;
        }
        write!(
            formatter,
            ". Its session_id is {}, which read_subagent and send_to_subagent take.",
            self.subagent
        )?;
        if self.promises_another() {
            formatter.write_str("\n\nIts work is not yet done.")?;
            let LeftRunning {
                watches,
                subagents,
                moving,
                queued_delegations,
            } = &self.left_running;
            if !watches.is_empty() {
                formatter.write_str(" It left watches running, which may wake it:")?;
                quoted(formatter, watches)?;
                formatter.write_str(".")?;
            }
            if !subagents.is_empty() {
                formatter.write_str(" Subagents it delegated to are still working:")?;
                quoted(formatter, subagents)?;
                formatter.write_str(".")?;
            }
            if !watches.is_empty() || !subagents.is_empty() {
                formatter.write_str(
                    " Another report follows when a continuation they wake it into settles",
                )?;
                if !watches.is_empty() {
                    formatter.write_str(", or when its watches end waking no one")?;
                }
                formatter.write_str(".")?;
            }
            if *moving {
                formatter.write_str(
                    " It asked to move its session, and Shaman wakes it there once the move \
                     applies. Another report follows when that continuation settles.",
                )?;
            }
            match queued_delegations {
                0 => {}
                1 => formatter.write_str(
                    " A message you queued for it with send_to_subagent waits, and begins a new \
                     stretch of its work now.",
                )?,
                queued => write!(
                    formatter,
                    " {queued} messages you queued for it with send_to_subagent wait, the first of \
                     which begins a new stretch of its work now."
                )?,
            }
            if *queued_delegations > 0 {
                formatter.write_str(" Another report follows when that stretch settles.")?;
            }
        } else if self.stretch == SubagentStretch::Continuation {
            formatter.write_str(
                "\n\nNothing of that work is still running, so no further report of it follows.",
            )?;
        }
        if let Some(error) = &self.error {
            write!(formatter, "\n\nIt failed with: {error}")?;
        }
        match self.dropped_queued_delegations {
            0 => {}
            1 => formatter.write_str(
                "\n\nA message you queued for it with send_to_subagent was dropped before it \
                 began, so it never reached it; call send_to_subagent again if it is still wanted.",
            )?,
            dropped => write!(
                formatter,
                "\n\n{dropped} messages you queued for it with send_to_subagent were dropped \
                 before they began, so they never reached it; call send_to_subagent again for any \
                 still wanted."
            )?,
        }
        // Delegations that never began wrote nothing to excerpt.
        if self.stretch == SubagentStretch::Unbegun {
            return Ok(());
        }
        match &self.excerpt {
            None => formatter.write_str("\n\nIt wrote no final message."),
            Some(excerpt) => {
                write!(formatter, "\n\nIts final message:\n\n{excerpt}")?;
                if self.truncated {
                    write!(
                        formatter,
                        "\n\n[Cut at {} characters: read_subagent gives the whole message.]",
                        Self::EXCERPT_CHARS
                    )?;
                }
                Ok(())
            }
        }
    }
}

/// The account a delegating Agent is given that nothing more is owed of the
/// work its Delegation set going in a brokered Subagent: what it left running
/// ended with no Continuation of that work to come of it (CONTEXT.md:
/// Subagent Report).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentWorkEnded {
    /// The Subagent's own Session, which is the id every Broker Tool takes.
    pub subagent: SessionId,
    /// The name its row carries, as its spawn gave it.
    pub name: String,
    /// How the last of it ended.
    pub ending: WorkEnding,
    /// The Remote the Subagent lives on, by the name the delegating Agent's
    /// Server knows it by; `None` for one of that Server's own (ADR-0095).
    pub origin: Option<String>,
}

/// What of the work an Agent set going ended, and how, leaving nothing more
/// owed of it: the one account a Subagent Report and a Sidekick Report each
/// put in their own words.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WorkEnding {
    /// The last of the Watches it left running ended waking no one: stopped,
    /// or lost with its Provider process.
    WatchesWokeNoOne,
    /// The last of them settled within a Turn someone else began, which
    /// takes what it had to say and is that one's to be told of.
    WatchesSettledWithinAnotherTurn,
    /// The Subagents it set working settled, but no Provider process is
    /// running to wake its Agent, so what they had to say waits for the head
    /// of its next Turn.
    SubagentsWakeNoOne,
    /// The Subagents it set working settled, and what they had to say went
    /// into a Turn someone else began.
    SubagentsReportedWithinAnotherTurn,
    /// The Move of its own Session its Agent asked for will not wake it
    /// after all: replaced, cancelled or failed, or its wake could not
    /// begin.
    MoveWakesNoOne,
    /// The note of that Move was taken up within a Turn someone else began.
    MoveTakenWithinAnotherTurn,
}

impl WorkEnding {
    /// Whether what ended went on within a Turn someone else began, which
    /// takes what it had to say.
    pub fn is_within_another_turn(self) -> bool {
        matches!(
            self,
            Self::WatchesSettledWithinAnotherTurn
                | Self::SubagentsReportedWithinAnotherTurn
                | Self::MoveTakenWithinAnotherTurn
        )
    }
}

/// The one text it is delivered as, whichever harness carries it.
impl fmt::Display for SubagentWorkEnded {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let within = "within work another agent delegated to it, which is reported to that agent";
        let (before, after) = match self.ending {
            WorkEnding::WatchesWokeNoOne => (
                "the watches the subagent",
                "left running ended without waking it".to_owned(),
            ),
            WorkEnding::WatchesSettledWithinAnotherTurn => (
                "the watches the subagent",
                format!("left running settled {within}"),
            ),
            WorkEnding::SubagentsWakeNoOne => (
                "the subagents that the subagent",
                "delegated to have settled, but it has no provider process running to wake, so \
                 their reports wait for its next turn"
                    .to_owned(),
            ),
            WorkEnding::SubagentsReportedWithinAnotherTurn => (
                "the subagents that the subagent",
                format!("delegated to reported {within}"),
            ),
            WorkEnding::MoveWakesNoOne => (
                "the move of its session that the subagent",
                "asked for will not wake it after all".to_owned(),
            ),
            WorkEnding::MoveTakenWithinAnotherTurn => (
                "the move of its session that the subagent",
                format!("asked for was taken up {within}"),
            ),
        };
        write!(
            formatter,
            "Subagent report from Shaman: {before} \"{}\" you delegated to through the broker{} \
             {after}, so nothing more is owed of the work you delegated and no further report of \
             it follows. Its session_id is {}, which read_subagent and send_to_subagent take.",
            one_line(&self.name),
            on_the_remote(self.origin.as_deref()),
            self.subagent
        )
    }
}

/// The account a Sidekick is given of a Questionnaire asked anywhere in the
/// tree beneath a brokered Subagent it delegated to: which of its Subagents
/// the asking stands beneath, which Session asks, and the Tools that read and
/// answer it there. Only a Sidekick is given one — an Answer is input a
/// Sidekick may give for the user — and never of an Approval, which is the
/// user's alone to decide (CONTEXT.md: Subagent Report).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentQuestionnaire {
    /// The Sidekick's own brokered Subagent the asking Session stands in or
    /// beneath, by its own Session.
    pub subagent: SessionId,
    /// The name that Subagent's row carries, as its spawn gave it.
    pub name: String,
    /// The Session the Questionnaire waits in: the Subagent's own, or one
    /// working beneath it.
    pub asking: SessionId,
    pub questionnaire_id: QuestionnaireId,
    /// The Remote the asking Session lives on, by the name the Sidekick's
    /// Server knows it by, which the Tools that reach it take as `origin`;
    /// `None` for one of the Sidekick's own Server.
    pub origin: Option<String>,
    /// The Remote the Sidekick's own Subagent lives on, as `origin` names
    /// one; `None` for one of the Sidekick's own Server, beneath which the
    /// asking Session may still live on a Remote.
    pub subagent_origin: Option<String>,
}

/// The one text it is delivered as, whichever harness carries it.
impl fmt::Display for SubagentQuestionnaire {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = one_line(&self.name);
        let remote = on_the_remote(self.subagent_origin.as_deref());
        formatter.write_str("Subagent report from Shaman: ")?;
        if self.asking == self.subagent {
            write!(
                formatter,
                "the subagent \"{name}\" you delegated to through the broker{remote} asks"
            )?;
        } else {
            // Where the asking Session lives is named apart where it is not
            // where the Subagent it works beneath lives.
            let asking_remote = if self.origin == self.subagent_origin {
                String::new()
            } else {
                on_the_remote(self.origin.as_deref())
            };
            write!(
                formatter,
                "a subagent working beneath the subagent \"{name}\" you delegated to through the \
                 broker{remote}, in the session {}{asking_remote}, asks",
                self.asking
            )?;
        }
        let origin = self
            .origin
            .as_deref()
            .map(|origin| format!(", \"origin\": \"{}\"", one_line(origin)))
            .unwrap_or_default();
        let asking = self.asking;
        write!(
            formatter,
            " a questionnaire, which waits on an answer. The subagent you delegated to has \
             session_id {}. Read the questionnaire with read_session, \"session_id\": \
             \"{asking}\"{origin}, and answer it with answer_questionnaire, \"session_id\": \
             \"{asking}\"{origin} and \"questionnaire_id\": \"{}\".",
            self.subagent, self.questionnaire_id
        )
    }
}

/// Where a Report names the Remote a Subagent lives on: ` on the remote
/// "<name>"`, or nothing for one of the Agent's own Server.
fn on_the_remote(origin: Option<&str>) -> String {
    origin
        .map(|origin| format!(" on the remote \"{}\"", one_line(origin)))
        .unwrap_or_default()
}

/// Writes each of `items`, each held to one line and quoted, after a space
/// and between semicolons.
fn quoted(formatter: &mut fmt::Formatter<'_>, items: &[String]) -> fmt::Result {
    for (index, item) in items.iter().enumerate() {
        let separator = if index == 0 { " " } else { "; " };
        write!(formatter, "{separator}\"{}\"", one_line(item))?;
    }
    Ok(())
}

/// The start of `text`, at most `chars` characters of it, cut on a character
/// boundary, and whether that stops short of the whole: how every Report
/// bounds what it quotes.
fn bounded(text: &str, chars: usize) -> (&str, bool) {
    match text.char_indices().nth(chars) {
        None => (text, false),
        Some((cut, _)) => (&text[..cut], true),
    }
}

/// A name held to one line, since the Report's first line names the Subagent
/// in quotes.
fn one_line(name: &str) -> &str {
    name.trim().lines().next().unwrap_or_default().trim()
}

/// `duration_ms` the way a reader says it: tenths of a second under a minute,
/// then minutes and seconds, then hours and minutes.
fn duration(duration_ms: u64) -> String {
    let seconds = duration_ms / 1_000;
    match seconds {
        0..60 => format!("{}.{}s", seconds, (duration_ms % 1_000) / 100),
        60..3_600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3_600, (seconds % 3_600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Questionnaire asked on a Remote names that Remote, and hands the
    /// Sidekick the `origin` each Tool reaching it there takes.
    #[test]
    fn a_questionnaire_beneath_a_remote_subagent_names_the_remote_and_its_origin() {
        let subagent = SessionId::new();
        let asking = SessionId::new();
        let questionnaire_id = QuestionnaireId::new();
        let report = SubagentQuestionnaire {
            subagent,
            name: "Researcher\nsecond line".to_owned(),
            asking,
            questionnaire_id,
            origin: Some("workstation".to_owned()),
            subagent_origin: Some("workstation".to_owned()),
        };
        assert_eq!(
            report.to_string(),
            format!(
                "Subagent report from Shaman: a subagent working beneath the subagent \
                 \"Researcher\" you delegated to through the broker on the remote \
                 \"workstation\", in the session {asking}, asks a questionnaire, which waits on \
                 an answer. The subagent you delegated to has session_id {subagent}. Read the \
                 questionnaire with read_session, \"session_id\": \"{asking}\", \"origin\": \
                 \"workstation\", and answer it with answer_questionnaire, \"session_id\": \
                 \"{asking}\", \"origin\": \"workstation\" and \"questionnaire_id\": \
                 \"{questionnaire_id}\"."
            )
        );
    }

    /// A Questionnaire asked on a Remote beneath a Subagent of the
    /// Sidekick's own Server names the Remote where the asking Session
    /// lives, and the Subagent as one of its own Server's.
    #[test]
    fn a_questionnaire_on_a_remote_beneath_a_local_subagent_names_the_remote_where_it_waits() {
        let subagent = SessionId::new();
        let asking = SessionId::new();
        let report = SubagentQuestionnaire {
            subagent,
            name: "Planner".to_owned(),
            asking,
            questionnaire_id: QuestionnaireId::new(),
            origin: Some("workstation".to_owned()),
            subagent_origin: None,
        };
        let text = report.to_string();
        assert!(
            text.contains(&format!(
                "a subagent working beneath the subagent \"Planner\" you delegated to through \
                 the broker, in the session {asking} on the remote \"workstation\", asks"
            )),
            "{text}"
        );
    }

    #[test]
    fn a_move_note_names_both_directories_and_the_subagents_left_where_they_were() {
        let root = std::env::temp_dir();
        let note = MoveNote {
            from: ExecutionDirectory {
                path: root.join("before"),
            },
            to: ExecutionDirectory {
                path: root.join("after"),
            },
            continues: false,
        };
        let text = note.to_string();

        let from = root.join("before").display().to_string();
        let to = root.join("after").display().to_string();
        assert!(
            text.contains(&format!("changed from {from} to {to}")),
            "{text}"
        );
        assert!(
            text.contains("Subagents spawned before the Move still work where they were"),
            "{text}"
        );
        assert!(
            text.ends_with(
                "so for work here spawn new ones, or Move those with move_session, rather than \
                 continuing them there."
            ),
            "the note says nothing more: {text}"
        );
        assert_eq!(
            Report::from(note.clone()).to_string(),
            text,
            "a Report carries the note in its own words"
        );
        let woken = MoveNote {
            continues: true,
            ..note
        }
        .to_string();
        assert_eq!(
            woken.strip_prefix(text.as_str()),
            Some(
                " This Move was asked for with move_session from within this Session, and Shaman \
                 began this Turn itself so that the work in hand carries on here."
            ),
            "one that woke the Agent tells it to carry on, after all the rest"
        );
    }

    fn report(outcome: SubagentReportOutcome, final_message: Option<&str>) -> SubagentReport {
        SubagentReport::new(
            SessionId::new(),
            "Researcher",
            outcome,
            Some(83_400),
            final_message,
            None,
        )
    }

    #[test]
    fn a_failed_report_says_what_the_stretch_failed_with_before_its_final_message() {
        let report = SubagentReport::new(
            SessionId::new(),
            "Researcher",
            SubagentReportOutcome::Failed,
            Some(453),
            None,
            Some("Provider execution failed: Copilot Model selection failed: RPC error -32603."),
        );
        assert_eq!(
            report.to_string(),
            format!(
                "Subagent report from Shaman: the subagent \"Researcher\" you delegated to through \
                 the broker failed after 0.4s. Its session_id is {}, which read_subagent and \
                 send_to_subagent take.\n\nIt failed with: Provider execution failed: Copilot \
                 Model selection failed: RPC error -32603.\n\nIt wrote no final message.",
                report.subagent
            ),
            "the delegating Agent learns why, not only that, its Subagent failed"
        );
    }

    #[test]
    fn a_long_error_is_cut_like_the_excerpt() {
        let error = "x".repeat(SubagentReport::EXCERPT_CHARS + 1);
        let report = SubagentReport::new(
            SessionId::new(),
            "Researcher",
            SubagentReportOutcome::Failed,
            None,
            None,
            Some(&error),
        );
        assert_eq!(
            report.error.as_deref().map(str::len),
            Some(SubagentReport::EXCERPT_CHARS)
        );
    }

    #[test]
    fn a_final_message_within_the_bound_is_excerpted_whole() {
        let report = report(SubagentReportOutcome::Completed, Some("Three seams."));
        assert_eq!(report.excerpt.as_deref(), Some("Three seams."));
        assert!(!report.truncated);
    }

    #[test]
    fn a_long_final_message_is_cut_on_a_character_boundary_and_marked_cut() {
        let message = "é".repeat(SubagentReport::EXCERPT_CHARS + 10);
        let report = report(SubagentReportOutcome::Completed, Some(&message));
        let excerpt = report.excerpt.as_deref().expect("an excerpt");
        assert_eq!(excerpt.chars().count(), SubagentReport::EXCERPT_CHARS);
        assert!(message.starts_with(excerpt));
        assert!(report.truncated);
        assert!(
            report
                .to_string()
                .ends_with("[Cut at 4000 characters: read_subagent gives the whole message.]"),
            "the Agent is told where the rest is"
        );
    }

    #[test]
    fn a_message_exactly_at_the_bound_is_not_cut() {
        let message = "a".repeat(SubagentReport::EXCERPT_CHARS);
        let report = report(SubagentReportOutcome::Completed, Some(&message));
        assert_eq!(report.excerpt.as_deref(), Some(message.as_str()));
        assert!(!report.truncated);
    }

    #[test]
    fn a_report_names_the_subagent_its_id_how_it_settled_and_its_final_message() {
        let report = report(SubagentReportOutcome::Completed, Some("Three seams."));
        assert_eq!(
            report.to_string(),
            format!(
                "Subagent report from Shaman: the subagent \"Researcher\" you delegated to through \
                 the broker completed after 1m 23s. Its session_id is {}, which read_subagent and \
                 send_to_subagent take.\n\nIts final message:\n\nThree seams.",
                report.subagent
            )
        );
    }

    #[test]
    fn a_report_says_a_failure_or_a_stop_and_when_nothing_was_written_or_timed() {
        let mut failed = report(SubagentReportOutcome::Failed, None);
        failed.duration_ms = None;
        assert_eq!(
            failed.to_string(),
            format!(
                "Subagent report from Shaman: the subagent \"Researcher\" you delegated to through \
                 the broker failed. Its session_id is {}, which read_subagent and send_to_subagent \
                 take.\n\nIt wrote no final message.",
                failed.subagent
            )
        );
        let stopped = report(SubagentReportOutcome::Stopped, Some("Halfway."));
        assert!(
            stopped
                .to_string()
                .contains("through the broker was stopped after 1m 23s.")
        );
    }

    #[test]
    fn a_report_of_a_stretch_that_left_work_running_names_it_and_says_another_follows() {
        let report = report(SubagentReportOutcome::Completed, Some("Build started.")).left_working(
            SubagentStretch::Delegated,
            LeftRunning {
                watches: vec!["cargo build".to_owned(), "npm test".to_owned()],
                subagents: vec!["Reviewer".to_owned()],
                moving: false,
                queued_delegations: 0,
            },
        );
        assert!(report.promises_another());
        assert_eq!(
            report.to_string(),
            format!(
                "Subagent report from Shaman: the subagent \"Researcher\" you delegated to through \
                 the broker completed after 1m 23s. Its session_id is {}, which read_subagent and \
                 send_to_subagent take.\n\nIts work is not yet done. It left watches running, \
                 which may wake it: \"cargo build\"; \"npm test\". Subagents it delegated to are \
                 still working: \"Reviewer\". Another report follows when a continuation they \
                 wake it into settles, or when its watches end waking no one.\n\nIts final \
                 message:\n\nBuild started.",
                report.subagent
            )
        );
        let delegating = report_with_subagents_only();
        assert!(
            delegating.to_string().contains(
                "Its work is not yet done. Subagents it delegated to are still working: \
                 \"Reviewer\". Another report follows when a continuation they wake it into \
                 settles.\n\n"
            ),
            "{delegating}"
        );
    }

    fn report_with_subagents_only() -> SubagentReport {
        report(SubagentReportOutcome::Completed, Some("Delegated.")).left_working(
            SubagentStretch::Delegated,
            LeftRunning {
                subagents: vec!["Reviewer".to_owned()],
                ..LeftRunning::default()
            },
        )
    }

    #[test]
    fn a_continuations_report_says_it_is_one_and_whether_any_of_the_work_still_runs() {
        let done = report(SubagentReportOutcome::Completed, Some("The tests pass."))
            .left_working(SubagentStretch::Continuation, LeftRunning::default());
        assert!(!done.promises_another());
        assert_eq!(
            done.to_string(),
            format!(
                "Subagent report from Shaman: the subagent \"Researcher\" you delegated to through \
                 the broker has settled a continuation of the work you delegated to it, which \
                 completed after 1m 23s. Its session_id is {}, which read_subagent and \
                 send_to_subagent take.\n\nNothing of that work is still running, so no further \
                 report of it follows.\n\nIts final message:\n\nThe tests pass.",
                done.subagent
            )
        );
        let watching = report(SubagentReportOutcome::Completed, None).left_working(
            SubagentStretch::Continuation,
            LeftRunning {
                watches: vec!["tail -f deploy.log".to_owned()],
                ..LeftRunning::default()
            },
        );
        assert!(watching.promises_another());
        let text = watching.to_string();
        assert!(
            text.contains("has settled a continuation of the work you delegated to it")
                && text.contains(
                    "It left watches running, which may wake it: \"tail -f deploy.log\"."
                )
                && !text.contains("Nothing of that work"),
            "{text}"
        );
    }

    #[test]
    fn a_report_of_a_stretch_that_asked_to_move_says_another_follows() {
        let report = report(
            SubagentReportOutcome::Completed,
            Some("Moving to the worktree."),
        )
        .left_working(
            SubagentStretch::Delegated,
            LeftRunning {
                moving: true,
                ..LeftRunning::default()
            },
        );
        assert!(report.promises_another());
        let text = report.to_string();
        assert!(
            text.contains(
                "It asked to move its session, and Shaman wakes it there once the move applies. \
                 Another report follows when that continuation settles."
            ),
            "{text}"
        );
    }

    #[test]
    fn a_report_with_delegations_queued_behind_it_says_the_next_begins_now_and_another_follows() {
        let one = report(SubagentReportOutcome::Completed, Some("Three seams.")).left_working(
            SubagentStretch::Delegated,
            LeftRunning {
                queued_delegations: 1,
                ..LeftRunning::default()
            },
        );
        assert!(
            one.promises_another(),
            "a queued Delegation is more of the work"
        );
        assert_eq!(
            one.to_string(),
            format!(
                "Subagent report from Shaman: the subagent \"Researcher\" you delegated to through \
                 the broker completed after 1m 23s. Its session_id is {}, which read_subagent and \
                 send_to_subagent take.\n\nIts work is not yet done. A message you queued for it \
                 with send_to_subagent waits, and begins a new stretch of its work now. Another \
                 report follows when that stretch settles.\n\nIts final message:\n\nThree seams.",
                one.subagent
            )
        );
        let three = report(SubagentReportOutcome::Completed, None).left_working(
            SubagentStretch::Delegated,
            LeftRunning {
                queued_delegations: 3,
                ..LeftRunning::default()
            },
        );
        assert!(
            three.to_string().contains(
                "3 messages you queued for it with send_to_subagent wait, the first of which \
                 begins a new stretch of its work now. Another report follows when that stretch \
                 settles."
            ),
            "{three}"
        );
    }

    #[test]
    fn a_report_says_how_many_queued_delegations_its_stretch_dropped_before_they_began() {
        let failed = SubagentReport::new(
            SessionId::new(),
            "Researcher",
            SubagentReportOutcome::Failed,
            Some(453),
            None,
            Some("Provider execution failed."),
        )
        .dropping_queued(2);
        assert!(!failed.promises_another(), "dropped work is owed no report");
        assert_eq!(
            failed.to_string(),
            format!(
                "Subagent report from Shaman: the subagent \"Researcher\" you delegated to through \
                 the broker failed after 0.4s. Its session_id is {}, which read_subagent and \
                 send_to_subagent take.\n\nIt failed with: Provider execution failed.\n\n2 \
                 messages you queued for it with send_to_subagent were dropped before they began, \
                 so they never reached it; call send_to_subagent again for any still \
                 wanted.\n\nIt wrote no final message.",
                failed.subagent
            )
        );
        let one = report(SubagentReportOutcome::Stopped, None).dropping_queued(1);
        assert!(
            one.to_string().contains(
                "A message you queued for it with send_to_subagent was dropped before it began, \
                 so it never reached it; call send_to_subagent again if it is still wanted."
            ),
            "{one}"
        );
    }

    #[test]
    fn queued_delegations_that_could_not_begin_are_reported_on_their_own_as_failed() {
        let subagent = SessionId::new();
        let report = SubagentReport::queued_delegations_dropped(
            subagent,
            "Researcher",
            2,
            "Provider `codex` is turned off in Shaman's Settings.",
        );
        assert_eq!(report.outcome, SubagentReportOutcome::Failed);
        assert_eq!(report.stretch, SubagentStretch::Unbegun);
        assert_eq!(report.dropped_queued_delegations, 2);
        assert!(!report.promises_another());
        assert_eq!(
            report.to_string(),
            format!(
                "Subagent report from Shaman: the subagent \"Researcher\" you delegated to through \
                 the broker could not begin the work you queued for it. Its session_id is \
                 {subagent}, which read_subagent and send_to_subagent take.\n\nIt failed with: \
                 Provider `codex` is turned off in Shaman's Settings.\n\n2 messages you queued for \
                 it with send_to_subagent were dropped before they began, so they never reached \
                 it; call send_to_subagent again for any still wanted."
            )
        );
    }

    #[test]
    fn a_report_of_a_subagent_on_a_remote_names_the_remote_it_works_on() {
        let subagent = SessionId::new();
        let settled = SubagentReport::new(
            subagent,
            "Researcher",
            SubagentReportOutcome::Completed,
            Some(1_500),
            Some("Mapped."),
            None,
        )
        .on_remote("studio")
        .to_string();
        assert!(
            settled.starts_with(
                "Subagent report from Shaman: the subagent \"Researcher\" you delegated to \
                 through the broker on the remote \"studio\" completed after 1.5s."
            ),
            "{settled}"
        );
        let ended = SubagentWorkEnded {
            subagent,
            name: "Researcher".to_owned(),
            ending: WorkEnding::WatchesWokeNoOne,
            origin: Some("studio".to_owned()),
        }
        .to_string();
        assert!(
            ended.contains("you delegated to through the broker on the remote \"studio\" left"),
            "{ended}"
        );
    }

    #[test]
    fn work_that_ended_says_how_and_that_nothing_more_is_owed() {
        let subagent = SessionId::new();
        let ended = |ending| {
            Report::from(SubagentWorkEnded {
                subagent,
                name: "Researcher".to_owned(),
                ending,
                origin: None,
            })
            .to_string()
        };
        let tail = format!(
            ", so nothing more is owed of the work you delegated and no further report of it \
             follows. Its session_id is {subagent}, which read_subagent and send_to_subagent take."
        );
        for (ending, says) in [
            (
                WorkEnding::WatchesWokeNoOne,
                "the watches the subagent \"Researcher\" you delegated to through the broker left \
                 running ended without waking it",
            ),
            (
                WorkEnding::WatchesSettledWithinAnotherTurn,
                "the watches the subagent \"Researcher\" you delegated to through the broker left \
                 running settled within work another agent delegated to it, which is reported to \
                 that agent",
            ),
            (
                WorkEnding::SubagentsWakeNoOne,
                "the subagents that the subagent \"Researcher\" you delegated to through the \
                 broker delegated to have settled, but it has no provider process running to \
                 wake, so their reports wait for its next turn",
            ),
            (
                WorkEnding::SubagentsReportedWithinAnotherTurn,
                "the subagents that the subagent \"Researcher\" you delegated to through the \
                 broker delegated to reported within work another agent delegated to it, which \
                 is reported to that agent",
            ),
            (
                WorkEnding::MoveWakesNoOne,
                "the move of its session that the subagent \"Researcher\" you delegated to \
                 through the broker asked for will not wake it after all",
            ),
            (
                WorkEnding::MoveTakenWithinAnotherTurn,
                "the move of its session that the subagent \"Researcher\" you delegated to \
                 through the broker asked for was taken up within work another agent delegated \
                 to it, which is reported to that agent",
            ),
        ] {
            assert_eq!(
                ended(ending),
                format!("Subagent report from Shaman: {says}{tail}"),
                "{ending:?}"
            );
        }
    }

    #[test]
    fn durations_read_as_a_person_says_them() {
        assert_eq!(duration(420), "0.4s");
        assert_eq!(duration(42_345), "42.3s");
        assert_eq!(duration(60_000), "1m 0s");
        assert_eq!(duration(3_723_000), "1h 2m");
    }
}
