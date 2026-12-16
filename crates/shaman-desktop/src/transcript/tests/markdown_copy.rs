//! Copy buttons on Markdown Code Blocks, `diff`/`patch` fences, and block quotes in the Transcript.

use std::time::Duration;

use shaman_protocol::{MessageId, MessageRole, MessageStatus, SessionSnapshot, TurnStatus};

use super::*;
use crate::markdown_copy::{code_copy_key, diff_copy_key, quote_copy_key};

/// A single-Turn settled Session whose Agent answer holds `markdown`.
fn answer_snapshot(markdown: &str) -> (SessionSnapshot, MessageId) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Markdown copy");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Show me an example",
    );
    let answer = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        markdown,
    );
    (snapshot, answer)
}

#[test]
fn pressing_a_code_blocks_copy_button_copies_its_source_confirms_and_reverts_after_timeout() {
    let markdown = concat!(
        "First snippet:\n\n",
        "```rust\n",
        "fn greet() {\n",
        "    println!(\"hi\");\n",
        "}\n",
        "```\n\n",
        "Second snippet:\n\n",
        "```sh\n",
        "cargo test\n",
        "```\n",
    );
    let (snapshot, answer) = answer_snapshot(markdown);
    let (mut rt, _replies, recorded) = reading_under(&snapshot, |_| ());
    rt.update(|window, _| {
        window.timings.markdown_copy_feedback = Duration::from_millis(200);
    });
    rt.frame(0.0);

    let owner = message_key(answer);
    let first_key = code_copy_key(&owner, 0);
    let second_key = code_copy_key(&owner, 1);

    let first = element(&rt, &first_key);
    assert_eq!(first.role, "button");
    assert_eq!(first.label.as_deref(), Some("Copy code"));

    // Pressing copies the raw code without fences or trailing newline and leaves focus in the Composer.
    press(&mut rt, &first_key);
    assert_eq!(
        recorded.copied.borrow().as_slice(),
        ["fn greet() {\n    println!(\"hi\");\n}"]
    );
    assert_eq!(
        element(&rt, &first_key).label.as_deref(),
        Some("Copied"),
        "pressed button confirms the copy"
    );
    assert_eq!(
        element(&rt, &second_key).label.as_deref(),
        Some("Copy code"),
        "other code blocks remain at rest"
    );
    assert!(
        element(&rt, "composer").focused,
        "copying from the Transcript keeps focus in the Composer"
    );

    // Copying a second block immediately clears the first block's confirmation.
    press(&mut rt, &second_key);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("cargo test")
    );
    assert_eq!(
        element(&rt, &first_key).label.as_deref(),
        Some("Copy code"),
        "only the most recently copied block shows Copied"
    );
    assert_eq!(element(&rt, &second_key).label.as_deref(), Some("Copied"));

    // After the confirmation window lapses, the button reverts automatically.
    rt.frame(0.10);
    assert_eq!(
        element(&rt, &second_key).label.as_deref(),
        Some("Copied"),
        "still confirmed before the timeout elapses"
    );
    rt.frame(0.15);
    assert_eq!(
        element(&rt, &second_key).label.as_deref(),
        Some("Copy code"),
        "reverts once the confirmation timeout elapses"
    );
}

#[test]
fn diff_fences_and_block_quotes_copy_plain_text_without_chrome() {
    let markdown = concat!(
        "```diff\n",
        "@@ -1,2 +1,2 @@\n",
        "-old\n",
        "+new\n",
        "```\n\n",
        "> First paragraph.\n",
        ">\n",
        "> - item one\n",
        "> - item two\n",
    );
    let (snapshot, answer) = answer_snapshot(markdown);
    let (mut rt, _replies, recorded) = reading_under(&snapshot, |_| ());

    let owner = message_key(answer);
    let diff_key = diff_copy_key(&owner, 0);
    let quote_key = quote_copy_key(&owner, 0);

    assert_eq!(element(&rt, &diff_key).label.as_deref(), Some("Copy code"));
    assert_eq!(
        element(&rt, &quote_key).label.as_deref(),
        Some("Copy quote")
    );

    press(&mut rt, &diff_key);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("@@ -1,2 +1,2 @@\n-old\n+new")
    );
    assert_eq!(element(&rt, &diff_key).label.as_deref(), Some("Copied"));

    press(&mut rt, &quote_key);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("First paragraph.\n\n- item one\n- item two")
    );
    assert_eq!(element(&rt, &quote_key).label.as_deref(), Some("Copied"));
    assert_eq!(
        element(&rt, &diff_key).label.as_deref(),
        Some("Copy code"),
        "copying the quote clears the diff button's confirmation"
    );

    // Polite screen-reader announcement carries "Copied".
    let tree = rt.accessibility_json();
    let announced = tree["children"]
        .as_array()
        .and_then(|children| {
            children.iter().find(|child| {
                child.get("role").and_then(|v| v.as_str()) == Some("status")
                    && child.get("key").is_none()
            })
        })
        .and_then(|node| node.get("name"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim_end_matches('\u{200B}').to_owned());
    assert_eq!(announced.as_deref(), Some("Copied"));
}

#[test]
fn nested_quotes_and_code_blocks_inside_quotes_each_copy_their_own_content() {
    let markdown = concat!(
        "> outer\n",
        ">\n",
        "> > inner\n",
        ">\n",
        "> ```rust\n",
        "> let x = 1;\n",
        "> ```\n",
    );
    let (snapshot, answer) = answer_snapshot(markdown);
    let (mut rt, _replies, recorded) = reading_under(&snapshot, |_| ());

    let owner = message_key(answer);
    // Rune invokes `quote_frame` inner-first, so index 0 is the inner quote and index 1 is the outer quote.
    let inner_quote = quote_copy_key(&owner, 0);
    let outer_quote = quote_copy_key(&owner, 1);
    let nested_code = code_copy_key(&owner, 0);

    press(&mut rt, &inner_quote);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("inner")
    );

    press(&mut rt, &outer_quote);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("outer\n\ninner\n\nlet x = 1;")
    );

    press(&mut rt, &nested_code);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("let x = 1;")
    );
}

#[test]
fn open_streaming_fences_and_whitespace_only_blocks_omit_copy_buttons() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Streaming copy");
    let turn = fixtures::turn(TurnStatus::Active);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Stream code",
    );
    let partial = concat!(
        "```rust\n",
        "let closed = 1;\n",
        "```\n\n",
        "```rust\n",
        "   \n",
        "```\n\n",
        "> \n\n",
        "> quoted while streaming\n\n",
        "```rust\n",
        "let open_code = 2;",
    );
    let answer = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        partial,
    );

    let (mut rt, _replies, recorded) = reading_under(&snapshot, |_| ());
    let owner = message_key(answer);

    // Closed code block (index 0) and non-empty quote (index 1, after empty quote index 0) are copyable.
    assert!(find(&rt, &code_copy_key(&owner, 0)).is_some());
    assert!(
        find(&rt, &code_copy_key(&owner, 1)).is_none(),
        "whitespace-only code block omits its copy button"
    );
    assert!(
        find(&rt, &code_copy_key(&owner, 2)).is_none(),
        "still-open code fence omits its copy button while streaming"
    );
    assert!(
        find(&rt, &quote_copy_key(&owner, 0)).is_none(),
        "empty block quote omits its copy button"
    );
    assert!(
        find(&rt, &quote_copy_key(&owner, 1)).is_some(),
        "non-empty block quote is copyable even while the reply streams"
    );

    press(&mut rt, &code_copy_key(&owner, 0));
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("let closed = 1;")
    );

    // Also verify an open diff fence omits its copy button until closed.
    let mut diff_snapshot = fixtures::snapshot(&fixtures::session(), "Streaming diff");
    let diff_turn = fixtures::turn(TurnStatus::Active);
    let diff_turn_id = diff_turn.id;
    diff_snapshot.turns.push(diff_turn);
    let diff_answer = fixtures::say(
        &mut diff_snapshot,
        diff_turn_id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        "```diff\n+still arriving",
    );
    let (diff_rt, _replies, _) = reading_under(&diff_snapshot, |_| ());
    assert!(
        find(&diff_rt, &diff_copy_key(&message_key(diff_answer), 0)).is_none(),
        "still-open diff fence omits its copy button while streaming"
    );
}

#[test]
fn reasoning_blocks_copy_code_and_quotes_including_inside_an_open_turn_fold() {
    use shaman_protocol::{Activity, ActivityId, ActivityStatus, ReasoningVisibility};

    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Reasoning copy");

    // Turn 1: settled, with a Reasoning block that sits behind its Turn Fold.
    let settled_turn = fixtures::turn(TurnStatus::Completed);
    let settled_turn_id = settled_turn.id;
    snapshot.turns.push(settled_turn);
    fixtures::say(
        &mut snapshot,
        settled_turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Investigate",
    );
    let folded_reasoning = fixtures::act(
        &mut snapshot,
        Activity::Reasoning {
            id: ActivityId::new(),
            turn_id: settled_turn_id,
            status: ActivityStatus::Completed,
            title: Some("Checking".to_owned()),
            content: "```rust\nlet folded = true;\n```\n\n> folded quote\n".to_owned(),
            content_truncated: false,
            duration_ms: None,
        },
    );
    fixtures::say(
        &mut snapshot,
        settled_turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Done investigating.",
    );

    // Turn 2: active, with a top-level inline Reasoning block.
    let active_turn = fixtures::turn(TurnStatus::Active);
    let active_turn_id = active_turn.id;
    snapshot.turns.push(active_turn);
    fixtures::say(
        &mut snapshot,
        active_turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Keep checking",
    );
    let live_reasoning = fixtures::act(
        &mut snapshot,
        Activity::Reasoning {
            id: ActivityId::new(),
            turn_id: active_turn_id,
            status: ActivityStatus::Completed,
            title: Some("Next".to_owned()),
            content: "```sh\necho live\n```\n".to_owned(),
            content_truncated: false,
            duration_ms: None,
        },
    );

    let (mut rt, _replies, recorded) = reading_under(&snapshot, |settings| {
        settings.transcript.compact_progress = false;
        settings.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    });

    // Top-level Reasoning block copies its code block and confirms without stealing Composer focus.
    let live_owner = UnitKey::Activity(live_reasoning).to_string();
    let live_copy = code_copy_key(&live_owner, 0);
    press(&mut rt, &live_copy);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("echo live")
    );
    assert_eq!(element(&rt, &live_copy).label.as_deref(), Some("Copied"));
    assert!(element(&rt, "composer").focused);

    // Opening the settled Turn Fold reveals its Reasoning block's code and quote copy buttons,
    // and pressing them updates the Turn Fold row cleanly.
    let fold_marker = marker_key(&UnitKey::TurnFold(settled_turn_id).to_string());
    press(&mut rt, &fold_marker);
    rt.frame(0.5);
    let folded_owner = UnitKey::Activity(folded_reasoning).to_string();
    let folded_code = code_copy_key(&folded_owner, 0);
    let folded_quote = quote_copy_key(&folded_owner, 0);

    press(&mut rt, &folded_code);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("let folded = true;")
    );
    assert_eq!(element(&rt, &folded_code).label.as_deref(), Some("Copied"));
    assert_eq!(element(&rt, &live_copy).label.as_deref(), Some("Copy code"));

    press(&mut rt, &folded_quote);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("folded quote")
    );
    assert_eq!(element(&rt, &folded_quote).label.as_deref(), Some("Copied"));
    assert_eq!(
        element(&rt, &folded_code).label.as_deref(),
        Some("Copy code")
    );
}

#[test]
fn transcript_remains_a_single_tab_stop_with_code_and_quote_copy_buttons() {
    let markdown = concat!(
        "```rust\n",
        "let a = 1;\n",
        "```\n\n",
        "```diff\n",
        "-a\n",
        "+b\n",
        "```\n\n",
        "> A quoted note.\n",
    );
    let (snapshot, answer) = answer_snapshot(markdown);
    let (mut rt, _replies, _) = reading_under(&snapshot, |_| ());
    rt.set_full_keyboard_access(true);
    rt.frame(0.0);

    let owner = message_key(answer);
    let stop = message_focus_key(&owner);
    let bare = Mods {
        shift: false,
        ctrl: false,
        alt: false,
        cmd: false,
        logo: false,
    };
    let shift = Mods {
        shift: true,
        ..bare
    };

    assert!(element(&rt, "composer").focused);
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: shift,
    });
    rt.frame(0.0);
    assert!(
        element(&rt, &stop).focused,
        "Shift+Tab enters Transcript on the roving message stop, never on a copy button"
    );

    rt.key(KeyEvent {
        key: Key::Tab,
        mods: bare,
    });
    rt.frame(0.0);
    assert!(
        element(&rt, "composer").focused,
        "Tab leaves Transcript back to Composer in a single stop"
    );
}

#[test]
fn intermediate_agent_message_inside_an_open_turn_fold_confirms_and_reverts_copy() {
    use shaman_protocol::{Activity, ActivityId, ActivityStatus};

    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Folded agent message copy");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Run and explain",
    );
    fixtures::act(
        &mut snapshot,
        Activity::Command {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Completed,
            command: "cargo check".to_owned(),
            cwd: None,
            output: "ok".to_owned(),
            output_truncated: false,
            exit_status: Some(0),
            read: None,
        },
    );
    let intermediate = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Progress note:\n\n```rust\nlet mid_turn = 7;\n```\n",
    );
    fixtures::act(
        &mut snapshot,
        Activity::Command {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Completed,
            command: "cargo test".to_owned(),
            cwd: None,
            output: "ok".to_owned(),
            output_truncated: false,
            exit_status: Some(0),
            read: None,
        },
    );
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "All checks passed.",
    );

    let (mut rt, _replies, recorded) = reading_under(&snapshot, |_| ());
    rt.update(|window, _| {
        window.timings.markdown_copy_feedback = Duration::from_millis(200);
    });
    rt.frame(0.0);

    // Open the settled Turn Fold so the intermediate Agent Message is disclosed inside the fold row.
    let fold_marker = marker_key(&UnitKey::TurnFold(turn_id).to_string());
    press(&mut rt, &fold_marker);
    rt.frame(0.5);

    let mid_copy = code_copy_key(&message_key(intermediate), 0);
    assert_eq!(element(&rt, &mid_copy).label.as_deref(), Some("Copy code"));

    press(&mut rt, &mid_copy);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("let mid_turn = 7;")
    );
    assert_eq!(
        element(&rt, &mid_copy).label.as_deref(),
        Some("Copied"),
        "copied state flips even when the Agent Message sits inside a Turn Fold row"
    );

    rt.frame(0.25);
    assert_eq!(
        element(&rt, &mid_copy).label.as_deref(),
        Some("Copy code"),
        "copied state reverts cleanly inside the Turn Fold row"
    );
}
