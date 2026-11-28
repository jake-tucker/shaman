//! The cases ticket #810 ran against a real Server to see whether a queued
//! Prompt promoted to steer ("Steer now") reaches its Agent — "the probe"
//! below — as assertions any Provider's suite runs against its own scripted
//! Agent. A Session's first Turn is held working, a reader walks a few steps
//! of queueing, promoting, steering and interrupting, and the Agent's log of
//! what it was sent says what reached it. The probe found a promotion asked
//! the Provider for nothing and the Prompt read delivered all the same; here
//! a promoted Prompt is given to the Agent at once, as a Prompt admitted to
//! steer is, and stands in the Turn it steered.
//!
//! The Host, the held Turn and the Agent's log are
//! [`crate::support::queued_at_stop`]'s. A suite scripts its Agent, through
//! [`marked`], to hold open the Turn of a Prompt carrying [`HOLD`], to take
//! every steer it is sent and keep its Turn working, to complete the Turn a
//! steer carrying [`RELEASE`] reaches — the reader's way here to let the held
//! Turn end — to complete every other Turn at once, and to end the Turn it is
//! asked to interrupt. The probe's eighth case, a steer its Provider refused,
//! was not its question and is not run here.

use std::{path::Path, time::Duration};

use shaman::protocol::{
    Prompt, PromptDelivery, PromptId, PromptStatus, RuntimeDescriptor, SessionId, SessionSnapshot,
    SessionStatus, TurnStatus,
};
use tokio::time::timeout;

use crate::support::{
    PROGRESS_DEADLINE,
    queued_at_stop::{
        HOLD, Host, Stop, admit, prompt, read, read_until, request, sent, working_session,
    },
};

/// What a scripted Agent finds in a steer whose Turn it then completes.
pub const RELEASE: &str = "RELEASE-THIS-TURN";

/// `script` with the marks the Agent looks for written in place of
/// `__HOLD__` and `__RELEASE__`.
pub fn marked(script: &str) -> String {
    script
        .replace("__HOLD__", HOLD)
        .replace("__RELEASE__", RELEASE)
}

/// The Prompt each case queues, promotes or steers with.
const B: &str = "B written while the Turn works";
/// A steer the reader writes after promoting B.
const C: &str = "C steered after the promotion";
/// A Prompt queued behind B.
const D: &str = "D queued behind it";

/// How long a case watches for an Agent being sent what it must not be.
const QUIET: Duration = Duration::from_millis(250);

/// The probe's cases, each a few steps a reader takes while the first Turn
/// works.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Case {
    /// The control: B admitted to steer is given to the Agent at once.
    AdmittedAsSteer,
    /// The control: B left queued begins the next Turn as the first ends.
    LeftQueued,
    /// B queued, then promoted, is given to the Agent at once and stands in
    /// the Turn it steered.
    Promoted,
    /// B promoted twice is given to the Agent once.
    PromotedTwice,
    /// B promoted, then C steered, reach the Agent in the order written, and
    /// stand in the Transcript so.
    PromotedThenSteer,
    /// B promoted with D queued behind it steers the working Turn, and D
    /// begins the next.
    PromotedWithAnotherQueued,
    /// B promoted, then the reader interrupts: B was given to the Agent and
    /// stands in the interrupted Turn, and no Turn follows for it.
    PromotedThenInterrupted,
}

/// Runs `case` against a Server `host` starts, whose scripted Agent writes
/// what it is sent to `agent_log`, in `workspace`.
pub async fn a_promoted_prompt_reaches_its_agent(
    host: &mut impl Host,
    agent_log: &Path,
    workspace: &Path,
    case: Case,
) {
    let (server, session_id) = working_session(host, workspace).await;
    let reader = Reader {
        server: &server,
        session_id,
        agent_log,
    };
    match case {
        Case::AdmittedAsSteer => {
            let b = reader.send(B, PromptDelivery::Steer).await;
            reader.given_while_the_turn_works(B).await;
            reader.delivered(b).await;
            let settled = reader.release().await;
            assert_stands_in(&settled, b, 0);
            assert_eq!(settled.turns.len(), 1, "B began no Turn of its own");
        }
        Case::LeftQueued => {
            let b = reader.send(B, PromptDelivery::Queue).await;
            tokio::time::sleep(QUIET).await;
            assert!(
                !sent(agent_log, B),
                "a queued Prompt waits for the next Turn"
            );
            reader.release().await;
            let settled = reader.turn_of(b).await;
            assert_eq!(settled.turns[1].prompt_id, Some(b), "B began the next Turn");
            assert_eq!(times_sent(agent_log, B), 1);
        }
        Case::Promoted => {
            let b = reader.send(B, PromptDelivery::Queue).await;
            reader.promote(b).await;
            reader.given_while_the_turn_works(B).await;
            reader.delivered(b).await;
            let settled = reader.release().await;
            assert_stands_in(&settled, b, 0);
            assert_eq!(settled.turns.len(), 1, "B began no Turn of its own");
            assert_eq!(times_sent(agent_log, B), 1);
        }
        Case::PromotedTwice => {
            let b = reader.send(B, PromptDelivery::Queue).await;
            reader.promote(b).await;
            reader.promote_again(b).await;
            reader.given_while_the_turn_works(B).await;
            reader.delivered(b).await;
            reader.promote_again(b).await;
            tokio::time::sleep(QUIET).await;
            assert_eq!(
                times_sent(agent_log, B),
                1,
                "promoting a steer asks its Provider nothing more"
            );
            let settled = reader.release().await;
            assert_stands_in(&settled, b, 0);
        }
        Case::PromotedThenSteer => {
            let b = reader.send(B, PromptDelivery::Queue).await;
            reader.promote(b).await;
            reader.given_while_the_turn_works(B).await;
            let c = reader.send(C, PromptDelivery::Steer).await;
            reader.given_while_the_turn_works(C).await;
            reader.delivered(b).await;
            reader.delivered(c).await;
            let log = std::fs::read_to_string(agent_log).expect("read the Agent's log");
            assert!(
                log.find(B) < log.find(C),
                "B reached the Agent before C, as written"
            );
            let settled = reader.release().await;
            assert_stands_in(&settled, b, 0);
            assert_stands_in(&settled, c, 0);
            let at = |id: PromptId| {
                settled
                    .messages
                    .iter()
                    .position(|message| Some(message.id) == message_of(&settled, id))
            };
            assert!(at(b) < at(c), "B's Message stands before C's, as written");
        }
        Case::PromotedWithAnotherQueued => {
            let b = reader.send(B, PromptDelivery::Queue).await;
            let d = reader.send(D, PromptDelivery::Queue).await;
            reader.promote(b).await;
            reader.given_while_the_turn_works(B).await;
            reader.delivered(b).await;
            assert!(!sent(agent_log, D), "D waits for the next Turn");
            reader.release().await;
            let settled = reader.turn_of(d).await;
            assert_stands_in(&settled, b, 0);
            assert_eq!(settled.turns[1].prompt_id, Some(d), "D began the next Turn");
        }
        Case::PromotedThenInterrupted => {
            let b = reader.send(B, PromptDelivery::Queue).await;
            reader.promote(b).await;
            reader.given_while_the_turn_works(B).await;
            reader.delivered(b).await;
            let interrupted = request(
                &server,
                reqwest::Method::POST,
                &format!("/v1/sessions/{session_id}/interrupt"),
            )
            .send()
            .await
            .expect("interrupt the working Turn");
            assert!(
                interrupted.status().is_success(),
                "{}",
                interrupted.status()
            );
            let settled = read_until(&server, session_id, "the Turn is interrupted", |s| {
                s.turns[0].status == TurnStatus::Interrupted && s.session.working_since.is_none()
            })
            .await;
            assert_stands_in(&settled, b, 0);
            tokio::time::sleep(QUIET).await;
            let after = read(&server, session_id).await;
            assert_eq!(after.turns.len(), 1, "no Turn follows for B");
            assert_eq!(after.session.status, SessionStatus::Idle);
        }
    }
    host.stop(Stop::Manual, &[]).await;
}

/// What the reader does to the Session, and reads of it.
struct Reader<'a> {
    server: &'a RuntimeDescriptor,
    session_id: SessionId,
    agent_log: &'a Path,
}

impl Reader<'_> {
    /// Sends `text` as `delivery` says, answering its identity.
    async fn send(&self, text: &str, delivery: PromptDelivery) -> PromptId {
        let sending = prompt(text);
        let id = sending.id;
        assert_eq!(
            admit(self.server, self.session_id, sending, delivery).await,
            reqwest::StatusCode::CREATED,
            "send {text}"
        );
        id
    }

    /// Promotes the queued `prompt` to steer, which answers it as a steer.
    async fn promote(&self, prompt: PromptId) {
        let promoted = self
            .ask_to_promote(prompt)
            .await
            .error_for_status()
            .expect("the Prompt is promoted")
            .json::<Prompt>()
            .await
            .expect("decode the promoted Prompt");
        assert_eq!(promoted.delivery, PromptDelivery::Steer);
    }

    /// Promotes `prompt` again, which changes nothing: it answers the steer
    /// as it waits, or, once its Agent has taken it, refuses a Prompt no
    /// longer waiting, as the route always has.
    async fn promote_again(&self, prompt: PromptId) {
        let answered = self.ask_to_promote(prompt).await;
        if answered.status() == reqwest::StatusCode::CONFLICT {
            let refusal = answered
                .json::<shaman::protocol::SessionError>()
                .await
                .expect("decode the refusal");
            assert_eq!(
                refusal.code,
                shaman::protocol::SessionErrorCode::PromptNotPending
            );
            return;
        }
        let promoted = answered
            .error_for_status()
            .expect("a steer still waiting answers as it stands")
            .json::<Prompt>()
            .await
            .expect("decode the promoted Prompt");
        assert_eq!(promoted.delivery, PromptDelivery::Steer);
    }

    async fn ask_to_promote(&self, prompt: PromptId) -> reqwest::Response {
        request(
            self.server,
            reqwest::Method::POST,
            &format!("/v1/sessions/{}/prompts/{prompt}/promote", self.session_id),
        )
        .send()
        .await
        .expect("promote the Prompt")
    }

    /// Waits until the Agent is sent `text`, and asserts the first Turn is
    /// still working: nothing but the Prompt itself had it sent.
    async fn given_while_the_turn_works(&self, text: &str) {
        timeout(PROGRESS_DEADLINE, async {
            while !sent(self.agent_log, text) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the Agent is sent {text} at once"));
        let reading = read(self.server, self.session_id).await;
        assert_eq!(
            reading.turns[0].status,
            TurnStatus::Active,
            "{text} reached the Agent while the Turn worked"
        );
    }

    /// Waits until the Session reads `prompt` delivered.
    async fn delivered(&self, prompt: PromptId) {
        read_until(
            self.server,
            self.session_id,
            "the Prompt is delivered",
            |s| {
                s.prompts
                    .iter()
                    .any(|read| read.id == prompt && read.status == PromptStatus::Delivered)
            },
        )
        .await;
    }

    /// Steers the first Turn with a Prompt carrying [`RELEASE`], which the
    /// Agent completes it on, and answers the Session once it is idle.
    async fn release(&self) -> SessionSnapshot {
        let release = self
            .send(
                &format!("R lets the Turn end {RELEASE}"),
                PromptDelivery::Steer,
            )
            .await;
        self.delivered(release).await;
        read_until(
            self.server,
            self.session_id,
            "the first Turn completes and the Session settles",
            |s| s.turns[0].status == TurnStatus::Completed && s.session.working_since.is_none(),
        )
        .await
    }

    /// Waits until a Turn `prompt` began has completed and the Session is
    /// idle, answering the Session.
    async fn turn_of(&self, prompt: PromptId) -> SessionSnapshot {
        read_until(
            self.server,
            self.session_id,
            "the Prompt's own Turn completes and the Session settles",
            |s| {
                s.turns.iter().any(|turn| {
                    turn.prompt_id == Some(prompt) && turn.status == TurnStatus::Completed
                }) && s.session.working_since.is_none()
            },
        )
        .await
    }
}

/// How many lines of the Agent's log carry `text`.
fn times_sent(agent_log: &Path, text: &str) -> usize {
    std::fs::read_to_string(agent_log)
        .map(|log| log.lines().filter(|line| line.contains(text)).count())
        .unwrap_or(0)
}

/// The Message `prompt` became, where it became one.
fn message_of(snapshot: &SessionSnapshot, prompt: PromptId) -> Option<shaman::protocol::MessageId> {
    let text = &snapshot.prompts.iter().find(|read| read.id == prompt)?.text;
    snapshot
        .messages
        .iter()
        .find(|message| &message.content == text)
        .map(|message| message.id)
}

/// Asserts `prompt` is delivered and stands as a Message of the Session's
/// Turn at `turn`.
fn assert_stands_in(snapshot: &SessionSnapshot, prompt: PromptId, turn: usize) {
    let read = snapshot
        .prompts
        .iter()
        .find(|read| read.id == prompt)
        .expect("the Session holds the Prompt");
    assert_eq!(read.status, PromptStatus::Delivered, "{}", read.text);
    let turn_id = snapshot.turns[turn].id;
    assert!(
        snapshot
            .messages
            .iter()
            .any(|message| message.turn_id == turn_id && message.content == read.text),
        "{} stands in Turn {turn}: {:?}",
        read.text,
        snapshot.messages
    );
}
