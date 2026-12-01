//! A steer its Provider has not taken when the Turn it was to steer settles
//! (#811, ADR 0087), as assertions any Provider's suite runs against its own
//! scripted Agent: never recorded in a Turn that did not take it. Where its
//! Turn completes, a waiting steer begins the next Turn ahead of every queued
//! Prompt, and any others waiting with it steer that Turn in the order
//! written; where the Turn fails or is interrupted, a lost connection among
//! the ways, each is withdrawn in the commit settling it, saying the Turn it
//! was to steer ended first. One its Provider refuses waits, marked refused,
//! is not asked again, and is the one steer its writer may take back.
//!
//! The Host, the held Turn and the Agent's log are
//! [`crate::support::queued_at_stop`]'s, and a suite scripts its Agent
//! through this support's [`marked`], which writes that support's marks as
//! [`crate::support::promoted_prompt`]'s suites have them and this one's
//! besides: to hold open the Turn of a Prompt carrying `HOLD`, to complete every
//! other Turn at once, to take every steer it is sent and keep its Turn
//! working, to complete the Turn a steer carrying `RELEASE` reaches, to end
//! the Turn it is asked to interrupt, and to leave unanswered a steer
//! carrying `UNANSWERED`. Besides, for these cases, it:
//!
//! - refuses a steer carrying [`REFUSE_FIRST`] while the Session's first
//!   Turn works, and one carrying [`REFUSE`] in any Turn, answering an error
//!   and leaving its Turn working, as Codex refuses one ("no active turn to
//!   steer") as its Agent finishes or while it compacts;
//! - loses its connection, exiting, on a steer carrying [`CRASH`];
//! - holds a Turn's start as [`HeldStart`] says, until a file named for its
//!   log with `.go` after it exists: then it answers and completes that Turn
//!   at once, refusing as no Turn works any steer that reaches it after, or,
//!   where the file says `refuse`, refuses the start.

use std::{path::Path, time::Duration};

use shaman::protocol::{
    Activity, ApprovalPosture, ApprovalPostureApplication, Prompt, PromptDelivery, PromptId,
    PromptStatus, PromptWithdrawal, RuntimeDescriptor, SessionError, SessionErrorCode, SessionId,
    SessionSnapshot, SessionStatus, TurnId, TurnStatus, UpdateApprovalPostureRequest,
};
use tokio::time::timeout;

use crate::support::{
    PROGRESS_DEADLINE,
    queued_at_stop::{
        HOLD, Host, QUIET, RELEASE, Stop, UNANSWERED, admit, prompt, read, read_until, request,
        sent, working_session,
    },
};

/// What a scripted Agent finds in a steer it refuses while the Session's
/// first Turn works, and takes in any later one.
pub const REFUSE_FIRST: &str = "REFUSE-IN-TURN-ONE";

/// What a scripted Agent finds in a steer it refuses in any Turn.
pub const REFUSE: &str = "REFUSE-EVERY-STEER";

/// What a scripted Agent finds in a steer it loses its connection on.
pub const CRASH: &str = "LOSE-THE-CONNECTION";

/// What a scripted Agent finds in a Turn's start it holds its answer to.
pub const STALL: &str = "STALL-THIS-START";

/// `script` with every mark the Agent looks for written in place: those of
/// [`crate::support::queued_at_stop::marked`], and `__REFUSE_FIRST__`,
/// `__REFUSE__`, `__CRASH__` and `__STALL__`.
pub fn marked(script: &str) -> String {
    crate::support::queued_at_stop::marked(script)
        .replace("__REFUSE_FIRST__", REFUSE_FIRST)
        .replace("__REFUSE__", REFUSE)
        .replace("__CRASH__", CRASH)
        .replace("__STALL__", STALL)
}

/// Waits until the Agent whose log is `agent_log` has been sent `text`,
/// saying `what` if it never is.
async fn sent_by_now(agent_log: &Path, text: &str, what: &str) {
    timeout(PROGRESS_DEADLINE, async {
        while !sent(agent_log, text) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// The cases, each a few steps a reader takes while the first Turn works.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Case {
    /// A steer refused while the Turn works waits, marked, its Error in the
    /// Turn and its Provider not asked again however the Turn is steered
    /// meanwhile; the Turn completing, it begins the next Turn ahead of the
    /// Prompt queued before it.
    RefusedThenCompleted,
    /// Two steers refused while the Turn works: the Turn completing, the
    /// first begins the next and the other steers that one, in the order
    /// written, before the queued Prompt begins its own.
    SeveralWaiting,
    /// Of two steers refused while the Turn works, the second is refused
    /// again by the Turn the first begins: it waits for that one to end, and
    /// then begins the Turn after.
    RefusedAgain,
    /// A steer refused, then the reader interrupts: it is withdrawn with the
    /// Turn and stands in none, while the queued Prompt begins the next Turn.
    RefusedThenInterrupted,
    /// A steer refused, then the Agent's connection is lost: the Turn fails,
    /// and every steer waiting for it is withdrawn with it.
    RefusedThenConnectionLost,
    /// A steer refused is taken back by its writer; one the Agent is being
    /// asked about cannot be.
    RefusedTakenBack,
    /// A steer sent while the start of the Turn it steers is unanswered,
    /// which then completes at once: it stands in the Turn that took it and
    /// in no other.
    ThroughTheStart(HeldStart),
    /// A steer sent while the start of the Turn it steers is unanswered,
    /// which its Provider then refuses: the Turn fails, and the steer is
    /// withdrawn with it.
    ThroughAFailedStart(HeldStart),
}

/// How a scripted Agent holds the start of a Turn for a steer to wait
/// through.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HeldStart {
    /// It holds its answer to a start carrying [`STALL`].
    Stalled,
    /// The reader pins `posture` while the first Turn works, whose live
    /// application the Agent refuses, so the next Turn's start asks for it
    /// again, as Claude's does, and the Agent holds its answer to that.
    PostureChange(ApprovalPosture),
}

/// Runs `case` against a Server `host` starts, whose scripted Agent writes
/// what it is sent to `agent_log`, in `workspace`.
pub async fn a_waiting_steer_is_never_recorded_in_a_turn_that_did_not_take_it(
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
    let first = read(&server, session_id).await.turns[0].id;
    match case {
        Case::RefusedThenCompleted => {
            let q = reader.send("Q queued first", PromptDelivery::Queue).await;
            let b_text = format!("B refused while the Turn works {REFUSE_FIRST}");
            let b = reader.send(&b_text, PromptDelivery::Steer).await;
            reader.refused(b, first).await;
            // Steering the Turn again asks nothing more of B.
            let c = reader
                .send("C taken meanwhile", PromptDelivery::Steer)
                .await;
            reader.delivered(c).await;
            assert_eq!(times_sent(agent_log, &b_text), 1, "B is not asked again");

            let settled = reader.release_and_settle(3).await;
            assert_eq!(
                settled.turns[1].prompt_id,
                Some(b),
                "B begins the next Turn"
            );
            assert_eq!(
                settled.turns[2].prompt_id,
                Some(q),
                "Q begins the one after"
            );
            stands_only_in(&settled, b, settled.turns[1].id);
            stands_only_in(&settled, c, first);
            assert_eq!(read_prompt(&settled, b).refused_in, Some(first));
            assert_eq!(
                times_sent(agent_log, &b_text),
                2,
                "B was sent once as a steer and once to begin its Turn"
            );
        }
        Case::SeveralWaiting => {
            let q = reader.send("Q queued first", PromptDelivery::Queue).await;
            let b = reader
                .send(
                    &format!("B begins the next {REFUSE_FIRST} {HOLD}"),
                    PromptDelivery::Steer,
                )
                .await;
            let c = reader
                .send(
                    &format!("C steers it {REFUSE_FIRST}"),
                    PromptDelivery::Steer,
                )
                .await;
            reader.refused(b, first).await;
            reader.refused(c, first).await;

            reader.release().await;
            let steered = read_until(
                &server,
                session_id,
                "B begins the next Turn, and C steers it",
                |s| {
                    s.turns.get(1).is_some_and(|turn| {
                        turn.status == TurnStatus::Active
                            && read_prompt(s, c).taken.map(|taken| taken.turn_id) == Some(turn.id)
                    })
                },
            )
            .await;
            let next = steered.turns[1].id;
            assert_eq!(steered.turns[1].prompt_id, Some(b));
            stands_only_in(&steered, b, next);
            stands_only_in(&steered, c, next);
            assert!(
                message_at(&steered, b) < message_at(&steered, c),
                "B stands before C, as written"
            );
            assert_eq!(
                read_prompt(&steered, q).status,
                PromptStatus::Pending,
                "Q waits for the Turn they work in"
            );

            let settled = reader.release_and_settle(3).await;
            assert_eq!(
                settled.turns[2].prompt_id,
                Some(q),
                "Q begins its own after"
            );
        }
        Case::RefusedAgain => {
            let q = reader.send("Q queued first", PromptDelivery::Queue).await;
            let b = reader
                .send(
                    &format!("B begins the next {REFUSE_FIRST} {HOLD}"),
                    PromptDelivery::Steer,
                )
                .await;
            let c_text = format!("C refused by every Turn it steers {REFUSE}");
            let c = reader.send(&c_text, PromptDelivery::Steer).await;
            reader.refused(b, first).await;
            reader.refused(c, first).await;

            reader.release().await;
            let next = read_until(&server, session_id, "B begins the next Turn", |s| {
                s.turns
                    .get(1)
                    .is_some_and(|turn| turn.status == TurnStatus::Active)
            })
            .await
            .turns[1]
                .id;
            assert_eq!(read(&server, session_id).await.turns[1].prompt_id, Some(b));
            reader.refused(c, next).await;
            assert_eq!(times_sent(agent_log, &c_text), 2, "asked once by each Turn");

            let settled = reader.release_and_settle(4).await;
            assert_eq!(
                settled.turns[2].prompt_id,
                Some(c),
                "C begins the Turn after"
            );
            assert_eq!(
                settled.turns[3].prompt_id,
                Some(q),
                "and Q the one after that"
            );
            stands_only_in(&settled, c, settled.turns[2].id);
            for turn in [first, next] {
                assert!(
                    error_in(&settled, turn),
                    "each refusal's Error stays in the Turn that refused it"
                );
            }
        }
        Case::RefusedThenInterrupted => {
            let q = reader.send("Q queued first", PromptDelivery::Queue).await;
            let b_text = format!("B refused while the Turn works {REFUSE_FIRST}");
            let b = reader.send(&b_text, PromptDelivery::Steer).await;
            reader.refused(b, first).await;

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
            let settled = read_until(
                &server,
                session_id,
                "the Turn is interrupted and the queued Prompt's Turn completes",
                |s| {
                    s.turns[0].status == TurnStatus::Interrupted
                        && s.turns.len() == 2
                        && s.turns[1].status == TurnStatus::Completed
                        && s.session.working_since.is_none()
                },
            )
            .await;
            withdrawn_because(&settled, b, first);
            assert_eq!(
                settled.turns[1].prompt_id,
                Some(q),
                "Q still begins the next"
            );
            tokio::time::sleep(QUIET).await;
            assert_eq!(read(&server, session_id).await.turns.len(), 2);
            assert_eq!(times_sent(agent_log, &b_text), 1, "B is never sent again");
        }
        Case::RefusedThenConnectionLost => {
            let b_text = format!("B refused while the Turn works {REFUSE_FIRST}");
            let b = reader.send(&b_text, PromptDelivery::Steer).await;
            reader.refused(b, first).await;
            let x = reader
                .send(
                    &format!("X loses the connection {CRASH}"),
                    PromptDelivery::Steer,
                )
                .await;

            let settled = read_until(
                &server,
                session_id,
                "the lost connection fails the Turn",
                |s| s.turns[0].status == TurnStatus::Failed,
            )
            .await;
            withdrawn_because(&settled, b, first);
            withdrawn_because(&settled, x, first);
            assert_eq!(settled.session.working_since, None, "nothing waits on it");
            tokio::time::sleep(QUIET).await;
            assert_eq!(read(&server, session_id).await.turns.len(), 1);
            assert_eq!(times_sent(agent_log, &b_text), 1, "B is never sent again");
        }
        Case::RefusedTakenBack => {
            let b_text = format!("B refused while the Turn works {REFUSE_FIRST}");
            let b = reader.send(&b_text, PromptDelivery::Steer).await;
            reader.refused(b, first).await;
            let cancelled = reader
                .cancel(b)
                .await
                .error_for_status()
                .expect("a refused steer is taken back")
                .json::<Prompt>()
                .await
                .expect("decode the cancelled Prompt");
            assert_eq!(cancelled.status, PromptStatus::Cancelled);
            assert_eq!(cancelled.withdrawal, None, "its writer asked for it");

            let u_text = format!("U the Agent is being asked about {UNANSWERED}");
            let u = reader.send(&u_text, PromptDelivery::Steer).await;
            sent_by_now(agent_log, &u_text, "the Agent is asked about U").await;
            let refused = reader.cancel(u).await;
            assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
            assert_eq!(
                refused
                    .json::<SessionError>()
                    .await
                    .expect("decode the refusal")
                    .code,
                SessionErrorCode::PromptNotPending,
                "the Agent may already hold a steer it is being asked about"
            );
            let after = read(&server, session_id).await;
            assert_eq!(read_prompt(&after, u).status, PromptStatus::Pending);
            assert_eq!(read_prompt(&after, b).status, PromptStatus::Cancelled);
            stands_nowhere(&after, b);
            assert_eq!(times_sent(agent_log, &b_text), 1, "B is never sent again");
        }
        Case::ThroughTheStart(ref held) | Case::ThroughAFailedStart(ref held) => {
            let refused = matches!(case, Case::ThroughAFailedStart(_));
            let p_text = match held {
                HeldStart::Stalled => format!("P begins the next Turn {STALL}"),
                HeldStart::PostureChange(posture) => {
                    reader.pin_posture(posture.clone()).await;
                    "P begins the next Turn".to_owned()
                }
            };
            let p = reader.send(&p_text, PromptDelivery::Queue).await;
            reader.release().await;
            read_until(&server, session_id, "P's Turn waits on its start", |s| {
                s.turns
                    .get(1)
                    .is_some_and(|turn| turn.status == TurnStatus::Active)
            })
            .await;
            match held {
                HeldStart::Stalled => {
                    sent_by_now(agent_log, &p_text, "the Agent is asked to begin P's Turn").await;
                }
                HeldStart::PostureChange(_) => {
                    timeout(PROGRESS_DEADLINE, async {
                        while times_sent(agent_log, "set_permission_mode") < 2 {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .expect("P's Turn asks for the posture again as it starts");
                }
            }
            let s = reader
                .send(
                    "S sent while the start is unanswered",
                    PromptDelivery::Steer,
                )
                .await;
            let answer: &[u8] = if refused { b"refuse" } else { b"answer" };
            std::fs::write(format!("{}.go", agent_log.display()), answer)
                .expect("let the Agent answer the start");

            if refused {
                let failed = read_until(&server, session_id, "P's Turn fails as it starts", |s| {
                    s.turns[1].status == TurnStatus::Failed && s.session.working_since.is_none()
                })
                .await;
                assert_eq!(failed.turns[1].prompt_id, Some(p));
                withdrawn_because(&failed, s, failed.turns[1].id);
                tokio::time::sleep(QUIET).await;
                assert_eq!(
                    read(&server, session_id).await.turns.len(),
                    2,
                    "S begins no Turn"
                );
            } else {
                let settled = read_until(
                    &server,
                    session_id,
                    "S is taken by a Turn and the Session settles",
                    |s_read| {
                        read_prompt(s_read, s).taken.is_some()
                            && s_read.session.working_since.is_none()
                    },
                )
                .await;
                assert_eq!(settled.turns[1].prompt_id, Some(p));
                let took = read_prompt(&settled, s).taken.expect("S was taken").turn_id;
                stands_only_in(&settled, s, took);
                if took != settled.turns[1].id {
                    assert_eq!(
                        settled.turns[2].prompt_id,
                        Some(s),
                        "untaken by P's Turn, S began the next"
                    );
                }
            }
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

    /// Pins `posture` on the Session, as the reader's posture picker does,
    /// and waits until the Session says it is pinned; the scripted Agent
    /// refuses its live application, which the Session reads as failed.
    async fn pin_posture(&self, posture: ApprovalPosture) {
        request(
            self.server,
            reqwest::Method::POST,
            &format!("/v1/sessions/{}/approval-posture", self.session_id),
        )
        .json(&UpdateApprovalPostureRequest {
            posture: Some(posture.clone()),
        })
        .send()
        .await
        .expect("pin the posture");
        read_until(
            self.server,
            self.session_id,
            "the posture is pinned, its live application refused",
            |s| {
                s.session.approval_posture.as_ref().is_some_and(|pinned| {
                    pinned.value == posture
                        && pinned.application == ApprovalPostureApplication::Failed
                })
            },
        )
        .await;
    }

    async fn cancel(&self, prompt: PromptId) -> reqwest::Response {
        request(
            self.server,
            reqwest::Method::POST,
            &format!("/v1/sessions/{}/prompts/{prompt}/cancel", self.session_id),
        )
        .send()
        .await
        .expect("cancel the Prompt")
    }

    /// Waits until `turn`'s Provider has refused the steer `prompt`, and
    /// asserts it waits: marked refused by that Turn, still Pending, its
    /// Error in the Turn and its words in none.
    async fn refused(&self, prompt: PromptId, turn: TurnId) {
        let refused = read_until(
            self.server,
            self.session_id,
            "the Provider refuses the steer",
            |s| read_prompt(s, prompt).refused_in == Some(turn),
        )
        .await;
        assert_eq!(read_prompt(&refused, prompt).status, PromptStatus::Pending);
        assert!(error_in(&refused, turn), "the Error stands in the Turn");
        assert!(
            refused
                .turns
                .iter()
                .any(|held| held.id == turn && held.status == TurnStatus::Active),
            "the Turn works on"
        );
        stands_nowhere(&refused, prompt);
    }

    /// Waits until the Session reads `prompt` delivered.
    async fn delivered(&self, prompt: PromptId) {
        read_until(
            self.server,
            self.session_id,
            "the Prompt is delivered",
            |s| read_prompt(s, prompt).status == PromptStatus::Delivered,
        )
        .await;
    }

    /// Steers the working Turn with a Prompt carrying [`RELEASE`], which the
    /// Agent completes it on, and waits until the Agent has it.
    async fn release(&self) {
        let text = format!("R lets the Turn end {RELEASE} {}", PromptId::new());
        self.send(&text, PromptDelivery::Steer).await;
        sent_by_now(self.agent_log, &text, "the Agent is sent the release").await;
    }

    /// Releases the working Turn and waits until `turns` Turns have settled
    /// and the Session is idle, answering it.
    async fn release_and_settle(&self, turns: usize) -> SessionSnapshot {
        self.release().await;
        let settled = read_until(
            self.server,
            self.session_id,
            "every Turn owed settles and the Session is idle",
            |s| {
                s.turns.len() == turns
                    && s.turns.iter().all(|turn| turn.status.is_terminal())
                    && s.session.working_since.is_none()
            },
        )
        .await;
        assert_eq!(settled.session.status, SessionStatus::Idle);
        assert!(
            settled
                .turns
                .iter()
                .all(|turn| turn.status == TurnStatus::Completed),
            "{:?}",
            settled.turns
        );
        tokio::time::sleep(QUIET).await;
        assert_eq!(
            read(self.server, self.session_id).await.turns.len(),
            turns,
            "no Turn follows"
        );
        settled
    }
}

fn read_prompt(snapshot: &SessionSnapshot, prompt: PromptId) -> &Prompt {
    snapshot
        .prompts
        .iter()
        .find(|read| read.id == prompt)
        .expect("the Session holds the Prompt")
}

/// Whether an Error stands in `turn`.
fn error_in(snapshot: &SessionSnapshot, turn: TurnId) -> bool {
    snapshot
        .activities
        .iter()
        .any(|activity| matches!(activity, Activity::Error { turn_id, .. } if *turn_id == turn))
}

/// Where `prompt`'s Message stands in the Session's Messages.
fn message_at(snapshot: &SessionSnapshot, prompt: PromptId) -> Option<usize> {
    let text = &read_prompt(snapshot, prompt).text;
    snapshot
        .messages
        .iter()
        .position(|message| &message.content == text)
}

/// Asserts `prompt` stands in no Turn: no Message holds its words and no
/// Turn took it.
fn stands_nowhere(snapshot: &SessionSnapshot, prompt: PromptId) {
    let read = read_prompt(snapshot, prompt);
    assert_eq!(read.taken, None, "{}", read.text);
    assert_eq!(
        message_at(snapshot, prompt),
        None,
        "{} stands nowhere",
        read.text
    );
}

/// Asserts `prompt` is delivered, taken by `turn`, and stands as a Message
/// of that Turn alone.
fn stands_only_in(snapshot: &SessionSnapshot, prompt: PromptId, turn: TurnId) {
    let read = read_prompt(snapshot, prompt);
    assert_eq!(read.status, PromptStatus::Delivered, "{}", read.text);
    assert_eq!(
        read.taken.map(|taken| taken.turn_id),
        Some(turn),
        "{}",
        read.text
    );
    let stood_in = snapshot
        .messages
        .iter()
        .filter(|message| message.content == read.text)
        .map(|message| message.turn_id)
        .collect::<Vec<_>>();
    assert_eq!(
        stood_in,
        vec![turn],
        "{} stands in its Turn alone",
        read.text
    );
}

/// Asserts `prompt` was withdrawn because `turn`, which it was to steer,
/// ended first, and stands in no Turn.
fn withdrawn_because(snapshot: &SessionSnapshot, prompt: PromptId, turn: TurnId) {
    let read = read_prompt(snapshot, prompt);
    assert_eq!(read.status, PromptStatus::Cancelled, "{}", read.text);
    assert_eq!(
        read.withdrawal,
        Some(PromptWithdrawal::TurnEndedFirst { turn_id: turn }),
        "{}",
        read.text
    );
    stands_nowhere(snapshot, prompt);
}

/// How many lines of the Agent's log carry `text`.
fn times_sent(agent_log: &Path, text: &str) -> usize {
    std::fs::read_to_string(agent_log)
        .map(|log| log.lines().filter(|line| line.contains(text)).count())
        .unwrap_or(0)
}
