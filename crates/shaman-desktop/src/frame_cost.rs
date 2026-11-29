//! What a frame costs the window as a long Message streams in and a long Transcript scrolls, through Rune's headless
//! runtime: the view, layout, text shaping and paint list on the CPU, with nothing drawn on a GPU. Each event lands as
//! the run hands it, by the one function that lands it. It prints medians and gates nothing, as `tests/transcript_perf.rs`
//! is for the TUI. Run it from a release build:
//!
//! ```sh
//! cargo nextest run --release -p shaman-desktop --run-ignored only frame_cost --no-capture
//! ```

use std::time::Instant;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::events::SessionEvent;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    MessageId, MessageRole, MessageStatus, SessionChange, SessionReference, SessionRevision,
    SessionSnapshot, SessionUpdate, TurnStatus,
};

use crate::fixtures;
use crate::testing::{asked, hand, opened, press, running};
use crate::transcript::viewport_key;
use crate::window::Window;

/// How many settled Turns the long Transcript holds, each a question and an answer of a few paragraphs.
const TURNS: usize = 500;

/// How many words the long Message streams.
const WORDS: usize = 6_000;

/// How many words each update carries, about what a Provider sends at once.
const WORDS_AN_UPDATE: usize = 4;

const FRAME: f64 = 1.0 / 60.0;

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1e3
}

/// The median, the 95th percentile and the worst of `costs`, in milliseconds.
fn spread(mut costs: Vec<f64>) -> String {
    if costs.is_empty() {
        return "none".to_owned();
    }
    costs.sort_by(f64::total_cmp);
    let at = |q: f64| costs[((costs.len() - 1) as f64 * q).round() as usize];
    format!(
        "{} frames: median {:.2} ms, p95 {:.2} ms, worst {:.2} ms",
        costs.len(),
        at(0.5),
        at(0.95),
        at(1.0)
    )
}

fn frame(rt: &mut Runtime<Window>, dt: f64) -> f64 {
    let began = Instant::now();
    rt.frame(dt);
    ms(began)
}

/// A paragraph of an answer.
fn paragraph(turn: usize) -> String {
    format!(
        "Answer {turn}: the window reads what the Server says and lands it in the model, one event at a time, so \
         the view draws from one place. Each row is a unit the model planned, keyed by what it holds, and drawn again \
         only when its revision moves; the list builds only the rows around the view, however long it is."
    )
}

/// The long Transcript: `TURNS` settled Turns, and one more whose answer is streaming, answering that answer's id.
fn long_transcript() -> (SessionSnapshot, MessageId) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Long");
    for at in 1..=TURNS {
        let settled = fixtures::turn(TurnStatus::Completed);
        fixtures::say(
            &mut snapshot,
            settled.id,
            MessageRole::User,
            MessageStatus::Completed,
            &format!("Question {at}"),
        );
        fixtures::say(
            &mut snapshot,
            settled.id,
            MessageRole::Agent,
            MessageStatus::Completed,
            &[paragraph(at), paragraph(at), paragraph(at)].join("\n\n"),
        );
        snapshot.turns.push(settled);
    }
    let working = fixtures::turn(TurnStatus::Active);
    fixtures::say(
        &mut snapshot,
        working.id,
        MessageRole::User,
        MessageStatus::Completed,
        "Now write a long answer",
    );
    let answer = fixtures::say(
        &mut snapshot,
        working.id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        "",
    );
    snapshot.turns.push(working);
    (snapshot, answer)
}

/// The window with `snapshot` open as its run would answer opening it, and the run's next ticket.
fn opened_on(snapshot: &SessionSnapshot) -> (Runtime<Window>, f64) {
    let mut rt = opened().rt;
    let mut replies = running(&mut rt);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("a listing asked for");
    hand(
        &mut rt,
        1,
        RuntimeEvent::SessionsListed {
            request,
            sessions: vec![fixtures::listed(&snapshot.session, &snapshot.title)],
        },
    );
    press(&mut rt, &format!("session-{}", snapshot.session.id));
    let began = Instant::now();
    hand(
        &mut rt,
        2,
        RuntimeEvent::SessionAttached {
            reference: SessionReference::new(Default::default(), snapshot.session.id),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    let first = ms(began);
    (rt, first)
}

/// The top of the row keyed `key`, where it is drawn.
fn top(rt: &Runtime<Window>, key: &str) -> Option<f32> {
    rt.presented(key).map(|(rect, _)| rect[1])
}

/// Wheels the Transcript by `dy` a frame until the row keyed `end` has stood still for a few frames, answering each
/// frame's cost.
fn wheel_to(rt: &mut Runtime<Window>, at: (f32, f32), end: &str, dy: f32) -> Vec<f64> {
    let mut costs = Vec::new();
    let mut still = 0;
    let mut last = None;
    while still < 4 && costs.len() < 100_000 {
        rt.wheel(at.0, at.1, dy);
        costs.push(frame(rt, FRAME));
        let now = top(rt, end);
        still = if now.is_some() && now == last {
            still + 1
        } else {
            0
        };
        last = now;
    }
    costs
}

#[test]
#[ignore = "a timing harness that gates nothing; run it by hand from a release build"]
fn frame_cost() {
    let (snapshot, answer) = long_transcript();
    let (mut rt, first) = opened_on(&snapshot);
    let rows = rt
        .state
        .model
        .transcript_rows()
        .map_or(0, |rows| rows.len());
    println!("## The window's frame cost, headless\n");
    println!(
        "- a Transcript of {rows} rows ({} Messages) opened: the snapshot landed and its first frame drawn in \
         {first:.1} ms",
        snapshot.messages.len()
    );

    // Scrolled from the foot to the head and back, 240 points a frame.
    let reference = SessionReference::new(Default::default(), snapshot.session.id);
    let view = crate::testing::element(&rt, &viewport_key(&reference)).rect;
    let at = (view[0] + view[2] / 2.0, view[1] + view[3] / 2.0);
    let head = format!("message-{}", snapshot.messages[0].id);
    let foot = format!("message-{answer}");
    let before = top(&rt, &snapshot_last_settled(&snapshot));
    rt.wheel(at.0, at.1, 40.0);
    rt.frame(FRAME);
    let back = if top(&rt, &snapshot_last_settled(&snapshot)) > before {
        240.0
    } else {
        -240.0
    };
    let up = wheel_to(&mut rt, at, &head, back);
    println!("- wheeled from the foot to the head: {}", spread(up));
    let down = wheel_to(&mut rt, at, &foot, -back);
    println!("- wheeled from the head to the foot: {}", spread(down));

    // A keystroke in the composer, which moves nothing in the Transcript.
    press(&mut rt, "composer");
    let mut keys = Vec::new();
    for _ in 0..120 {
        rt.key(KeyEvent {
            key: Key::Text("x".to_owned()),
            mods: Mods::default(),
        });
        keys.push(frame(&mut rt, 0.0));
    }
    println!("- a keystroke's commit: {}", spread(keys));

    // A long Message streamed in at the foot, a commit for every update: the cost of landing each and drawing it.
    let mut costs = Vec::new();
    let mut revision = snapshot.revision.0;
    let words: Vec<String> = (0..WORDS).map(|at| format!("word{at} ")).collect();
    for (handed, chunk) in (3..).zip(words.chunks(WORDS_AN_UPDATE)) {
        revision += 1;
        let began = Instant::now();
        hand(
            &mut rt,
            handed,
            RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
                session_id: snapshot.session.id,
                revision: SessionRevision(revision),
                changes: vec![SessionChange::MessageContentAppended {
                    message_id: answer,
                    content: chunk.concat(),
                }],
            })),
        );
        rt.frame(FRAME);
        costs.push(ms(began));
    }
    let tenth = costs.len() / 10;
    println!(
        "- a {WORDS}-word Message streamed in at the foot, {WORDS_AN_UPDATE} words an update, an update a frame: \
         first tenth {}; last tenth {}",
        spread(costs[..tenth].to_vec()),
        spread(costs[costs.len() - tenth..].to_vec())
    );
    let mut resting = 0;
    while rt.frame(FRAME) && resting < 100_000 {
        resting += 1;
    }
    println!("- at rest {resting} frames after the last update");
}

/// The key of the last settled answer's row, which moves as the reader scrolls.
fn snapshot_last_settled(snapshot: &SessionSnapshot) -> String {
    let message = &snapshot.messages[snapshot.messages.len() - 3];
    format!("message-{}", message.id)
}
