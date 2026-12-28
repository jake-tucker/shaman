//! Unit and desktop-reader tests for streaming Mermaid rendering, per-diagram source
//! toggling, accessible naming, failure fallbacks, theme changes, reduced motion,
//! and keyboard navigation (issue #1212).

use rune::{Key, KeyEvent, Mods, Runtime};
use rune_kit::mermaid::MermaidError;
use rune_kit::syntax::{Paint, Syntax};
use shaman_client_model::events::SessionEvent;
use shaman_client_model::keys::KeySurface;
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, AppearanceMode, EffectiveSettings, MessageId,
    MessageRole, MessageStatus, ReasoningVisibility, SessionChange, SessionReference,
    SessionRevision, SessionSnapshot, SessionUpdate, TurnStatus,
};

use super::*;
use crate::fixtures;
use crate::run::Desktop;
use crate::testing::{
    Opened, Opening, asked, element, find, hand, land, press, running, settings_as, text_of, within,
};
use crate::theme::{self, Form, Theme};
use crate::transcript::message_focus_key;
use crate::window::Window;

#[path = "export_viewer_tests.rs"]
mod export_viewer_tests;

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

const SHIFT: Mods = Mods {
    shift: true,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

fn open_session_recorded(
    snapshot: &SessionSnapshot,
    os: Form,
    edit: impl FnOnce(&mut EffectiveSettings),
) -> (Runtime<Window>, Replies<Desktop>, crate::os::Recorded) {
    let Opened {
        mut rt, recorded, ..
    } = Opening::new().os(os).open();
    let mut replies = running(&mut rt);
    land(&mut rt, settings_as(edit));
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("window asks for sessions");
    let now = shaman_protocol::SessionTimestamp::now();
    let sessions = vec![fixtures::listed_at(&snapshot.session, &snapshot.title, now)];
    hand(&mut rt, RuntimeEvent::SessionsListed { request, sessions });
    let reference = SessionReference::new(Default::default(), snapshot.session.id);
    press(&mut rt, &crate::sessions::key_of(&reference));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle_frames(&mut rt);
    (rt, replies, recorded)
}

fn open_session(
    snapshot: &SessionSnapshot,
    edit: impl FnOnce(&mut EffectiveSettings),
) -> (Runtime<Window>, Replies<Desktop>) {
    let (rt, replies, _) = open_session_recorded(snapshot, Form::Light, edit);
    (rt, replies)
}

fn open_session_with_os(
    snapshot: &SessionSnapshot,
    os: Form,
    edit: impl FnOnce(&mut EffectiveSettings),
) -> Runtime<Window> {
    let (rt, _, _) = open_session_recorded(snapshot, os, edit);
    rt
}

fn settle_frames(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    settle_frames(rt);
}

fn focused_key(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.focused)
        .and_then(|e| e.key)
}

fn msg_key(id: MessageId) -> String {
    UnitKey::Message(id).to_string()
}

fn act_key(id: ActivityId) -> String {
    UnitKey::Activity(id).to_string()
}

fn figure_in(rt: &Runtime<Window>, container_key: &str) -> rune::runtime::ElementInfo {
    within(rt, container_key)
        .into_iter()
        .find(|e| e.role == "figure")
        .unwrap_or_else(|| panic!("expected a figure inside {container_key:?}"))
}

fn has_card_in(rt: &Runtime<Window>, container_key: &str) -> bool {
    within(rt, container_key)
        .into_iter()
        .any(|e| e.key.as_deref() == Some("card"))
}

fn has_node_in(rt: &Runtime<Window>, container_key: &str, node_key: &str) -> bool {
    within(rt, container_key)
        .into_iter()
        .any(|e| e.key.as_deref() == Some(node_key))
}

// ---- Unit tests ----

#[test]
fn metadata_extracts_type_and_title_across_front_matter_body_and_inline_headers() {
    let fm = "---\ntitle: Request lifecycle\n---\nflowchart TD\n  A --> B\n";
    let meta = metadata(fm);
    assert_eq!(meta.kind, "Flowchart");
    assert_eq!(meta.title.as_deref(), Some("Request lifecycle"));
    assert_eq!(meta.accessible_name(), "Flowchart: Request lifecycle");

    let seq = "sequenceDiagram\n  title Auth handshake\n  Alice->>Bob: Token\n";
    let meta = metadata(seq);
    assert_eq!(meta.kind, "Sequence diagram");
    assert_eq!(meta.title.as_deref(), Some("Auth handshake"));
    assert_eq!(meta.accessible_name(), "Sequence diagram: Auth handshake");

    let pie_inline = "pie showData title Token share\n  \"Prompt\" : 60\n  \"Completion\" : 40\n";
    let meta = metadata(pie_inline);
    assert_eq!(meta.kind, "Pie chart");
    assert_eq!(meta.title.as_deref(), Some("Token share"));
    assert_eq!(meta.accessible_name(), "Pie chart: Token share");

    let c4 = "C4Context\n  Title(Shaman architecture)\n  Person(u, \"Reader\")\n";
    let meta = metadata(c4);
    assert_eq!(meta.kind, "C4 diagram");
    assert_eq!(meta.title.as_deref(), Some("Shaman architecture"));
    assert_eq!(meta.accessible_name(), "C4 diagram: Shaman architecture");

    let acc = "stateDiagram-v2\n  accTitle: Connection states\n  [*] --> Connected\n";
    let meta = metadata(acc);
    assert_eq!(meta.kind, "State diagram");
    assert_eq!(meta.title.as_deref(), Some("Connection states"));

    let untitled = "%% leading comment\nerDiagram\n  USER ||--o{ SESSION : owns\n";
    let meta = metadata(untitled);
    assert_eq!(meta.kind, "Entity relationship diagram");
    assert_eq!(meta.title, None);
    assert_eq!(meta.accessible_name(), "Entity relationship diagram");

    let unknown = "kanban\n  Todo\n";
    let meta = metadata(unknown);
    assert_eq!(meta.kind, "Mermaid diagram");
    assert_eq!(meta.accessible_name(), "Mermaid diagram");
}

#[test]
fn short_reason_gives_concise_explanations_for_each_failure_kind() {
    assert_eq!(
        short_reason(&MermaidError::Empty),
        "Diagram source is empty"
    );
    assert_eq!(
        short_reason(&MermaidError::UnsupportedDiagram {
            header: "kanban".into()
        }),
        "Unsupported diagram type: kanban"
    );
    assert_eq!(
        short_reason(&MermaidError::ItemLimitExceeded {
            diagram: "flowchart".into(),
            limit: 400,
            kind: "items",
        }),
        "Diagram exceeds limit of 400 items"
    );
    assert_eq!(
        short_reason(&MermaidError::DepthLimitExceeded {
            diagram: "flowchart".into(),
            limit: 8,
        }),
        "Diagram exceeds maximum nesting depth (8)"
    );
    assert_eq!(
        short_reason(&MermaidError::LayoutLimitExceeded {
            diagram: "flowchart".into(),
        }),
        "Diagram exceeds layout complexity limit"
    );
    assert_eq!(
        short_reason(&MermaidError::NoItems {
            diagram: "flowchart".into(),
            line: Some(3),
            statement: Some("oops".into()),
        }),
        "Could not parse diagram (line 3)"
    );
    assert_eq!(
        short_reason(&MermaidError::InternalError),
        "Could not render diagram"
    );
}

#[test]
fn highlight_mermaid_colours_headers_keywords_arrows_strings_and_comments() {
    let src = "%% routing flow\nflowchart TD\n  subgraph API\n    A[\"Start\"] --> B[42]\n  end\n";
    let spans = highlight_mermaid(src);
    let token_at = |needle: &str| {
        let start = src.find(needle).expect("needle present");
        let end = start + needle.len();
        spans
            .iter()
            .find(|(r, _)| r.start == start && r.end == end)
            .map(|(_, p)| *p)
    };
    assert_eq!(
        token_at("%% routing flow"),
        Some(Paint::Kind(Syntax::Comment))
    );
    assert_eq!(token_at("flowchart"), Some(Paint::Kind(Syntax::Type)));
    assert_eq!(token_at("TD"), Some(Paint::Kind(Syntax::Keyword)));
    assert_eq!(token_at("subgraph"), Some(Paint::Kind(Syntax::Keyword)));
    assert_eq!(token_at("\"Start\""), Some(Paint::Kind(Syntax::String)));
    assert_eq!(token_at("-->"), Some(Paint::Kind(Syntax::Operator)));
    assert_eq!(token_at("42"), Some(Paint::Kind(Syntax::Number)));
    assert_eq!(token_at("end"), Some(Paint::Kind(Syntax::Keyword)));
}

#[test]
fn mermaid_fences_matches_rune_source_indexing_excluding_diffs() {
    let md = "\
```rust
fn main() {}
```

```diff
-old
+new
```

```mermaid
flowchart TD
  A --> B
```

    indented_code()

```mermaid
sequenceDiagram
  A->>B: hi
";
    let fences = mermaid_fences(md);
    assert_eq!(fences.len(), 2);
    // Index 0 is rust, diff is skipped by rune-kit's next_source, so first mermaid is 1.
    assert_eq!(fences[0].index, 1);
    assert!(!fences[0].open);
    assert!(fences[0].source.contains("A --> B"));
    // Index 2 is the indented code block, so second (open) mermaid is 3.
    assert_eq!(fences[1].index, 3);
    assert!(fences[1].open);
    assert!(fences[1].source.contains("A->>B: hi"));
}

#[test]
fn metadata_ignores_title_false_positives_and_prefers_acc_title() {
    // Class members inside a class block must not be mistaken for a diagram title.
    let class_member = "classDiagram\n  class Doc {\n    title: String\n  }\n";
    let meta = metadata(class_member);
    assert_eq!(meta.kind, "Class diagram");
    assert_eq!(meta.title, None);
    assert_eq!(meta.accessible_name(), "Class diagram");

    // Mindmap lines are nodes, not `title` statements.
    let mindmap_node = "mindmap\n  root((Docs))\n    title page\n";
    let meta = metadata(mindmap_node);
    assert_eq!(meta.kind, "Mind map");
    assert_eq!(meta.title, None);
    assert_eq!(meta.accessible_name(), "Mind map");

    // Flowchart edges starting with a node named `title` must not become a title.
    let flowchart_edge = "flowchart TD\n  title --> B\n";
    let meta = metadata(flowchart_edge);
    assert_eq!(meta.kind, "Flowchart");
    assert_eq!(meta.title, None);
    assert_eq!(meta.accessible_name(), "Flowchart");

    // State descriptions and transitions starting with `title` must not become a title.
    let state_desc = "stateDiagram-v2\n  title : state description\n  title --> Done\n";
    let meta = metadata(state_desc);
    assert_eq!(meta.kind, "State diagram");
    assert_eq!(meta.title, None);
    assert_eq!(meta.accessible_name(), "State diagram");

    // Sequence diagrams accept `title: <text>` syntax.
    let seq_colon = "sequenceDiagram\n  title: Auth handshake\n  Alice->>Bob: Token\n";
    let meta = metadata(seq_colon);
    assert_eq!(meta.kind, "Sequence diagram");
    assert_eq!(meta.title.as_deref(), Some("Auth handshake"));

    // `accTitle` takes precedence over both visible body `title` and YAML front matter `title`.
    let acc_over_body =
        "flowchart TD\n  title Visible title\n  accTitle: Accessible title\n  A --> B\n";
    let meta = metadata(acc_over_body);
    assert_eq!(meta.title.as_deref(), Some("Accessible title"));
    assert_eq!(meta.accessible_name(), "Flowchart: Accessible title");

    let acc_over_fm = "---\ntitle: Front matter title\n---\nflowchart TD\n  accTitle: Accessible title\n  A --> B\n";
    let meta = metadata(acc_over_fm);
    assert_eq!(meta.title.as_deref(), Some("Accessible title"));
}

#[test]
fn classify_fence_unifies_drawn_held_and_failed_states() {
    let styles = theme::styles(Theme::NEUTRAL, Form::Dark);
    assert_eq!(
        classify_fence(
            "flowchart TD\n  A --> B",
            false,
            true,
            false,
            &styles.markdown
        ),
        FenceOutcome::Drawn
    );
    // Open streaming fence with recognized header waits (held) until complete items arrive.
    assert_eq!(
        classify_fence("flowchart TD", true, true, true, &styles.markdown),
        FenceOutcome::Held
    );
    // Once settled, an open fence with only a header fails instead of holding.
    assert!(matches!(
        classify_fence("flowchart TD", true, true, false, &styles.markdown),
        FenceOutcome::Failed(_)
    ));
    // An unclosed fence draws only its complete lines (`flowchart LR`) while it streams, so it waits.
    assert_eq!(
        classify_fence(
            "flowchart LR\n  A --> B",
            true,
            false,
            true,
            &styles.markdown
        ),
        FenceOutcome::Held
    );
    // Once settled, its last line is all there will be, so it draws with the rest.
    assert_eq!(
        classify_fence(
            "flowchart LR\n  A --> B",
            true,
            false,
            false,
            &styles.markdown
        ),
        FenceOutcome::Drawn
    );
    assert_eq!(
        classify_fence(
            "flowchart LR\n  A --> B\n  B --> C",
            true,
            false,
            false,
            &styles.markdown
        ),
        FenceOutcome::Drawn
    );
    // Unsupported diagram fails immediately even while streaming.
    assert!(matches!(
        classify_fence("kanban\n  Todo", true, true, true, &styles.markdown),
        FenceOutcome::Failed(reason) if reason == "Unsupported diagram type: kanban"
    ));
    // Oversized diagram exceeds Rune's default 400-item limit in both streaming and settled states.
    let mut big = String::from("flowchart TD\n");
    for i in 0..410 {
        big.push_str(&format!("  N{i} --> N{}\n", i + 1));
    }
    assert!(matches!(
        classify_fence(&big, false, true, false, &styles.markdown),
        FenceOutcome::Failed(reason) if reason.contains("400")
    ));
    assert!(matches!(
        classify_fence(&big, true, true, true, &styles.markdown),
        FenceOutcome::Failed(reason) if reason.contains("400")
    ));
}

// ---- Desktop reader integration tests (headless Runtime<Window>) ----

#[test]
fn streamed_mermaid_renders_grows_recovers_source_mid_stream_and_settles_with_original_markdown() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Streaming diagram");
    let turn = fixtures::turn(TurnStatus::Active);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Draw the request flow",
    );
    let initial = "Here is the flow:\n\n```mermaid\n---\ntitle: Request flow\n---\nflowchart LR\n  A[Client] --> B[Server]\n";
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        initial,
    );

    let (mut rt, _) = open_session(&snapshot, |_| ());
    let row = msg_key(msg_id);
    let d_key = diagram_key(&row, 0);
    let t_key = toggle_key(&row, 0);
    let s_key = source_key(&row, 0);

    // 1. Streaming open fence renders natively once complete lines arrive.
    assert!(find(&rt, &d_key).is_some(), "diagram container drawn");
    assert!(has_card_in(&rt, &d_key), "native diagram card drawn");
    assert!(has_node_in(&rt, &d_key, "n:A"), "node A drawn");
    assert!(has_node_in(&rt, &d_key, "n:B"), "node B drawn");
    assert!(
        find(&rt, &reason_key(&row, 0)).is_none(),
        "no failure reason on valid streaming diagram"
    );
    let fig = figure_in(&rt, &d_key);
    assert_eq!(fig.label.as_deref(), Some("Flowchart: Request flow"));

    // 2. Append an incomplete trailing line and toggle to source DURING streaming.
    let partial_delta = "  B --> C[Store";
    let mut rev = snapshot.revision.0 + 1;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(rev),
            changes: vec![SessionChange::MessageContentAppended {
                message_id: msg_id,
                content: partial_delta.to_owned(),
            }],
        })),
    );
    settle_frames(&mut rt);
    assert!(
        !has_node_in(&rt, &d_key, "n:C"),
        "incomplete line is not drawn yet"
    );

    press(&mut rt, &t_key);
    settle_frames(&mut rt);
    assert!(
        find(&rt, &s_key).is_some(),
        "source view visible during streaming"
    );
    let shown_source = text_of(&rt, &s_key);
    assert!(
        shown_source.contains("A[Client] --> B[Server]") && shown_source.contains("C[Store"),
        "source toggle during streaming recovers complete and in-progress lines: {shown_source:?}"
    );
    let source_fig = figure_in(&rt, &d_key);
    assert_eq!(
        source_fig.label.as_deref(),
        Some("Flowchart: Request flow"),
        "toggled source view keeps diagram accessible name"
    );
    assert!(
        text_of(&rt, &d_key).contains("Flowchart · source"),
        "toggled caption uses lowercase after middle dot"
    );

    // 3. Toggle back to diagram, finish the line and close the fence, then settle the message.
    press(&mut rt, &t_key);
    settle_frames(&mut rt);
    assert!(has_card_in(&rt, &d_key), "toggled back to diagram");

    let rest = "]\n```\n";
    rev += 1;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(rev),
            changes: vec![
                SessionChange::MessageContentAppended {
                    message_id: msg_id,
                    content: rest.to_owned(),
                },
                SessionChange::MessageCompleted { message_id: msg_id },
            ],
        })),
    );
    settle_frames(&mut rt);
    assert!(
        has_node_in(&rt, &d_key, "n:C"),
        "settled diagram includes final node C"
    );

    // 4. Persisted representation in model remains exact raw Markdown.
    let expected_raw = format!("{initial}{partial_delta}{rest}");
    let persisted = rt
        .state
        .model
        .open()
        .snapshot()
        .unwrap()
        .messages
        .iter()
        .find(|m| m.id == msg_id)
        .unwrap()
        .content
        .clone();
    assert_eq!(persisted, expected_raw);
}

#[test]
fn settled_diagrams_render_in_messages_and_reasoning_with_independent_per_diagram_toggles() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Per-diagram toggles");
    let turn = fixtures::turn(TurnStatus::Active);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Explain the plan",
    );
    let reasoning_id = fixtures::act(
        &mut snapshot,
        Activity::Reasoning {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Completed,
            title: Some("Sketching auth".to_owned()),
            content:
                "```mermaid\nsequenceDiagram\n  title Auth check\n  Client->>Server: Verify\n```\n"
                    .to_owned(),
            content_truncated: false,
            duration_ms: Some(1200),
        },
    );
    let plan_md = "\
## Plan

```mermaid
flowchart TD
  title Deployment plan
  Build --> Test
  not_a_real_mermaid_statement ???
```

```mermaid
pie title Latency split
  \"Parse\" : 30
  \"Layout\" : 70
```
";
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        plan_md,
    );

    let (mut rt, _) = open_session(&snapshot, |s| {
        s.transcript.reasoning_visibility = ReasoningVisibility::Shown;
        s.transcript.compact_progress = false;
    });

    // Reasoning block draws its Mermaid diagram and has its own source toggle.
    let r_key = act_key(reasoning_id);
    let r_diag = diagram_key(&r_key, 0);
    assert!(
        has_card_in(&rt, &r_diag),
        "reasoning block renders Mermaid diagram"
    );
    assert_eq!(
        figure_in(&rt, &r_diag).label.as_deref(),
        Some("Sequence diagram: Auth check")
    );
    let r_toggle = toggle_key(&r_key, 0);
    rt.update({
        let key = r_toggle.clone();
        move |_, tx| tx.scroll_into_view(key)
    });
    settle_frames(&mut rt);
    press(&mut rt, &r_toggle);
    settle_frames(&mut rt);
    assert!(
        text_of(&rt, &source_key(&r_key, 0)).contains("Client->>Server: Verify"),
        "reasoning diagram toggles to source"
    );

    // Scroll back to the agent plan message and verify BOTH diagrams render by default.
    let m_key = msg_key(msg_id);
    let d0 = diagram_key(&m_key, 0);
    let d1 = diagram_key(&m_key, 1);
    rt.update({
        let key = toggle_key(&m_key, 0);
        move |_, tx| tx.scroll_into_view(key)
    });
    settle_frames(&mut rt);
    assert!(
        has_card_in(&rt, &d0),
        "partial-parse diagram renders by default"
    );
    assert!(has_card_in(&rt, &d1), "second diagram renders by default");
    assert_eq!(
        figure_in(&rt, &d0).label.as_deref(),
        Some("Flowchart: Deployment plan")
    );
    assert_eq!(
        figure_in(&rt, &d1).label.as_deref(),
        Some("Pie chart: Latency split")
    );

    // Toggling diagram 0 shows its full source (including the skipped line) while leaving diagram 1 rendered.
    press(&mut rt, &toggle_key(&m_key, 0));
    settle_frames(&mut rt);
    assert!(!has_card_in(&rt, &d0), "diagram 0 switched to source");
    assert!(
        has_card_in(&rt, &d1),
        "diagram 1 remains rendered (per-diagram toggle, no global switch)"
    );
    let partial_src = text_of(&rt, &source_key(&m_key, 0));
    assert!(
        partial_src.contains("not_a_real_mermaid_statement ???"),
        "partial parse keeps skipped source accessible: {partial_src:?}"
    );
}

#[test]
fn unsupported_oversized_deep_and_invalid_diagrams_fall_back_to_source_with_short_reason() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Mermaid fallbacks");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Test fallbacks",
    );

    let mut oversized = String::from("flowchart TD\n");
    for i in 0..410 {
        oversized.push_str(&format!("  N{i} --> N{}\n", i + 1));
    }

    let mut deep = String::from("flowchart TD\n");
    for i in 0..10 {
        deep.push_str(&format!("  subgraph G{i}\n"));
    }
    deep.push_str("  A --> B\n");
    for _ in 0..10 {
        deep.push_str("  end\n");
    }

    let content = format!(
        "\
```mermaid
kanban
  Todo
```

```mermaid
{oversized}```

```mermaid
{deep}```

```mermaid
flowchart TD
  @@@invalid@@@
```
"
    );
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &content,
    );

    let (rt, _) = open_session(&snapshot, |_| ());
    let row = msg_key(msg_id);

    // 0: Unsupported diagram type
    let d0 = diagram_key(&row, 0);
    assert!(
        !has_card_in(&rt, &d0),
        "unsupported diagram does not draw card"
    );
    assert!(
        find(&rt, &toggle_key(&row, 0)).is_none(),
        "no diagram toggle on failed fallback"
    );
    assert_eq!(
        text_of(&rt, &reason_key(&row, 0)),
        "Unsupported diagram type: kanban"
    );
    assert!(text_of(&rt, &source_key(&row, 0)).contains("kanban"));

    // 1: Oversized diagram (>400 default limit)
    let d1 = diagram_key(&row, 1);
    assert!(!has_card_in(&rt, &d1), "oversized diagram falls back");
    let r1 = text_of(&rt, &reason_key(&row, 1));
    assert!(
        r1.contains("400"),
        "oversized reason names default 400 limit: {r1:?}"
    );
    assert!(text_of(&rt, &source_key(&row, 1)).contains("N0 --> N1"));

    // 2: Nesting depth exceeded (>8 default limit)
    let d2 = diagram_key(&row, 2);
    assert!(!has_card_in(&rt, &d2), "over-nested diagram falls back");
    let r2 = text_of(&rt, &reason_key(&row, 2));
    assert!(r2.contains('8'), "depth reason names limit 8: {r2:?}");
    assert!(text_of(&rt, &source_key(&row, 2)).contains("subgraph G0"));

    // 3: Invalid syntax with no valid items
    let d3 = diagram_key(&row, 3);
    assert!(!has_card_in(&rt, &d3), "invalid diagram falls back");
    let r3 = text_of(&rt, &reason_key(&row, 3));
    assert!(
        r3.contains("line 2"),
        "parse failure reason names failing line: {r3:?}"
    );
    assert!(text_of(&rt, &source_key(&row, 3)).contains("@@@invalid@@@"));
}

#[test]
fn prompt_text_raw_tool_output_and_source_viewers_leave_mermaid_fences_unchanged() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Non-Markdown surfaces");
    let turn = fixtures::turn(TurnStatus::Active);
    let turn_id = turn.id;
    snapshot.turns.push(turn);

    let fence = "```mermaid\nflowchart TD\n  A --> B\n```";
    let user_msg = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        &format!("Prompt fence:\n{fence}"),
    );

    let mut cmd = fixtures::command(turn_id, "cat diagram.mmd", ActivityStatus::Completed);
    if let Activity::Command { output, .. } = &mut cmd {
        *output = format!("{fence}\n");
    }
    let cmd_id = fixtures::act(&mut snapshot, cmd);

    let read = fixtures::read(
        turn_id,
        "docs/arch.md",
        &format!("# Architecture\n\n{fence}\n"),
    );
    let read_id = fixtures::act(&mut snapshot, read);

    let (mut rt, _) = open_session(&snapshot, |s| {
        s.transcript.groups = shaman_protocol::GroupPosture::Expanded;
        s.transcript.compact_progress = false;
    });

    // Prompt bubble stays plain text (no Mermaid container or card).
    let u_key = msg_key(user_msg);
    assert!(find(&rt, &diagram_key(&u_key, 0)).is_none());
    assert!(
        text_of(&rt, &u_key).contains("```mermaid"),
        "prompt keeps raw fence text"
    );

    // Open both the raw Command output and the FileRead source viewer.
    let c_key = act_key(cmd_id);
    press(&mut rt, &crate::transcript::line_key(&c_key));
    let r_key = act_key(read_id);
    press(&mut rt, &crate::transcript::line_key(&r_key));
    settle_frames(&mut rt);

    assert!(
        find(&rt, &diagram_key(&c_key, 0)).is_none(),
        "raw command output does not render Mermaid"
    );
    assert!(
        text_of(&rt, &crate::transcript::opened_key(&c_key)).contains("```mermaid"),
        "raw command output preserves fence text"
    );
    assert!(
        find(&rt, &diagram_key(&r_key, 0)).is_none(),
        "source viewer file read does not render Mermaid"
    );
    assert!(
        text_of(&rt, &crate::transcript::opened_key(&r_key)).contains("```mermaid"),
        "source viewer preserves fence text"
    );
}

#[test]
fn theme_change_recolours_rendered_mermaid_diagram_card() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Theme switch");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Show diagram",
    );
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "```mermaid\nflowchart TD\n  A[Start] --> B[End]\n```\n",
    );

    let mut rt = open_session_with_os(&snapshot, Form::Light, |s| {
        s.appearance.mode = AppearanceMode::Light;
    });
    let d_key = diagram_key(&msg_key(msg_id), 0);
    let light_fill = figure_in(&rt, &d_key).fill;

    land(
        &mut rt,
        settings_as(|s| s.appearance.mode = AppearanceMode::Dark),
    );
    settle_frames(&mut rt);
    let dark_fill = figure_in(&rt, &d_key).fill;

    assert_ne!(
        light_fill, dark_fill,
        "diagram card surface colour updates when switching light to dark"
    );
}

#[test]
fn reduced_motion_suppresses_scale_and_layout_travel_on_streamed_mermaid_nodes() {
    let make_snapshot = || {
        let session = fixtures::session();
        let mut snapshot = fixtures::snapshot(&session, "Reduced motion");
        let turn = fixtures::turn(TurnStatus::Active);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        fixtures::say(
            &mut snapshot,
            turn_id,
            MessageRole::User,
            MessageStatus::Completed,
            "Stream diagram",
        );
        let msg_id = fixtures::say(
            &mut snapshot,
            turn_id,
            MessageRole::Agent,
            MessageStatus::Streaming,
            "```mermaid\nflowchart LR\n  A[One] --> B[Two]\n",
        );
        (session.id, snapshot, msg_id)
    };

    // Normal motion: newly streamed node scales in (`scale < 1.0`).
    let (session_id, snapshot, msg_id) = make_snapshot();
    let (mut normal, _) = open_session(&snapshot, |_| ());
    normal.set_system_reduced_motion(false);
    settle_frames(&mut normal);
    hand(
        &mut normal,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id,
            revision: SessionRevision(snapshot.revision.0 + 1),
            changes: vec![SessionChange::MessageContentAppended {
                message_id: msg_id,
                content: "  B --> C[Three]\n".to_owned(),
            }],
        })),
    );
    normal.frame(1.0 / 60.0);
    let d_key_normal = diagram_key(&msg_key(msg_id), 0);
    let normal_c = within(&normal, &d_key_normal)
        .into_iter()
        .find(|e| e.key.as_deref() == Some("n:C"))
        .expect("newly streamed node C is mounted under normal motion");
    assert!(
        normal_c.scale < 1.0,
        "under normal motion, streamed node scales in from < 1.0: {}",
        normal_c.scale
    );

    // Reduced motion: Rune suppresses scale and layout glide (`scale == 1.0`, `rect == target`).
    let (session_id, snapshot, msg_id) = make_snapshot();
    let (mut reduced, _) = open_session(&snapshot, |_| ());
    reduced.set_system_reduced_motion(true);
    settle_frames(&mut reduced);
    hand(
        &mut reduced,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id,
            revision: SessionRevision(snapshot.revision.0 + 1),
            changes: vec![SessionChange::MessageContentAppended {
                message_id: msg_id,
                content: "  B --> C[Three]\n".to_owned(),
            }],
        })),
    );
    reduced.frame(1.0 / 60.0);
    let d_key_reduced = diagram_key(&msg_key(msg_id), 0);
    let reduced_c_first = within(&reduced, &d_key_reduced)
        .into_iter()
        .find(|e| e.key.as_deref() == Some("n:C"))
        .expect("newly streamed node C is mounted under reduced motion");
    let reduced_a_first = within(&reduced, &d_key_reduced)
        .into_iter()
        .find(|e| e.key.as_deref() == Some("n:A"))
        .expect("existing node A is mounted under reduced motion");
    assert_eq!(
        reduced_c_first.scale, 1.0,
        "under reduced motion, streamed diagram nodes do not scale in"
    );
    settle_frames(&mut reduced);
    let reduced_c_settled = within(&reduced, &d_key_reduced)
        .into_iter()
        .find(|e| e.key.as_deref() == Some("n:C"))
        .expect("settled node C");
    let reduced_a_settled = within(&reduced, &d_key_reduced)
        .into_iter()
        .find(|e| e.key.as_deref() == Some("n:A"))
        .expect("settled node A");
    assert_eq!(
        reduced_c_first.rect, reduced_c_settled.rect,
        "under reduced motion, streamed diagram nodes land at their final rect on frame 1"
    );
    assert_eq!(
        reduced_a_first.rect, reduced_a_settled.rect,
        "under reduced motion, existing diagram nodes reposition without glide"
    );
}

#[test]
fn keyboard_nav_toggles_individual_mermaid_diagrams_and_keeps_transcript_one_tab_stop() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Keyboard mermaid");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Two diagrams",
    );
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "See [docs](https://example.com/docs).\n\n```mermaid\nflowchart TD\n  title First\n  A --> B\n```\n\n```mermaid\nsequenceDiagram\n  title Second\n  U->>S: Ping\n```\n",
    );

    let (mut rt, _) = open_session(&snapshot, |_| ());
    rt.set_full_keyboard_access(true);
    settle_frames(&mut rt);

    let row = msg_key(msg_id);
    let msg_stop = message_focus_key(&row);
    let d0 = diagram_key(&row, 0);
    let d1 = diagram_key(&row, 1);
    let t0 = toggle_key(&row, 0);
    let t1 = toggle_key(&row, 1);

    // 1. Shift+Tab from composer lands on the message's roving stop, and Tab returns to composer in one stop.
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(focused_key(&rt).as_deref(), Some(msg_stop.as_str()));
    assert_eq!(rt.state.model.key_surface(), KeySurface::Transcript);

    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("composer"),
        "Transcript stays a single Tab stop even with Mermaid toggle buttons inside"
    );

    // 2. Re-enter Transcript, step down onto diagram 0's toggle button, toggle with Space and Return.
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(focused_key(&rt).as_deref(), Some(msg_stop.as_str()));

    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(t0.as_str()));
    let toggle_el = element(&rt, &t0);
    assert_eq!(toggle_el.role, "button");
    assert_eq!(
        toggle_el.label.as_deref(),
        Some("Show source, Flowchart: First")
    );

    // Space switches diagram 0 to source (once, no double toggle) and leaves diagram 1 rendered.
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    assert!(!has_card_in(&rt, &d0), "Space switched diagram 0 to source");
    assert!(find(&rt, &source_key(&row, 0)).is_some());
    assert!(has_card_in(&rt, &d1), "diagram 1 unaffected");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(t0.as_str()),
        "focus stays on the toggle button after Space"
    );
    assert_eq!(
        element(&rt, &t0).label.as_deref(),
        Some("Show diagram, Flowchart: First")
    );

    // Return switches diagram 0 back to rendered diagram (once, no double toggle).
    send_key(&mut rt, Key::Enter, BARE);
    assert!(
        has_card_in(&rt, &d0),
        "Return switched diagram 0 back to diagram"
    );
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(t0.as_str()),
        "focus stays on the toggle button after Return"
    );

    // Down moves to diagram 1's toggle button; Space toggles diagram 1 independently.
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(t1.as_str()));
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    assert!(has_card_in(&rt, &d0), "diagram 0 stays rendered");
    assert!(!has_card_in(&rt, &d1), "diagram 1 switched to source");
    assert!(text_of(&rt, &source_key(&row, 1)).contains("U->>S: Ping"));
}

#[test]
fn settled_unclosed_fence_matches_rune_open_fence_rule_and_keeps_source_trimming_consistent() {
    let styles = theme::styles(Theme::NEUTRAL, Form::Dark);
    let open_agent = |content: &str| {
        let session = fixtures::session();
        let mut snapshot = fixtures::snapshot(&session, "Settled fence");
        let turn = fixtures::turn(TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        fixtures::say(
            &mut snapshot,
            turn_id,
            MessageRole::User,
            MessageStatus::Completed,
            "Draw diagram",
        );
        let msg_id = fixtures::say(
            &mut snapshot,
            turn_id,
            MessageRole::Agent,
            MessageStatus::Completed,
            content,
        );
        let (rt, _) = open_session(&snapshot, |_| ());
        (rt, msg_key(msg_id))
    };

    // 1. Settled unclosed fence whose only item has no line ending (e.g. interrupted turn): Rune draws every line it
    // was left with, and toggling shows the same source.
    let interrupted_md = "```mermaid\nflowchart LR\n  A --> B";
    assert_eq!(
        diagram_keyboard_stops(interrupted_md, false, &styles.markdown),
        vec![DiagramKeyboardStop::Rendered { index: 0 }],
        "keyboard stop discovery agrees with what is drawn for a settled unclosed fence"
    );
    let (mut rt, row) = open_agent(interrupted_md);
    let d_key = diagram_key(&row, 0);
    assert!(has_card_in(&rt, &d_key));
    assert!(has_node_in(&rt, &d_key, "n:B"));
    press(&mut rt, &toggle_key(&row, 0));
    settle_frames(&mut rt);
    assert_eq!(
        text_of(&rt, &source_key(&row, 0)),
        "flowchart LR\n  A --> B"
    );

    // 2. Settled unclosed fence left with nothing but its header: there is nothing to draw, so it routes through our
    // framed fallback with a keyboard-reachable Copy source stop.
    let header_md = "```mermaid\nflowchart LR";
    assert_eq!(
        diagram_keyboard_stops(header_md, false, &styles.markdown),
        vec![DiagramKeyboardStop::Fallback {
            index: 0,
            source: "flowchart LR".to_owned(),
        }],
        "keyboard stop discovery agrees with fallback for a settled header"
    );
    let (rt, row) = open_agent(header_md);
    assert!(!has_card_in(&rt, &diagram_key(&row, 0)));
    assert!(find(&rt, &toggle_key(&row, 0)).is_none());
    assert!(find(&rt, &reason_key(&row, 0)).is_some());
    assert_eq!(text_of(&rt, &source_key(&row, 0)), "flowchart LR");

    // 3. Closed valid diagram toggled to source vs closed invalid fallback diagram:
    // both strip the fence's trailing newline identically (no trailing blank line mismatch).
    let (mut rt, row) = open_agent("```mermaid\nflowchart LR\n  X --> Y\n```\n");
    press(&mut rt, &toggle_key(&row, 0));
    settle_frames(&mut rt);
    let valid_source = text_of(&rt, &source_key(&row, 0));
    assert_eq!(valid_source, "flowchart LR\n  X --> Y");

    let (rt, row) = open_agent("```mermaid\nkanban\n  Todo\n```\n");
    let invalid_source = text_of(&rt, &source_key(&row, 0));
    assert_eq!(invalid_source, "kanban\n  Todo");
    assert!(!valid_source.ends_with('\n') && !invalid_source.ends_with('\n'));
}

#[test]
fn shared_mermaid_corpus_verifies_desktop_rune_subset_labels_and_fallbacks() {
    use shaman_client_model::mermaid::corpus;

    let styles = theme::styles(Theme::NEUTRAL, Form::Light);

    // 1. Every portable valid AND desktop-extended diagram must render cleanly
    // through Rune's native renderer and preserve every common semantic label
    // (without demanding identical layout to TUI mmdflux).
    for case in corpus::PORTABLE_VALID
        .iter()
        .chain(corpus::DESKTOP_EXTENDED.iter())
    {
        let svg = export::render_svg(case.source, &styles.markdown).unwrap_or_else(|err| {
            panic!(
                "desktop Rune must render corpus case {} ({:?}): {err}",
                case.id, case.category
            )
        });
        assert!(
            svg.contains("<svg"),
            "corpus case {} produced non-SVG output",
            case.id
        );
        let meta = metadata(case.source);
        assert_eq!(meta.kind, case.expected_kind, "case {}", case.id);
        assert_eq!(
            meta.title.as_deref(),
            case.expected_title,
            "case {}",
            case.id
        );
        for label in case.semantic_labels {
            assert!(
                svg.contains(label),
                "desktop Rune SVG for corpus case {} missing semantic label {label:?}",
                case.id
            );
        }
    }

    // 2. Partial cases: styled flowchart and lenient unrecognized-statement
    // flowchart both render their valid semantic labels and keep Show source
    // accessible; unclosed streaming prefix draws complete lines progressively.
    for case in corpus::PARTIAL {
        match case.id {
            "partial_styled_flowchart" | "partial_unrecognized_statement" => {
                let svg = export::render_svg(case.source, &styles.markdown).unwrap_or_else(|err| {
                    panic!("desktop Rune should leniently render {}: {err}", case.id)
                });
                for label in case.semantic_labels {
                    assert!(
                        svg.contains(label),
                        "desktop Rune partial case {} missing label {label:?}",
                        case.id
                    );
                }
                let md = format!("```mermaid\n{}\n```", case.source);
                assert_eq!(
                    diagram_keyboard_stops(&md, false, &styles.markdown),
                    vec![DiagramKeyboardStop::Rendered { index: 0 }],
                    "partial case {} must still offer Show source toggle",
                    case.id
                );
            }
            "partial_unclosed_stream_prefix" => {
                let md = format!("```mermaid\n{}", case.source);
                assert_eq!(
                    diagram_keyboard_stops(&md, true, &styles.markdown),
                    vec![DiagramKeyboardStop::Rendered { index: 0 }],
                    "streaming unclosed prefix should draw complete lines"
                );
                let completed_lines = case
                    .source
                    .rfind('\n')
                    .map_or("", |idx| &case.source[..idx]);
                let svg = export::render_svg(completed_lines, &styles.markdown)
                    .expect("complete prefix lines render");
                for label in case.semantic_labels {
                    assert!(
                        svg.contains(label),
                        "streaming prefix missing label {label:?}"
                    );
                }
            }
            other => panic!("unhandled partial corpus case: {other}"),
        }
    }

    // 3. Unsupported cases must fail cleanly with a short reader-facing reason
    // and route to the highlighted source fallback.
    for case in corpus::UNSUPPORTED {
        let err = rune_kit::mermaid::try_render(case.source, &styles.markdown)
            .err()
            .unwrap_or_else(|| {
                panic!(
                    "unsupported corpus case {} must fail on desktop Rune",
                    case.id
                )
            });
        let reason = short_reason(&err);
        assert!(
            !reason.is_empty(),
            "unsupported case {} must produce a short reason",
            case.id
        );
        let md = format!("```mermaid\n{}\n```", case.source);
        assert!(
            matches!(
                diagram_keyboard_stops(&md, false, &styles.markdown).as_slice(),
                [DiagramKeyboardStop::Fallback { index: 0, .. }]
            ),
            "unsupported case {} must classify as Fallback",
            case.id
        );
    }

    // 4. Oversized cases: wide LR flow still renders natively on desktop (vector
    // scaling + Expand), while >400 items and >8 nested subgraphs exceed Rune's
    // default complexity bounds and fall back cleanly with short reasons.
    for case in corpus::OVERSIZED {
        let svg = export::render_svg(case.source, &styles.markdown).unwrap_or_else(|err| {
            panic!(
                "wide LR flow {} must render on desktop Rune: {err}",
                case.id
            )
        });
        for label in case.semantic_labels {
            assert!(
                svg.contains(label),
                "wide LR flow {} missing label {label:?} on desktop",
                case.id
            );
        }
    }

    let too_many_items = corpus::oversized_item_limit_flowchart();
    let item_err = rune_kit::mermaid::try_render(&too_many_items, &styles.markdown)
        .err()
        .expect(">400 items must hit Rune default item limit");
    assert!(
        matches!(item_err, MermaidError::ItemLimitExceeded { limit: 400, .. }),
        "expected ItemLimitExceeded(400), got: {item_err:?}"
    );
    assert!(
        short_reason(&item_err).contains("400"),
        "short reason must explain item limit: {}",
        short_reason(&item_err)
    );

    let too_deep = corpus::oversized_nesting_depth_flowchart();
    let depth_err = rune_kit::mermaid::try_render(&too_deep, &styles.markdown)
        .err()
        .expect(">8 nested subgraphs must hit Rune default depth limit");
    assert!(
        matches!(depth_err, MermaidError::DepthLimitExceeded { limit: 8, .. }),
        "expected DepthLimitExceeded(8), got: {depth_err:?}"
    );
    assert!(
        short_reason(&depth_err).contains("8"),
        "short reason must explain depth limit: {}",
        short_reason(&depth_err)
    );

    let too_many_bytes = corpus::oversized_source_bytes_flowchart();
    let bytes_err = rune_kit::mermaid::try_render(&too_many_bytes, &styles.markdown)
        .err()
        .expect(">64 KiB flowchart (>400 items) must hit Rune default item limit");
    assert!(
        matches!(
            bytes_err,
            MermaidError::ItemLimitExceeded { limit: 400, .. }
        ),
        "expected ItemLimitExceeded(400) on >64 KiB flowchart, got: {bytes_err:?}"
    );
    assert!(
        short_reason(&bytes_err).contains("400"),
        "short reason must explain item limit: {}",
        short_reason(&bytes_err)
    );
}

#[test]
fn a_diagrams_buttons_stay_in_its_card_however_narrow_and_beside_its_caption_where_there_is_room() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Narrow diagram");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let message = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "```mermaid\nsequenceDiagram\n  A->>B: Hello\n```\n",
    );
    let (mut rt, _) = open_session(&snapshot, |_| ());
    let row = msg_key(message);
    let first = toggle_key(&row, 0);
    let last = save_png_key(&row, 0);
    let top = |rt: &Runtime<Window>, key: &str| crate::testing::rect(rt, key).y;
    assert_eq!(top(&rt, &first), top(&rt, &last));
    press(&mut rt, &first);
    settle_frames(&mut rt);
    assert_eq!(top(&rt, &first), top(&rt, &last));

    let (_, height) = rt.viewport();
    rt.set_viewport((420.0, height), 2.0);
    settle_frames(&mut rt);
    let card = crate::testing::rect(&rt, &diagram_key(&row, 0));
    let button = crate::testing::rect(&rt, &last);
    assert!(
        button.right() <= card.right() + 0.5,
        "{button:?} leaves {card:?}"
    );
    assert!(top(&rt, &last) > top(&rt, &first));
}
