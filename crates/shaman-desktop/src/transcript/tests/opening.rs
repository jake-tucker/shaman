//! An Activity opened in place, fed what its run would hand it: a command onto its last six lines and then all of
//! it, in its colours; a running one keeping its last three on show as `transcript.commandAutoExpand` grows it; a file
//! read; a File Change's paths; and the Working Indicator after the latest row, counting its time. Each is found by its
//! key, open and shut, and opening one moves no row's key and draws again only the row it is in.

use std::cell::Cell;
use std::rc::Rc;

use rune::Runtime;
use shaman_client_model::transcript::{RowRevision, UnitKey};
use shaman_protocol::{
    AgentId, AgentIdentity, AgentSelection, CommandAutoExpand, GroupPosture, ModelAttribution,
    ModelId, ProviderId, SessionStatus, SessionTimestamp, TurnStatus, WorkingModel,
};

use super::reading::{activity_key, drawn, fold_key, group_key, line_name, row_keys, worked};
use super::*;
use crate::theme::{Theme, styles};
use crate::window::SessionClock;

/// A command of `turn_id`'s that printed `lines` lines, `line 1` to the last, standing at `status`.
fn printed(turn_id: TurnId, lines: usize, status: ActivityStatus) -> Activity {
    let mut ran = fixtures::command(turn_id, "cargo test", status);
    if let Activity::Command { output, .. } = &mut ran {
        *output = (1..=lines).map(|n| format!("line {n}\n")).collect();
    }
    ran
}

/// A Session whose one Turn still works, its Prompt and then each of `work`, in order, its Session Working since
/// `since`.
fn working_on(
    work: impl FnOnce(TurnId) -> Vec<Activity>,
    since: u64,
) -> (SessionSnapshot, TurnId, Vec<ActivityId>) {
    let mut session = fixtures::session();
    session.status = SessionStatus::Active;
    session.working_since = Some(SessionTimestamp(since));
    let mut snapshot = fixtures::snapshot(&session, "Opening");
    let working = fixtures::turn(TurnStatus::Active);
    fixtures::say(
        &mut snapshot,
        working.id,
        MessageRole::User,
        MessageStatus::Completed,
        "Run the tests",
    );
    let ids = work(working.id)
        .into_iter()
        .map(|activity| fixtures::act(&mut snapshot, activity))
        .collect();
    let turn_id = working.id;
    snapshot.turns.push(working);
    (snapshot, turn_id, ids)
}

/// A window reading `snapshot` with Groups off, so each Activity is a row of its own, under Settings as `edit` leaves
/// them.
fn lone(
    snapshot: &SessionSnapshot,
    edit: impl FnOnce(&mut EffectiveSettings),
) -> (Runtime<Window>, Replies) {
    let (rt, replies, _) = reading_under(snapshot, |settings| {
        settings.transcript.compact_progress = false;
        settings.transcript.groups = GroupPosture::Off;
        edit(settings);
    });
    (rt, replies)
}

/// Every row's key and revision, in reading order.
fn revisions(rt: &Runtime<Window>) -> Vec<(RowKey, RowRevision)> {
    let rows = rt.state.model.transcript_rows().expect("a Session is open");
    rows.rows()
        .iter()
        .map(|row| (row.key, row.revision))
        .collect()
}

/// The rows whose revision moved between `was` and `is`, which hold the same keys in the same order.
fn moved(was: &[(RowKey, RowRevision)], is: &[(RowKey, RowRevision)]) -> Vec<RowKey> {
    assert_eq!(
        was.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
        is.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
        "no key moves"
    );
    was.iter()
        .zip(is)
        .filter(|(was, is)| was.1 != is.1)
        .map(|(_, (key, _))| *key)
        .collect()
}

/// What the Activity keyed `key` opened onto says: its output's text, its file's.
fn opened_text(rt: &Runtime<Window>, key: &str) -> String {
    text_of(rt, &text_key(&opened_key(key)))
}

fn lines(range: std::ops::RangeInclusive<usize>) -> String {
    range
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_command_opens_in_place_onto_its_last_six_lines_then_all_of_it() {
    let (snapshot, _, ids) = working_on(
        |turn| {
            vec![
                printed(turn, 10, ActivityStatus::Completed),
                printed(turn, 2, ActivityStatus::Completed),
            ]
        },
        1_000,
    );
    let (mut rt, _) = lone(&snapshot, |_| ());
    let key = activity_key(ids[0]);
    assert_eq!(
        line_name(&rt, &key),
        ("Command, cargo test, completed".to_owned(), Some(false))
    );
    assert!(!drawn(&rt, &opened_key(&key)), "shut, it is its line alone");

    // Its line opens it onto its last six lines, under what it holds back, and the way to all of it.
    let (shut, keys_version) = (revisions(&rt), row_keys(&rt).1);
    press(&mut rt, &line_key(&key));
    assert_eq!(line_name(&rt, &key).1, Some(true));
    assert_eq!(opened_text(&rt, &key), lines(5..=10));
    assert_eq!(text_of(&rt, &format!("{key}-earlier")), "… 4 earlier lines");
    let show_all = element(&rt, &show_all_key(&key));
    assert_eq!(
        (show_all.role, show_all.label.as_deref()),
        ("button", Some("Show all 10 lines"))
    );
    let peek = revisions(&rt);
    assert_eq!(
        moved(&shut, &peek),
        [RowKey::Unit(UnitKey::Activity(ids[0]))],
        "only the row it stands in is drawn again"
    );
    assert_eq!(row_keys(&rt).1, keys_version);

    // Then all of it.
    settle(&mut rt);
    press(&mut rt, &show_all_key(&key));
    assert_eq!(opened_text(&rt, &key), lines(1..=10));
    assert!(!drawn(&rt, &format!("{key}-earlier")));
    assert!(!drawn(&rt, &show_all_key(&key)));
    assert_eq!(
        moved(&peek, &revisions(&rt)),
        [RowKey::Unit(UnitKey::Activity(ids[0]))]
    );

    // And its line shuts it.
    settle(&mut rt);
    press(&mut rt, &line_key(&key));
    assert_eq!(line_name(&rt, &key).1, Some(false));
    assert!(!drawn(&rt, &opened_key(&key)));

    // One that printed fewer than six lines shows them all at once, with nothing to show more of.
    let short = activity_key(ids[1]);
    settle(&mut rt);
    press(&mut rt, &line_key(&short));
    assert_eq!(opened_text(&rt, &short), lines(1..=2));
    assert!(!drawn(&rt, &show_all_key(&short)));
}

#[test]
fn a_commands_output_is_drawn_in_its_colours_and_without_its_escapes() {
    let (snapshot, _, ids) = working_on(
        |turn| {
            let mut ran = fixtures::command(turn, "cargo test", ActivityStatus::Completed);
            if let Activity::Command { output, .. } = &mut ran {
                *output =
                    "\x1b[32mok\x1b[0m 3 passed\n\x1b[1;31merror\x1b[0m: \x1b[38;2;1;2;3mgiven\x1b[0m\n".to_owned();
            }
            vec![ran]
        },
        1_000,
    );
    let (mut rt, _) = lone(&snapshot, |_| ());
    let key = activity_key(ids[0]);
    press(&mut rt, &line_key(&key));
    assert_eq!(opened_text(&rt, &key), "ok 3 passed\nerror: given");

    // What is drawn is the text the view paints, run by run, in the window's own styles. Rune reports no span of a
    // drawn text, so the spans are read from the one function the view draws them with.
    let styles = styles(rt.state.theme, crate::theme::Form::Light);
    let drawing = drawing_in(&styles);
    let Opening::Output(output) = Opening::of(&snapshot.activities[0], FoldStep::Peek) else {
        panic!("its output");
    };
    let (content, spans) = painted(&output.shown().lines, &drawing);
    assert_eq!(content, opened_text(&rt, &key));
    let colours = spans
        .iter()
        .map(|span| span.color.map(|colour| colour.hex()))
        .collect::<Vec<_>>();
    assert_eq!(
        colours,
        [
            Some(styles.ansi.color(2).hex()),
            Some(styles.ansi.color(9).hex()),
            Some("#010203ff".to_owned()),
        ],
        "green, bold red brightened, and one given outright"
    );
}

/// What the Transcript is drawn in, under `styles`.
fn drawing_in(styles: &crate::theme::Styles) -> Drawing {
    Drawing {
        kit: styles.kit.clone(),
        markdown: styles.markdown.clone(),
        reasoning_markdown: styles.reasoning_markdown.clone(),
        syntax: styles.syntax,
        ansi: styles.ansi,
        workspace: fixtures::workspace(),
        origin: shaman_protocol::Outlook::Local,
        session: SessionReference::new(
            shaman_protocol::Outlook::Local,
            shaman_protocol::SessionId::new(),
        ),
        pairings: shaman_client_model::pairings::Pairings::default(),
        version: 0,
    }
}

#[test]
fn each_run_is_painted_from_the_themes_16_ansi_colours_and_a_colour_given_outright_as_given() {
    for theme in [Theme::NEUTRAL, crate::theme::tests::ODD] {
        let styles = styles(theme, crate::theme::Form::Dark);
        let drawing = drawing_in(&styles);
        let lines = shaman_client_model::transcript::output_lines(
            "\x1b[31mred\x1b[0m plain \x1b[1;32mbold\x1b[0m\n\x1b[38;2;1;2;3mgiven\x1b[0m \x1b[38;5;196mindexed\x1b[4;44mback",
        );
        let (content, spans) = painted(&lines, &drawing);
        assert_eq!(content, "red plain bold\ngiven indexedback");
        let at = |word: &str| {
            let start = content.find(word).unwrap();
            spans
                .iter()
                .find(|span| span.start as usize == start)
                .unwrap_or_else(|| panic!("{word:?} is painted"))
        };
        assert_eq!(
            at("red").color,
            Some(styles.ansi.color(1)),
            "red is the theme's"
        );
        assert!(
            spans
                .iter()
                .all(|span| &content[span.start as usize..span.end as usize] != " plain ")
        );
        // Bold brightens a plain colour, as a terminal draws it, and weighs it.
        assert_eq!(at("bold").color, Some(styles.ansi.color(10)));
        assert_eq!(at("bold").weight, Some(600.0));
        assert_eq!(
            at("given").color.map(|c| c.hex()).as_deref(),
            Some("#010203ff")
        );
        assert_eq!(
            at("indexed").color.map(|c| c.hex()).as_deref(),
            Some("#ff0000ff")
        );
        let back = at("back");
        assert_eq!(back.bg, Some(styles.ansi.color(4)));
        assert!(back.underline.is_some());
    }
}

#[test]
fn a_running_command_keeps_its_last_three_lines_on_show_once_command_auto_expand_grows_it() {
    let (snapshot, _, ids) =
        working_on(|turn| vec![printed(turn, 5, ActivityStatus::Active)], 1_000);
    let key = activity_key(ids[0]);

    // With the Setting at no delay, the reply that lands the Session wants ticks, and a tick grows it.
    let (mut rt, mut replies, _) =
        listing_under(&[(snapshot.session.clone(), "Opening")], |settings| {
            settings.transcript.compact_progress = false;
            settings.transcript.groups = GroupPosture::Off;
            settings.transcript.command_auto_expand = CommandAutoExpand::AfterMillis(0);
        });
    let reference = carried_into(&mut rt, &mut replies, &snapshot.session);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(&mut rt);
    let landed = std::iter::from_fn(|| replies.ready())
        .filter_map(|reply| reply.wants)
        .last()
        .expect("the Session's landing is answered");
    assert!(
        landed.ticking,
        "the window wants ticks while it is owed its growth"
    );
    assert!(
        !drawn(&rt, &opened_key(&key)),
        "it enters on its line alone"
    );
    let before = revisions(&rt);
    hand(&mut rt, RuntimeEvent::Tick);
    assert_eq!(opened_text(&rt, &key), lines(3..=5));
    assert_eq!(text_of(&rt, &format!("{key}-earlier")), "… 2 earlier lines");
    assert!(!drawn(&rt, &show_all_key(&key)), "its line opens all of it");
    assert_eq!(
        moved(&before, &revisions(&rt)),
        [RowKey::Unit(UnitKey::Activity(ids[0]))]
    );
    let wants = std::iter::from_fn(|| replies.ready())
        .filter_map(|reply| reply.wants)
        .last()
        .expect("the tick is answered");
    assert!(!wants.ticking, "grown, it owes the window no more ticks");
    assert_eq!(line_name(&rt, &key).1, Some(true));
    settle(&mut rt);
    press(&mut rt, &line_key(&key));
    assert_eq!(opened_text(&rt, &key), lines(1..=5));

    // With the Setting off, as Shaman ships, it stays its line, owing nothing.
    let (mut rt, _) = lone(&snapshot, |_| ());
    assert!(!rt.state.model.owes_live_output_growth());
    hand(&mut rt, RuntimeEvent::Tick);
    assert!(!drawn(&rt, &opened_key(&key)));
}

#[test]
fn a_file_read_opens_onto_the_file_it_read_and_a_file_change_onto_its_paths() {
    let (snapshot, turn, [read, _, edit]) = worked();
    let (mut rt, _, _) = super::reading::read(&snapshot);
    press(&mut rt, &marker_key(&fold_key(turn)));
    settle(&mut rt);
    press(&mut rt, &marker_key(&group_key(read)));
    settle(&mut rt);

    let key = activity_key(read);
    settle(&mut rt);
    press(&mut rt, &line_key(&key));
    assert_eq!(line_name(&rt, &key).1, Some(true));
    assert_eq!(opened_text(&rt, &key), fixtures::READ.trim_end());
    assert!(
        !drawn(&rt, &format!("{key}-earlier")),
        "a file read is shown whole"
    );
    assert!(
        !drawn(&rt, &format!("{key}-gutter")),
        "its lines were read unnumbered"
    );
    // Highlighted as Rust by its name, in the theme's syntax colours. Rune reports no span of a drawn text, so the
    // spans are read from the one function the view draws them with.
    let styles = styles(rt.state.theme, crate::theme::Form::Light);
    let read_activity = snapshot.activities.iter().find(|a| a.id() == read).unwrap();
    let shown = ShownRead::of(read_activity).expect("a file read");
    let (content, spans) = highlighted(&shown, &drawing_in(&styles));
    assert_eq!(content, opened_text(&rt, &key));
    let keyword = content.find("use").unwrap();
    assert!(
        spans.iter().any(|span| span.start as usize == keyword
            && span.color == Some(styles.syntax.color(rune_kit::syntax::Syntax::Keyword))),
        "`use` is a keyword: {spans:?}"
    );
    settle(&mut rt);
    press(&mut rt, &line_key(&key));
    assert!(!drawn(&rt, &opened_key(&key)));

    let key = activity_key(edit);
    settle(&mut rt);
    press(&mut rt, &line_key(&key));
    rt.update(|window, _| fixtures::deliver_edit_diff(window, edit, "src/transcript.rs"));
    settle(&mut rt);
    assert!(
        drawn(&rt, &format!("{key}-diff")),
        "the edit opens onto its unified diff under its row"
    );
    assert!(
        drawn(&rt, &crate::diff_sheet::sheet_button_key(&key)),
        "a second way in opens the Diff Sheet on it"
    );
}

#[test]
fn a_numbered_read_draws_its_numbers_in_a_gutter_beside_the_code() {
    let (snapshot, _, ids) = working_on(
        |turn| {
            let mut read = fixtures::command(turn, "nl -ba src/lib.rs", ActivityStatus::Completed);
            if let Activity::Command {
                output,
                read: reads,
                ..
            } = &mut read
            {
                *output = "     9\tfn main() {\n    10\t    run();\n    11\t}\n".to_owned();
                *reads = Some(shaman_protocol::FileRead {
                    path: "src/lib.rs".into(),
                    layout: shaman_protocol::ReadLayout::Numbered,
                });
            }
            vec![read]
        },
        1_000,
    );
    let (mut rt, _) = lone(&snapshot, |_| ());
    let key = activity_key(ids[0]);
    press(&mut rt, &line_key(&key));
    assert_eq!(opened_text(&rt, &key), "fn main() {\n    run();\n}");
    assert_eq!(text_of(&rt, &format!("{key}-gutter")), " 9\n10\n11");
}

/// The Model `turn` began with, as its Agent Selection named it then.
fn began_with(snapshot: &mut SessionSnapshot, turn: TurnId, model: &str) {
    let turn = snapshot.turns.iter_mut().find(|t| t.id == turn).unwrap();
    turn.agent = Some(AgentIdentity {
        agent: AgentId::new("agent"),
        selection: AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new(model),
            options: Vec::new(),
        },
    });
}

#[test]
fn the_working_indicator_stands_after_the_latest_row_naming_its_model_and_counting_its_time() {
    let since = crate::testing::NOW;
    let (mut snapshot, turn, ids) = working_on(
        |turn| vec![printed(turn, 1, ActivityStatus::Completed)],
        since,
    );
    began_with(&mut snapshot, turn, "claude-fable-5-2");
    snapshot.current_model = Some(WorkingModel {
        turn_id: turn,
        model: ModelAttribution {
            provider: ProviderId::new("claude"),
            selected: ModelId::new("claude-fable-5-2"),
            actual: ModelId::new("claude-opus-5-5"),
        },
    });
    let (mut rt, _) = lone(&snapshot, |_| ());
    let now = Rc::new(Cell::new(since + 12_400));
    rt.update(|window, _| window.session_clock = SessionClock::at(now.clone()));
    rt.frame(0.0);

    // It names the Model its Provider says works, beneath the selection the Turn began with.
    let detail = format!("{WORKING_INDICATOR}-detail");
    assert_eq!(
        text_of(&rt, &format!("{WORKING_INDICATOR}-label")),
        "Working"
    );
    assert_eq!(text_of(&rt, &detail), "claude-opus-5-5 · 12s");
    assert_eq!(
        element(&rt, WORKING_INDICATOR).label.as_deref(),
        Some("Working, claude-opus-5-5, 12s")
    );
    let latest = crate::testing::rect(&rt, &activity_key(ids[0]));
    assert!(
        crate::testing::rect(&rt, WORKING_INDICATOR).y >= latest.bottom(),
        "after the latest row"
    );

    // The window is woken as the second under way ends: 0.6 s on at 12.4 s, 0.1 s on at 12.9 s. Rune's own
    // deadline is the next frame here, which the window's other parts ask for, so what the indicator asks is read
    // from the one function its poll asks by.
    assert_eq!(
        counting(&rt.state),
        Some(("12s".to_owned(), std::time::Duration::from_millis(600)))
    );
    now.set(since + 12_900);
    rt.frame(0.0);
    assert_eq!(
        counting(&rt.state),
        Some(("12s".to_owned(), std::time::Duration::from_millis(100)))
    );
    // The wake is bounded by `Timings::live_work_tick`.
    rt.update(|window, _| {
        window.timings.live_work_tick = std::time::Duration::from_millis(40);
    });
    assert_eq!(
        counting(&rt.state),
        Some(("12s".to_owned(), std::time::Duration::from_millis(40)))
    );
    rt.update(|window, _| {
        window.timings.live_work_tick = std::time::Duration::from_secs(1);
    });
    assert_eq!(text_of(&rt, &detail), "claude-opus-5-5 · 12s");
    now.set(since + 13_000);
    rt.frame(0.1);
    assert_eq!(text_of(&rt, &detail), "claude-opus-5-5 · 13s");
    now.set(since + 61_000);
    rt.frame(1.0);
    assert_eq!(text_of(&rt, &detail), "claude-opus-5-5 · 1m 01s");

    // Changing the Agent Selection while the Turn works leaves what it names as it was.
    let mut reselected = snapshot.clone();
    reselected.session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("claude-haiku-5-5"),
        options: Vec::new(),
    });
    let (rt, _) = lone(&reselected, |_| ());
    assert_eq!(text_of(&rt, &detail), "claude-opus-5-5 · 0s");

    // Where its Provider gives no evidence at all, as Claude's and Codex's do not, the Model the Turn began with,
    // whatever the Session's Agent Selection says now.
    let mut unevidenced = reselected.clone();
    unevidenced.current_model = None;
    let (rt, _) = lone(&unevidenced, |_| ());
    assert_eq!(text_of(&rt, &detail), "claude-fable-5-2 · 0s");

    // Where its evidence leaves the Model working uncertain, none, as an absent Model asserts nothing.
    let mut uncertain = unevidenced.clone();
    uncertain.activities.push(Activity::ModelCalls {
        id: ActivityId::new(),
        turn_id: turn,
        calls: Vec::new(),
    });
    let (rt, _) = lone(&uncertain, |_| ());
    assert_eq!(text_of(&rt, &detail), "0s");

    // Waiting on Subagents: a settled Turn with Subagents still working says so with its elapsed time and no Model.
    let mut subagents = snapshot.clone();
    subagents.session.status = SessionStatus::Idle;
    let (mut rt, _) = lone(&subagents, |_| ());
    let subagent_now = Rc::new(Cell::new(since + 4_000));
    rt.update(|window, _| window.session_clock = SessionClock::at(subagent_now.clone()));
    rt.frame(0.0);
    assert_eq!(
        text_of(&rt, &format!("{WORKING_INDICATOR}-label")),
        "Waiting for subagents"
    );
    assert_eq!(text_of(&rt, &detail), "4s");

    // Settled, there is none.
    let mut settled = snapshot.clone();
    settled.session.status = SessionStatus::Idle;
    settled.session.working_since = None;
    let (rt, _) = lone(&settled, |_| ());
    assert!(!drawn(&rt, WORKING_INDICATOR));
}
