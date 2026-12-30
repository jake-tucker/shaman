//! The window's scenes: named states that `--snap` pictures and the tests draw, one catalogue for both.
//!
//! Compiled into debug and test builds only, so a released executable holds no scenes and no fake state. A scene sets
//! the window's state and nothing else: the OS's form and the theme are not a scene's, as the crate's `AGENTS.md`
//! says under "Scenes and pictures". `--list-scenes` names them.

use std::path::PathBuf;

use shaman_client_model::entrance::ClientEvent;
use shaman_client_model::forge_media::ForgeMedia;
use shaman_client_model::issues::{
    FilterChoice, IssueFailure, IssuesAnswer, IssuesRequest, StartFromIssue, TextField,
};
use shaman_managed_client::{AnotherRelease, StartupFailure};
use shaman_protocol::{
    AppearanceMode, AsideVisibility, CheckoutKind, Origin, PostureCeiling, SessionReference,
    SessionStanding, SidebarRowDensity, SidebarVisibility, Waiting,
};

use crate::fixtures;
use crate::lasting::DoesNotLast;
use crate::platform::Platform;
use crate::start::{Cause, StartFailure};
use crate::whole_window::{ServerStanding, StartFailed, Starting, WholeWindow};
use crate::window::{Scene, Window};

mod access;

/// Every scene, by name. A platform's scene is named by the platform, and draws the window attached to its Server with
/// a Session open, its header in the band. Each layout of the panes is a scene laid out for this build's platform;
/// how the panes give way to a window short of room is the window's size's, not a scene's, and is pictured with
/// `--size` and `--settle`, as the crate's `AGENTS.md` says under "Scenes and pictures".
pub(crate) const SCENES: &[Scene] = &[
    (Platform::Mac.name(), |w| working(w, Platform::Mac)),
    (Platform::Windows.name(), |w| working(w, Platform::Windows)),
    (Platform::Linux.name(), |w| working(w, Platform::Linux)),
    // The Landing, nothing open: the composer in the middle, the readings beneath it, the band saying "New session",
    // and the Aside beside it with its Sections empty.
    ("landing", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
    }),
    // The Landing intending a new Worktree on a Remote: "on studio" in the band, the Remote before the
    // Workspace, the intent after the Checkout State.
    ("landing-remote", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_moved(w, Origin::Remote("studio".to_owned()));
        fixtures::landing_in_repository(w);
        w.model
            .landing_mut()
            .set_new_worktree(Some(fixtures::worktree_intent()));
    }),
    // The machines to begin on, open at the Landing's reading, one just refused saying why.
    ("landing-machine-menu", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        fixtures::remotes(
            w,
            vec![
                fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available),
                fixtures::remote("laptop", "bb", shaman_protocol::RemoteStatus::Unavailable),
                fixtures::remote("attic", "cc", shaman_protocol::RemoteStatus::Behind),
            ],
        );
        w.machine_choice = Some(crate::machine_choice::MachineChoice::refusing(
            Origin::Remote("attic".to_owned()),
            shaman_client_model::remotes::why_not_begin_on(
                "attic",
                shaman_protocol::RemoteStatus::Behind,
            )
            .expect("one too old is refused"),
        ));
    }),
    // A bare Repository's Landing: "Choose a working copy to start a session" as a way in to the Worktree Selector.
    ("landing-bare", |w| {
        attached(w, Platform::current());
        listed(w);
        let bare = bare_repository_resolved();
        w.model.adopt_landing(bare);
    }),
    // A Workspace just chosen in a picker, named alone beside a Spinner while its Server resolves it.
    ("landing-resolving", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        let chosen = shaman_protocol::Workspace::directory(fixtures::workspace().join("api"));
        w.model
            .choose_landing_workspace(chosen, shaman_client_model::landing::LandedBy::Choice);
    }),
    // A window just attached, its Server yet to say where it opens: no Workspace to name, the Spinner alone.
    ("landing-opening", |w| {
        attached(w, Platform::current());
        listed(w);
        w.model.open_where_it_was_left();
    }),
    // The Sidekick's Landing: reading "Sidekick" with its robot glyph and no Worktree reading.
    ("landing-sidekick", |w| {
        attached(w, Platform::current());
        listed(w);
        pose_sidekick(w);
    }),
    // The Workspace Picker over the Landing: Browse row, current Workspace first, bare and unavailable marked, and the
    // focused Workspace's Description beneath.
    ("workspace-picker", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        pose_workspace_picker(w);
    }),
    // The Workspace Picker choosing on a Remote: "on studio" in the dialog's header.
    ("workspace-picker-remote", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_moved(w, Origin::Remote("studio".to_owned()));
        fixtures::landing_in_repository(w);
        pose_workspace_picker(w);
    }),
    // The Description editor open inside the Workspace Picker dialog.
    ("workspace-description", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        pose_workspace_picker(w);
        w.open_workspace_description_editor();
    }),
    // The Worktree Selector over the Landing: current location above, "New worktree" first, main and linked Worktrees.
    ("worktree-picker", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        pose_worktree_picker(w, false);
    }),
    // Removing a linked Worktree: the TUI's preview as confirmation in the same dialog.
    ("worktree-removal", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        pose_worktree_picker(w, true);
    }),
    // The Directory Browser over the Landing: path field with way up, indented tree, and "Start in …" button.
    ("directory-browser", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        pose_directory_browser(w);
    }),
    // The first Prompt sent, the Server not answered yet: the Prompt a bubble, the Working Indicator after it with no
    // elapsed time, the composer at the column's foot with Stop.
    ("provisional", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        fixtures::first_prompt(w, TITLES[0]);
    }),
    // As the Worktree the Session begins in is made.
    ("provisional-worktree", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        w.model
            .landing_mut()
            .set_new_worktree(Some(fixtures::worktree_intent()));
        fixtures::first_prompt(w, TITLES[0]);
    }),
    // The Server refused the Session: the refusal where the indicator was, "Try again" on it and on the composer.
    ("provisional-refused", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        fixtures::first_prompt(w, TITLES[0]);
        let prompt_id = w.model.provisional().map(|claim| claim.prompt().id);
        if let Some(prompt_id) = prompt_id {
            let attempt = w
                .model
                .current_creation_attempt()
                .unwrap_or_else(|| shaman_client_model::submission::CreationAttempt::from_count(0));
            let _ = w.apply(ClientEvent::SessionCreationFailed {
                attempt,
                prompt_id,
                code: None,
                error: "The provider could not be reached".to_owned(),
            });
        }
    }),
    // A Session of a Remote's open, the Landing standing on it: the band names the Remote before the Workspace.
    ("band-remote", |w| {
        attached(w, Platform::current());
        let studio = Origin::Remote("studio".to_owned());
        fixtures::landing_moved(w, studio.clone());
        open_on_a_branch(w, &studio, CheckoutKind::Linked, "remote-work");
    }),
    // The reader has closed the Aside.
    ("aside-shut", |w| {
        working(w, Platform::current());
        w.panes.toggle_aside();
    }),
    // The reader has closed the Sidebar.
    ("sidebar-shut", |w| {
        working(w, Platform::current());
        w.panes.sidebar.set_open(false);
    }),
    // The Sidebar closed, peeking over the main view as the pointer rests at the window's leading edge.
    ("sidebar-peek", |w| {
        working(w, Platform::current());
        w.panes.sidebar.set_open(false);
        w.panes.sidebar.peek();
    }),
    // Opened under Settings that hide both panes at launch.
    ("opened-hidden", |w| {
        attached(w, Platform::current());
        let _ = w.model.apply(fixtures::settings_event(|settings| {
            settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
            settings.aside.initial_visibility = AsideVisibility::Hidden;
        }));
        w.take_opening();
        let open = listed(w);
        fixtures::open(w, fixtures::snapshot(&open, TITLES[0]));
    }),
    // Attached, under Settings that pin a form: with `--theme` the other way, a form pinned against the OS's.
    ("pinned-light", |w| pinned(w, AppearanceMode::Light)),
    ("pinned-dark", |w| pinned(w, AppearanceMode::Dark)),
    // This machine's Sessions listed, none open.
    ("sessions", |w| {
        attached(w, Platform::current());
        listed(w);
    }),
    // The Sidebar at each row density, listing Sessions in each Standing, one unreadable, and a settled shelf longer
    // than it opens on; the first open.
    ("sidebar-detailed", |w| {
        sidebar(w, SidebarRowDensity::Detailed);
    }),
    ("sidebar-expanded", |w| {
        sidebar(w, SidebarRowDensity::Detailed);
        w.sidebar.shelf.toggle();
    }),
    ("sidebar-balanced", |w| {
        sidebar(w, SidebarRowDensity::Balanced);
    }),
    ("sidebar-compact", |w| {
        sidebar(w, SidebarRowDensity::Compact);
    }),
    // One line a row, the pointer resting on the second, whose card stands beside it.
    ("sidebar-card", |w| {
        let rows = sidebar(w, SidebarRowDensity::Compact);
        w.sidebar.resting_on = Some(rows[1].clone());
    }),
    // The menu a secondary press opened on the second row.
    ("sidebar-menu", |w| {
        let rows = sidebar(w, SidebarRowDensity::Detailed);
        w.sidebar.menu = Some(crate::sessions::RowMenu {
            session: rows[1].clone(),
            settled: false,
            unreadable: false,
            at: (140.0, 220.0),
        });
    }),
    // The menu a secondary press opened on a Working Session: Delete is dimmed with its reason.
    ("sidebar-menu-working", |w| {
        let rows = sidebar(w, SidebarRowDensity::Detailed);
        w.sidebar.menu = Some(crate::sessions::RowMenu {
            session: rows[0].clone(),
            settled: false,
            unreadable: false,
            at: (140.0, 160.0),
        });
    }),
    // The menu a secondary press opened on an unreadable row: Delete alone.
    ("sidebar-menu-unreadable", |w| {
        let rows = sidebar(w, SidebarRowDensity::Detailed);
        let unreadable = rows.last().expect("unreadable row").clone();
        w.sidebar.menu = Some(crate::sessions::RowMenu {
            session: unreadable,
            settled: false,
            unreadable: true,
            at: (140.0, 420.0),
        });
    }),
    // One of a paired Remote's Sessions open: the selector still reads "All workspaces", studio's Sessions are listed,
    // and the open Session's band names studio.
    ("sidebar-remote", |w| {
        sidebar_remote(w);
    }),
    // The Sidebar's scope selector open: all workspaces, this machine, a reachable Remote and an Unreachable one marked,
    // then the Workspaces.
    ("sidebar-scope-menu", |w| {
        sidebar(w, SidebarRowDensity::Detailed);
        fixtures::remotes(
            w,
            vec![
                fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available),
                fixtures::remote("laptop", "bb", shaman_protocol::RemoteStatus::Unavailable),
            ],
        );
        w.sidebar.choosing_scope = true;
    }),
    // All workspaces: this machine's Sessions standing beside a paired Remote's, Remote rows carrying their Remote's name
    // and this machine's carrying nothing.
    ("sidebar-machines", |w| {
        sidebar_machines(w, false);
    }),
    // An Unreachable Remote among them: its rows dimmed beside this machine's, and a slim `[unreachable]` row
    // with "Try again" at the foot of the active list.
    ("sidebar-unreachable", |w| {
        sidebar_machines(w, true);
    }),
    // A Session open, a Turn of it streaming in at the foot.
    ("transcript", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        fixtures::conversation(&mut snapshot, 3);
        fixtures::open(w, snapshot);
    }),
    // Reading back while working with Subagents, and after work ends.
    ("transcript-reading-back", |w| {
        pose_subagent_tree(w, SubagentScenePose::ReadingBack);
        crate::transcript::foot::preview_reading_back(w);
    }),
    ("transcript-idle-back", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        fixtures::settled_conversation(&mut snapshot, 20);
        fixtures::open(w, snapshot);
        crate::transcript::foot::preview_reading_back(w);
    }),
    // Markdown Code Blocks, a diff fence, and block quotes with one copy button hovered and one confirming "Copied".
    ("transcript-markdown-copy", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, "Markdown copy buttons");
        let turn = fixtures::turn(shaman_protocol::TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        fixtures::say(
            &mut snapshot,
            turn_id,
            shaman_protocol::MessageRole::User,
            shaman_protocol::MessageStatus::Completed,
            "Show a code block, a diff fence, and a block quote",
        );
        let answer = fixtures::say(
            &mut snapshot,
            turn_id,
            shaman_protocol::MessageRole::Agent,
            shaman_protocol::MessageStatus::Completed,
            concat!(
                "Here is a compact Rust snippet:\n\n",
                "```rust\n",
                "pub fn copy_label(copied: bool) -> &'static str {\n",
                "    if copied { \"Copied\" } else { \"Copy code\" }\n",
                "}\n",
                "```\n\n",
                "And a quick diff:\n\n",
                "```diff\n",
                "@@ -1,2 +1,2 @@\n",
                "-let visible = true;\n",
                "+let visible = hovered || copied;\n",
                "```\n\n",
                "> A quoted note whose copy button confirms with a green check once pressed.\n",
                ">\n",
                "> - Preserves list items\n",
                "> - Omits quote markers\n",
            ),
        );
        fixtures::open(w, snapshot);
        let owner = shaman_client_model::transcript::UnitKey::Message(answer).to_string();
        w.markdown_copy
            .pose_copied(crate::markdown_copy::CopiedBlock::same_owner(
                owner.clone(),
                crate::markdown_copy::CopyBlockKind::Quote,
                0,
            ));
        rune::scene_hover(crate::markdown_copy::code_copy_key(&owner, 0));
    }),
    // Mermaid diagrams in a Transcript: one rendered diagram, one toggled to highlighted source, and one unsupported fallback with its short reason.
    ("mermaid", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, "Mermaid diagrams");
        let turn = fixtures::turn(shaman_protocol::TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        fixtures::say(
            &mut snapshot,
            turn_id,
            shaman_protocol::MessageRole::User,
            shaman_protocol::MessageStatus::Completed,
            "Show the sync flow and sequence",
        );
        let msg_id = fixtures::say(
            &mut snapshot,
            turn_id,
            shaman_protocol::MessageRole::Agent,
            shaman_protocol::MessageStatus::Completed,
            "```mermaid\nflowchart LR\n  title Sync flow\n  Client[Desktop] --> Server[Local server]\n  Server --> Store[(SQLite)]\n```\n\n```mermaid\nsequenceDiagram\n  title Handshake\n  Desktop->>Server: Attach\n  Server-->>Desktop: Snapshot\n```\n\n```mermaid\nkanban\n  Backlog\n```\n",
        );
        let session_ref = shaman_protocol::SessionReference::new(Default::default(), open.id);
        fixtures::open(w, snapshot);
        let scope = crate::mermaid::transcript_scope(
            &session_ref,
            &shaman_client_model::transcript::UnitKey::Message(msg_id).to_string(),
        );
        w.toggle_mermaid_source(crate::mermaid::DiagramId::new(scope, 1));
    }),
    // Expanded full-window Mermaid diagram viewer with vector zoom/pan controls and export toolbar.
    ("mermaid-viewer", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, "Mermaid diagrams");
        let turn = fixtures::turn(shaman_protocol::TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        let source = "flowchart LR\n  title Sync flow\n  Client[Desktop] --> Server[Local server]\n  Server --> Store[(SQLite)]\n  Server --> Relay[Cloud relay]";
        let msg_id = fixtures::say(
            &mut snapshot,
            turn_id,
            shaman_protocol::MessageRole::Agent,
            shaman_protocol::MessageStatus::Completed,
            &format!("```mermaid\n{source}\n```\n"),
        );
        let session_ref = shaman_protocol::SessionReference::new(Default::default(), open.id);
        fixtures::open(w, snapshot);
        let scope = crate::mermaid::transcript_scope(
            &session_ref,
            &shaman_client_model::transcript::UnitKey::Message(msg_id).to_string(),
        );
        let mut tx = rune::Tx::default();
        w.open_mermaid_viewer(
            crate::mermaid::MermaidTarget {
                id: crate::mermaid::DiagramId::new(scope, 0),
                source: source.to_owned(),
                meta: crate::mermaid::metadata(source),
                trigger_key: None,
                renderable: true,
            },
            &mut tx,
        );
    }),
    // Full-window published visual still preview opened from a compact publication activity row.
    ("visual-viewer", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, "Published visual");
        let turn = fixtures::turn(shaman_protocol::TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        let visual_id =
            shaman_protocol::VisualId::parse("vis_scene0123456789abcdef0123456789ab").unwrap();
        let published = shaman_protocol::PublishVisualResult {
            visual_id: visual_id.clone(),
            title: "Build latency comparison".to_owned(),
            description: "Bar chart comparing p50 and p95 build times before and after caching."
                .to_owned(),
            markdown_reference: visual_id.markdown_reference("Build latency comparison"),
            measurements: shaman_protocol::VisualMeasurements {
                viewport_width: 760,
                content_width: 760,
                content_height: 420,
                captured_height: 420,
                truncated: false,
                horizontal_overflow: false,
            },
            document_bytes: 2_048,
            still_bytes: 24_576,
            assets: vec![],
        };
        let activity = shaman_protocol::Activity::ToolCall {
            id: shaman_protocol::ActivityId::new(),
            turn_id,
            status: shaman_protocol::ActivityStatus::Completed,
            name: shaman_protocol::PUBLISH_VISUAL_TOOL.to_owned(),
            server: Some(shaman_protocol::BROKER_SERVER_NAME.to_owned()),
            input: "{\"preview_id\":\"pv_scene\",\"title\":\"Build latency comparison\"}"
                .to_owned(),
            input_truncated: false,
            output: r#"{"visual_id":"vis_scene0123456789abcdef0123456789ab","title":"Build latency comparison","description":"Bar chart comparing p50 and p95 build times before and after caching.","markdown_reference":"[Build latency comparison](shaman-visual://vis_scene0123456789abcdef0123456789ab)","measurements":{"viewport_width":760,"content_width":760,"content_height":420,"captured_height":420},"document_bytes":2048,"still_bytes":24576}"#
                .to_owned(),
            output_truncated: false,
            omitted_parts: 0,
            read: None,
            pictures: Vec::new(),
            progress: None,
        };
        let activity_id = activity.id();
        snapshot.activities.push(activity);
        snapshot
            .transcript
            .push(shaman_protocol::TranscriptItem::Activity { activity_id });
        let session_ref = shaman_protocol::SessionReference::new(Default::default(), open.id);
        fixtures::open(w, snapshot);
        let png = crate::pictures::assets::solid_png(760, 420, [0x24, 0x5c, 0x99]);
        w.visuals.seed_ready(session_ref.clone(), visual_id, png);
        w.open_visual(session_ref, published, false, None);
    }),
    // Full-window published visual viewer opened in non-executing syntax-highlighted HTML source mode.
    ("visual-source", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, "Published visual source");
        let turn = fixtures::turn(shaman_protocol::TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        let visual_id =
            shaman_protocol::VisualId::parse("vis_source0123456789abcdef0123456789").unwrap();
        let published = shaman_protocol::PublishVisualResult {
            visual_id: visual_id.clone(),
            title: "Build latency comparison".to_owned(),
            description: "Bar chart comparing p50 and p95 build times before and after caching."
                .to_owned(),
            markdown_reference: visual_id.markdown_reference("Build latency comparison"),
            measurements: shaman_protocol::VisualMeasurements {
                viewport_width: 760,
                content_width: 760,
                content_height: 420,
                captured_height: 420,
                truncated: false,
                horizontal_overflow: false,
            },
            document_bytes: 2_048,
            still_bytes: 24_576,
            assets: vec![],
        };
        let activity = shaman_protocol::Activity::ToolCall {
            id: shaman_protocol::ActivityId::new(),
            turn_id,
            status: shaman_protocol::ActivityStatus::Completed,
            name: shaman_protocol::PUBLISH_VISUAL_TOOL.to_owned(),
            server: Some(shaman_protocol::BROKER_SERVER_NAME.to_owned()),
            input: "{\"preview_id\":\"pv_scene\",\"title\":\"Build latency comparison\"}"
                .to_owned(),
            input_truncated: false,
            output: r#"{"visual_id":"vis_source0123456789abcdef0123456789","title":"Build latency comparison","description":"Bar chart comparing p50 and p95 build times before and after caching.","markdown_reference":"[Build latency comparison](shaman-visual://vis_source0123456789abcdef0123456789)","measurements":{"viewport_width":760,"content_width":760,"content_height":420,"captured_height":420},"document_bytes":2048,"still_bytes":24576}"#
                .to_owned(),
            output_truncated: false,
            omitted_parts: 0,
            read: None,
            pictures: Vec::new(),
            progress: None,
        };
        let activity_id = activity.id();
        snapshot.activities.push(activity);
        snapshot
            .transcript
            .push(shaman_protocol::TranscriptItem::Activity { activity_id });
        let session_ref = shaman_protocol::SessionReference::new(Default::default(), open.id);
        fixtures::open(w, snapshot);
        let authored_html = concat!(
            "<!DOCTYPE html>\n",
            "<html lang=\"en\">\n",
            "<head>\n",
            "  <meta charset=\"utf-8\">\n",
            "  <title>Build latency comparison</title>\n",
            "  <script src=\"shaman-lib://chart.js\"></script>\n",
            "</head>\n",
            "<body>\n",
            "  <main class=\"card\">\n",
            "    <h1>Build latency comparison</h1>\n",
            "    <canvas id=\"latency\" width=\"720\" height=\"320\"></canvas>\n",
            "  </main>\n",
            "</body>\n",
            "</html>\n",
        );
        w.visuals
            .seed_ready_source(session_ref.clone(), visual_id, authored_html);
        w.open_visual(session_ref, published, true, None);
    }),
    ("visual-placed", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, "Placed and unplaced visuals");
        let turn = fixtures::turn(shaman_protocol::TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        let placed_id =
            shaman_protocol::VisualId::parse("vis_placed0123456789abcdef0123456789").unwrap();
        let unplaced_id =
            shaman_protocol::VisualId::parse("vis_unplaced0123456789abcdef01234567").unwrap();
        fixtures::say(
            &mut snapshot,
            turn_id,
            shaman_protocol::MessageRole::User,
            shaman_protocol::MessageStatus::Completed,
            "Compare build latency and cache hit rate",
        );
        for (visual_id, title, description) in [
            (
                &placed_id,
                "Build latency comparison",
                "Bar chart comparing p50 and p95 build times before and after caching.",
            ),
            (
                &unplaced_id,
                "Cache hit rate trend",
                "Line chart showing cache hit rate rising from 42% to 91% across builds.",
            ),
        ] {
            let output = format!(
                concat!(
                    "{{\"visual_id\":\"{id}\",\"title\":\"{title}\",",
                    "\"description\":\"{description}\",",
                    "\"markdown_reference\":\"[{title}](shaman-visual://{id})\",",
                    "\"measurements\":{{\"viewport_width\":760,\"content_width\":760,",
                    "\"content_height\":320,\"captured_height\":320}},",
                    "\"document_bytes\":2048,\"still_bytes\":24576}}"
                ),
                id = visual_id,
                title = title,
                description = description,
            );
            let activity = shaman_protocol::Activity::ToolCall {
                id: shaman_protocol::ActivityId::new(),
                turn_id,
                status: shaman_protocol::ActivityStatus::Completed,
                name: shaman_protocol::PUBLISH_VISUAL_TOOL.to_owned(),
                server: Some(shaman_protocol::BROKER_SERVER_NAME.to_owned()),
                input: format!("{{\"title\":\"{title}\"}}"),
                input_truncated: false,
                output,
                output_truncated: false,
                omitted_parts: 0,
                read: None,
                pictures: Vec::new(),
                progress: None,
            };
            fixtures::act(&mut snapshot, activity);
        }
        fixtures::say(
            &mut snapshot,
            turn_id,
            shaman_protocol::MessageRole::Agent,
            shaman_protocol::MessageStatus::Completed,
            &format!(
                "Caching cut median build time nearly in half:\n\n{}\n\nTail latency dropped even further on warm builds.",
                placed_id.markdown_reference("Build latency comparison")
            ),
        );
        let session_ref = shaman_protocol::SessionReference::new(Default::default(), open.id);
        fixtures::open(w, snapshot);
        w.visuals.seed_ready(
            session_ref.clone(),
            placed_id,
            crate::pictures::assets::solid_png(760, 320, [0x24, 0x5c, 0x99]),
        );
        w.visuals.seed_ready(
            session_ref,
            unplaced_id,
            crate::pictures::assets::solid_png(760, 320, [0x2e, 0x7d, 0x5b]),
        );
    }),
    // A placed interactive visual mounted live inside its inline Rune NativeView slot, showing the
    // Restart and Expand controls alongside its accessible description.
    ("visual-interactive", pose_visual_interactive),
    // A placed published visual under `visuals.display = "on_demand"`, showing its stored still
    // preview with an accessible "Load interactive" activation action and description.
    ("visual-on-demand", |w| {
        attached(w, Platform::current());
        let _ = w.model.apply(fixtures::settings_event(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::OnDemand;
        }));
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let turn = fixtures::turn(shaman_protocol::TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        let placed_id =
            shaman_protocol::VisualId::parse("vis_0123456789abcdef0123456789abcdef").unwrap();
        fixtures::say(
            &mut snapshot,
            turn_id,
            shaman_protocol::MessageRole::User,
            shaman_protocol::MessageStatus::Completed,
            "Build an interactive latency explorer",
        );
        let output = format!(
            concat!(
                "{{\"visual_id\":\"{id}\",\"title\":\"Build latency explorer\",",
                "\"description\":\"Interactive chart comparing p50 and p95 build times across targets.\",",
                "\"markdown_reference\":\"[Build latency explorer](shaman-visual://{id})\",",
                "\"measurements\":{{\"viewport_width\":760,\"content_width\":760,",
                "\"content_height\":360,\"captured_height\":360}},",
                "\"document_bytes\":4096,\"still_bytes\":24576}}"
            ),
            id = placed_id,
        );
        let activity = shaman_protocol::Activity::ToolCall {
            id: shaman_protocol::ActivityId::new(),
            turn_id,
            status: shaman_protocol::ActivityStatus::Completed,
            name: shaman_protocol::PUBLISH_VISUAL_TOOL.to_owned(),
            server: Some(shaman_protocol::BROKER_SERVER_NAME.to_owned()),
            input: r#"{"title":"Build latency explorer"}"#.to_owned(),
            input_truncated: false,
            output,
            output_truncated: false,
            omitted_parts: 0,
            read: None,
            pictures: Vec::new(),
            progress: None,
        };
        fixtures::act(&mut snapshot, activity);
        fixtures::say(
            &mut snapshot,
            turn_id,
            shaman_protocol::MessageRole::Agent,
            shaman_protocol::MessageStatus::Completed,
            &format!(
                "Explore each target's warm and cold build timings below:\n\n{}\n\nActivate the chart to inspect individual build phases.",
                placed_id.markdown_reference("Build latency explorer")
            ),
        );
        let session_ref = shaman_protocol::SessionReference::new(Default::default(), open.id);
        fixtures::open(w, snapshot);
        w.visuals.seed_ready(
            session_ref,
            placed_id,
            crate::pictures::assets::solid_png(760, 360, [0x24, 0x5c, 0x99]),
        );
    }),
    // The expanded live interactive visual modal reusing the seeded live NativeView slot alongside
    // prominent title, description, Restart, More, and Close controls.
    ("visual-viewer-live", pose_visual_viewer_live),
    // Expanded live visual viewer showing a runtime PNG capture failure beside its Save as HTML fallback.
    ("visual-viewer-capture-failed", |w| {
        pose_visual_viewer_live(w);
        if let Some(viewer) = w.visuals.viewer.as_mut() {
            viewer.status = Some(
                "Could not capture live visual: GPU compositor surface unavailable. Save as standalone HTML instead."
                    .to_owned(),
            );
            viewer.status_offer_html = true;
        }
    }),
    // A settled Turn's work behind its fold, between its Prompt and its answer.
    ("fold-shut", |w| {
        worked(w);
    }),
    // That fold open onto its work, a Group of a Tool Call, a command and an edit.
    ("fold-open", |w| {
        let turn = worked(w);
        w.toggle_turn(turn);
    }),
    // A live fold with an explanation below it, following a completed turn.
    ("compact-progress", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        fixtures::worked(&mut snapshot);
        let (turn, _) = fixtures::still_working(&mut snapshot);
        snapshot.session.working_since = Some(fixtures::before(w.session_clock.now(), 18_000));
        fixtures::say(
            &mut snapshot,
            turn,
            shaman_protocol::MessageRole::Agent,
            shaman_protocol::MessageStatus::Completed,
            "The build passed. I’m checking whether the reconnect test still fails.",
        );
        fixtures::open(w, snapshot);
    }),
    // A Turn still working, its work unfolded, its Group open onto a command done and one running.
    ("group-open", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        fixtures::worked(&mut snapshot);
        let (turn, _) = fixtures::still_working(&mut snapshot);
        fixtures::open(w, snapshot);
        w.toggle_turn(turn);
    }),
    // That Group's members open in place: the file read whole, highlighted; the command onto its last lines; the edit
    // onto its unified diff.
    ("activity-open", |w| {
        let turn = worked(w);
        w.toggle_turn(turn);
        let work = w
            .model
            .open()
            .snapshot()
            .expect("the worked Session is open")
            .activities
            .iter()
            .filter(|activity| activity.turn_id() == Some(turn))
            .map(shaman_protocol::Activity::id)
            .collect::<Vec<_>>();
        w.press_group(work[0], true);
        for &activity in &work {
            w.open_further(activity);
        }
        fixtures::deliver_edit_diff(w, work[2], "src/transcript.rs");
    }),
    // The Diff Sheet modal open on the worked Turn's edit in side-by-side layout.
    ("diff-sheet", |w| {
        let edit = worked_edit(w);
        w.open_diff_sheet(edit);
        fixtures::deliver_edit_diff(w, edit, "src/transcript.rs");
    }),
    // The Diff Sheet modal switched to unified layout.
    ("diff-sheet-unified", |w| {
        let edit = worked_edit(w);
        w.open_diff_sheet(edit);
        fixtures::deliver_edit_diff(w, edit, "src/transcript.rs");
        w.set_diff_sheet_layout(shaman_client_model::file_diffs::DiffLayout::Unified);
    }),
    // The Diff Sheet modal on a File Change whose patch was too large to keep.
    ("diff-sheet-too-large", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let mut settled = fixtures::turn(shaman_protocol::TurnStatus::Completed);
        settled.started_at = Some(shaman_protocol::SessionTimestamp(1_000));
        settled.settled_at = Some(shaman_protocol::SessionTimestamp(5_000));
        let edit = fixtures::act(
            &mut snapshot,
            fixtures::edit_too_large(settled.id, "src/generated.rs"),
        );
        snapshot.turns.push(settled);
        fixtures::open(w, snapshot);
        w.open_diff_sheet(edit);
    }),
    // The Diff Sheet modal on a File Change from an unreachable Remote.
    ("diff-sheet-unreachable", |w| {
        attached(w, Platform::current());
        let studio = Origin::Remote("studio".to_owned());
        fixtures::landing_moved(w, studio.clone());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let (_, [_, _, edit]) = fixtures::worked(&mut snapshot);
        fixtures::open(w, snapshot);
        let _ = w.model.apply(ClientEvent::Catalog {
            origin: studio,
            event: Box::new(shaman_client_model::events::ManagedEvent::Recovering(
                shaman_managed_client::RecoveryStatus {
                    attempt: 1,
                    retry_in: std::time::Duration::from_millis(50),
                    unreachable: None,
                },
            )),
            moment: std::time::Instant::now(),
        });
        w.open_diff_sheet(edit);
    }),
    // The Diff Sheet modal on a File Change whose diff fetch failed.
    ("diff-sheet-failed", |w| {
        let edit = worked_edit(w);
        w.open_diff_sheet(edit);
        if let Some(session) = w.model.open().reference().cloned() {
            let _ = w.model.apply(ClientEvent::FileChangeDiffsRead {
                session,
                activity_id: edit,
                revision: 1,
                result: Err(
                    shaman_client_model::file_diffs::FileChangeDiffFailure::Failed(
                        "timed out reading diff".to_owned(),
                    ),
                ),
            });
            w.sync_diffs();
        }
    }),
    // A File Change Approval standing in the composer's place, drawing the gated row's proposed diff before anything is
    // written.
    ("approval-file-change", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let (working, _) = fixtures::still_working(&mut snapshot);
        let edit_id = fixtures::act(
            &mut snapshot,
            fixtures::proposed_edit(working, "src/transcript.rs"),
        );
        fixtures::pending_approval(
            &mut snapshot,
            working,
            shaman_protocol::ApprovalSubject::FileChange {
                paths: vec![fixtures::workspace().join("src/transcript.rs")],
                grant_root: None,
            },
            Some(edit_id),
            Some("Widen the session content column to 760 points"),
        );
        fixtures::open(w, snapshot);
        w.present_intervention_if_unblocked();
        fixtures::deliver_edit_diff(w, edit_id, "src/transcript.rs");
    }),
    // A File Change Approval naming no gated row: shows its paths alone.
    ("approval-paths-only", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let (working, _) = fixtures::still_working(&mut snapshot);
        fixtures::pending_approval(
            &mut snapshot,
            working,
            shaman_protocol::ApprovalSubject::FileChange {
                paths: vec![
                    fixtures::workspace().join("src/approval.rs"),
                    fixtures::workspace().join("src/composer.rs"),
                ],
                grant_root: Some(fixtures::workspace().join("src")),
            },
            None,
            Some("Update approval and composer layout"),
        );
        fixtures::open(w, snapshot);
        w.present_intervention_if_unblocked();
    }),
    // A Command Approval standing in the composer's place, showing command, directory, actions, and reason.
    ("approval-command", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let (working, _) = fixtures::still_working(&mut snapshot);
        fixtures::pending_approval(
            &mut snapshot,
            working,
            shaman_protocol::ApprovalSubject::Command {
                command: "cargo nextest run -p shaman-desktop".to_owned(),
                cwd: Some(fixtures::workspace().join("crates/shaman-desktop")),
                actions: vec![shaman_protocol::CommandAction::Search {
                    command: "rg Approval src".to_owned(),
                    query: Some("Approval".to_owned()),
                    path: Some(fixtures::workspace().join("src")),
                }],
            },
            None,
            Some("Run desktop tests after editing approval panel"),
        );
        fixtures::open(w, snapshot);
        w.present_intervention_if_unblocked();
    }),
    // A dismissed Approval: the composer is back in place, with the way back on the composer line.
    ("approval-dismissed", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let (working, _) = fixtures::still_working(&mut snapshot);
        fixtures::pending_approval(
            &mut snapshot,
            working,
            shaman_protocol::ApprovalSubject::Network {
                host_or_url: "https://api.example.test/v1".to_owned(),
            },
            None,
            Some("Fetch release metadata"),
        );
        fixtures::open(w, snapshot);
        w.present_intervention_if_unblocked();
        w.dismiss_intervention();
    }),
    // A multi-Question Questionnaire standing in the composer's place, one Question at a time.
    ("questionnaire", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let (working, _) = fixtures::still_working(&mut snapshot);
        fixtures::pending_questionnaire(
            &mut snapshot,
            working,
            vec![
                shaman_protocol::Question {
                    id: "env".to_owned(),
                    title: Some("Deployment target".to_owned()),
                    text: "Which environment should I deploy this build to?".to_owned(),
                    choices: vec![
                        shaman_protocol::QuestionChoice {
                            id: "staging".to_owned(),
                            label: "Staging".to_owned(),
                            description: Some("Shared preview environment".to_owned()),
                            recommended: true,
                        },
                        shaman_protocol::QuestionChoice {
                            id: "prod".to_owned(),
                            label: "Production".to_owned(),
                            description: Some("Live customer-facing cluster".to_owned()),
                            recommended: false,
                        },
                    ],
                    multiple: false,
                    freeform: true,
                    combine_freeform: false,
                    secret: false,
                    required: false,
                },
                shaman_protocol::Question {
                    id: "token".to_owned(),
                    title: Some("Credentials".to_owned()),
                    text: "Enter the deploy token".to_owned(),
                    choices: Vec::new(),
                    multiple: false,
                    freeform: true,
                    combine_freeform: false,
                    secret: true,
                    required: true,
                },
            ],
        );
        fixtures::open(w, snapshot);
        w.present_intervention_if_unblocked();
    }),
    // A dismissed Questionnaire: the composer is back in place, with the way back on the composer line.
    ("questionnaire-dismissed", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let (working, _) = fixtures::still_working(&mut snapshot);
        fixtures::pending_questionnaire(
            &mut snapshot,
            working,
            vec![shaman_protocol::Question {
                id: "env".to_owned(),
                title: Some("Deployment target".to_owned()),
                text: "Which environment should I deploy this build to?".to_owned(),
                choices: vec![shaman_protocol::QuestionChoice {
                    id: "staging".to_owned(),
                    label: "Staging".to_owned(),
                    description: None,
                    recommended: true,
                }],
                multiple: false,
                freeform: false,
                combine_freeform: false,
                secret: false,
                required: true,
            }],
        );
        fixtures::open(w, snapshot);
        w.present_intervention_if_unblocked();
        w.dismiss_intervention();
    }),
    // A Subagent's Session open: trail in the band, top-level filled in the Sidebar, Subagents Section highlighting
    // the open Subagent with a nested grandchild needing intervention, and the Subagent bar in place of the composer.
    ("subagent-session", |w| {
        pose_subagent_tree(w, SubagentScenePose::ChildOpen);
    }),
    // A nested Subagent's Session with a pending Approval standing at its foot in the Subagent bar's place.
    ("subagent-intervention", |w| {
        pose_subagent_tree(w, SubagentScenePose::GrandchildIntervention);
    }),
    // The Subagent Picker docked over the composer, listing nested working Subagents as the tree they spawned in.
    ("subagent-picker", |w| {
        pose_subagent_tree(w, SubagentScenePose::TopLevelPicker);
    }),
    // A settled Session waiting on the Watches its settled Subagents left running: each Monitoring in the Subagents
    // Section, one of them having failed, over one with nothing left running.
    ("subagent-monitoring", |w| {
        pose_subagent_tree(w, SubagentScenePose::Monitoring);
    }),
    // A Sidekick's Session with its Subagents in the Aside, as any Session's are, and the Subagent Picker docked over
    // the composer; the Session it began stands in the Sidebar as a row of its own.
    ("sidekick-subagent-picker", |w| {
        pose_sidekick_tree(w);
    }),
    // A tree spanning Workspaces and Servers with its top-level Session open: the Subagents Section naming where each
    // Subagent works where it differs from its spawner, one on an unpaired Server and one whose Remote does not
    // answer; the Transcript naming where each delegation's Subagent was spawned; and the Subagent Picker docked over
    // the composer.
    ("subagent-remote-tree", |w| {
        pose_remote_tree(w, RemoteTreePose::TopLevelPicker);
    }),
    // A remote Subagent open inside its parent's tree on this machine: the band naming its Remote, Workspace and
    // branch after the trail, the Subagent bar reading its inherited posture and the Delegations queued behind it.
    ("subagent-remote-management", |w| {
        pose_remote_tree(w, RemoteTreePose::RemoteUnreachable);
        w.settings.pose_open();
        w.settings.group = shaman_protocol::settings::SettingGroup::RemoteAccess;
        w.settings
            .peers
            .manage(fixtures::remote_tree::STUDIO_FP.to_owned());
        w.settings.peers.preview_machines = true;
    }),
    ("subagent-remote-open", |w| {
        pose_remote_tree(w, RemoteTreePose::RemoteOpen);
    }),
    // The same while its Remote does not answer: `unreachable` in the band, the banner over a stilled bar.
    ("subagent-remote-unreachable", |w| {
        pose_remote_tree(w, RemoteTreePose::RemoteUnreachable);
    }),
    // A peer-owned Subagent opened on the Server serving it, apart from its parent's tree: `from laptop` leading its
    // Title, and no Back.
    ("subagent-from-peer", |w| {
        pose_remote_tree(w, RemoteTreePose::FromPeer);
    }),
    // Queued Prompts stacked as cards over the composer, with the pointer resting over the first so its actions
    // ("Steer now", "Edit", cancel cross) stand on show.
    ("queued-prompts", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        fixtures::still_working(&mut snapshot);
        let first = shaman_protocol::PromptId::new();
        let second = shaman_protocol::PromptId::new();
        snapshot.prompts.push(shaman_protocol::Prompt {
            id: first,
            text: "Run cargo clippy across all targets after the tests pass".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            delivery: shaman_protocol::PromptDelivery::Queue,
            admission_order: shaman_protocol::PromptOrder(1),
            status: shaman_protocol::PromptStatus::Pending,
            withdrawal: None,
            author: None,
            taken: None,
            refused_in: None,
        });
        snapshot.prompts.push(shaman_protocol::Prompt {
            id: second,
            text: "Check the changelog entry for the new settings".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            delivery: shaman_protocol::PromptDelivery::Queue,
            admission_order: shaman_protocol::PromptOrder(2),
            status: shaman_protocol::PromptStatus::Pending,
            withdrawal: None,
            author: None,
            taken: None,
            refused_in: None,
        });
        fixtures::open(w, snapshot);
        w.queue.hovered = Some(first);
    }),
    // A steer its Provider refused standing first among the cards ("Waiting for this turn to end", offering "Edit"
    // and the cancel cross, and no "Steer now") ahead of a normal queued Prompt card.
    ("queued-prompts-refused-steer", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let (working, _) = fixtures::still_working(&mut snapshot);
        let refused = shaman_protocol::PromptId::new();
        let queued = shaman_protocol::PromptId::new();
        snapshot.prompts.push(shaman_protocol::Prompt {
            id: queued,
            text: "Summarize the diff once the build is green".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            delivery: shaman_protocol::PromptDelivery::Queue,
            admission_order: shaman_protocol::PromptOrder(1),
            status: shaman_protocol::PromptStatus::Pending,
            withdrawal: None,
            author: None,
            taken: None,
            refused_in: None,
        });
        snapshot.prompts.push(shaman_protocol::Prompt {
            id: refused,
            text: "Keep the existing key names in composer.rs".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            delivery: shaman_protocol::PromptDelivery::Steer,
            admission_order: shaman_protocol::PromptOrder(2),
            status: shaman_protocol::PromptStatus::Pending,
            withdrawal: None,
            author: None,
            taken: None,
            refused_in: Some(working),
        });
        fixtures::open(w, snapshot);
        w.queue.hovered = Some(refused);
    }),
    // Slash Command completion list standing as the head of the composer's box over the Transcript (picture with
    // `--size 1280x320 --settle` for a window too short for all ten rows).
    ("composer-completions-commands", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        snapshot.session.agent_selection = Some(shaman_protocol::AgentSelection {
            provider: shaman_protocol::ProviderId::new("codex"),
            model: shaman_protocol::ModelId::new("gpt-5.4"),
            options: Default::default(),
        });
        fixtures::conversation(&mut snapshot, 3);
        fixtures::open(w, snapshot);
        w.composer = rune::TextEdit::new("/");
        w.composer.focused = true;
        w.composed();
    }),
    ("composer-completions-references", |w| {
        let mut world = pose_pull_requests(w, shaman_protocol::SidebarRowDensity::Detailed);
        w.composer = rune::TextEdit::new("Compare #");
        w.composer.focused = true;
        w.composed();
        world.settle(w);
        w.sync_composer_completion_only();
    }),
    // Skill completion list over the Transcript while typing `$re` in a Prompt.
    ("composer-completions-skills", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        snapshot.session.agent_selection = Some(shaman_protocol::AgentSelection {
            provider: shaman_protocol::ProviderId::new("codex"),
            model: shaman_protocol::ModelId::new("gpt-5.4"),
            options: Default::default(),
        });
        fixtures::conversation(&mut snapshot, 3);
        fixtures::open(w, snapshot);
        if let Some(request) = w.skill_catalog_request() {
            w.load_skill_catalog(
                shaman_protocol::Origin::Local,
                request.clone(),
                sample_skill_catalog(&request),
            );
        }
        w.composer = rune::TextEdit::new("Check this diff with $re");
        w.composer.focused = true;
        w.composed();
    }),
    ("composer-model-mentions", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        snapshot.session.agent_selection = Some(shaman_protocol::AgentSelection {
            provider: shaman_protocol::ProviderId::new("codex"),
            model: shaman_protocol::ModelId::new("gpt-5.4"),
            options: Default::default(),
        });
        fixtures::conversation(&mut snapshot, 0);
        snapshot.messages[0].content =
            "Ask model:claude/claude-sonnet-4-6 to review the new parser.".into();
        snapshot.messages[1].content =
            "I used model:codex/gpt-5.4 for the first pass. Examples in code stay as written.\n\n`model:other/inline`\n\n~~~\nmodel:other/fenced\n~~~".into();
        fixtures::open(w, snapshot);
        w.model.model_picker_mut().adopt_catalog(
            shaman_protocol::Origin::Local,
            fixtures::sample_model_catalog(),
        );
        w.composer = rune::TextEdit::new("Compare model:codex/gpt-5.4 with &claude");
        w.composer.focused = true;
        w.composed();
    }),
    // A sent Prompt whose Skill Invocations stand in its bubble as the pills the composer drew them as.
    ("transcript-skill-invocations", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        fixtures::invoked(&mut snapshot);
        fixtures::open(w, snapshot);
    }),
    // A Skill Invocation standing in the composer draft as one atomic pill unit.
    ("composer-skill-pill", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        snapshot.session.agent_selection = Some(shaman_protocol::AgentSelection {
            provider: shaman_protocol::ProviderId::new("codex"),
            model: shaman_protocol::ModelId::new("gpt-5.4"),
            options: Default::default(),
        });
        fixtures::conversation(&mut snapshot, 3);
        fixtures::open(w, snapshot);
        if let Some(request) = w.skill_catalog_request() {
            let catalog = sample_skill_catalog(&request);
            let review = catalog.skills[0].clone();
            w.load_skill_catalog(shaman_protocol::Origin::Local, request, catalog);
            let pill_id = w.composer_pills.register_skill(&review);
            let mut edit = rune::TextEdit::new("Check this diff with ");
            edit.insert_pill(pill_id, "$review");
            edit.insert(" before merging");
            edit.focused = true;
            w.composer = edit;
            w.composed();
        }
    }),
    // Composer holding an uploaded Attachment (`[Image 1]`), an uploading Attachment (`[Image 2 · uploading…]`),
    // a Collapsed Paste (`[Paste 1: 4 lines]`), and the picture tray at the head of `composer-box`.
    ("composer-attachments", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        fixtures::conversation(&mut snapshot, 2);
        fixtures::open(w, snapshot);

        let png1 = crate::pictures::assets::solid_png(64, 48, [46, 125, 210]);
        let id1 = shaman_protocol::AttachmentId::of_bytes(&png1);
        w.model
            .drafts_mut()
            .record_upload(shaman_protocol::AttachmentDescriptor {
                id: id1.clone(),
                kind: shaman_protocol::AttachmentKind::Image {
                    width: 64,
                    height: 48,
                },
                mime_type: "image/png".to_owned(),
                byte_length: png1.len() as u64,
            });
        w.pictures.seed_ready(id1.clone(), png1);

        let png2: std::sync::Arc<[u8]> =
            std::sync::Arc::from(crate::pictures::assets::solid_png(64, 48, [220, 120, 42]));
        let paste_id = w.composer_attachments.allocate_paste();
        let preview = w.pictures.decode_preview_ready(png2.clone());
        let uploading_label = crate::composer::attachments::uploading_image_label(2);
        w.composer_attachments.insert_upload(
            paste_id,
            crate::composer::attachments::PendingUpload {
                draft: w.model.draft_in_view(),
                origin: Origin::Local,
                uploading_label: uploading_label.clone(),
                final_label: "[Image 2]".to_owned(),
                bytes: png2,
                preview: Some(preview),
                preview_ready_reported: true,
                visible: true,
            },
        );

        let pasted_text = "line one\nline two\nline three\nline four".to_owned();
        let paste_label = shaman_client_model::text_binding::paste_label(1, &pasted_text);

        let pill1 = w
            .composer_pills
            .register_uploaded_attachment(id1, "[Image 1]".to_owned());
        let pill2 = w
            .composer_pills
            .register_uploading_attachment(paste_id, "[Image 2]".to_owned());
        let pill3 =
            w.composer_pills
                .register_paste(paste_label.clone(), pasted_text, Default::default());

        let mut edit = rune::TextEdit::new("Compare ");
        edit.insert_pill(pill1, "[Image 1]");
        edit.insert(" with ");
        edit.insert_pill(pill2, &uploading_label);
        edit.insert(" and ");
        edit.insert_pill(pill3, &paste_label);
        edit.insert(" ");
        edit.focused = true;
        w.composer = edit;
        w.composed();
    }),
    // Main view covered by the drop veil while dragging pictures over an open Session.
    ("drop-veil", |w| {
        working(w, Platform::current());
        w.drop_hover(
            true,
            Some(&[
                fixtures::workspace().join("screenshot.png"),
                fixtures::workspace().join("diagram.webp"),
            ]),
        );
    }),
    // Landing covered by the drop veil while dragging a picture over the main view.
    ("drop-veil-landing", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        w.drop_hover(true, Some(&[fixtures::workspace().join("screenshot.png")]));
    }),
    // Main view covered by the refusal drop veil when dragging a picture toward an Unreachable Remote.
    ("drop-veil-unreachable", |w| {
        attached(w, Platform::current());
        listed(w);
        let studio = Origin::Remote("studio".to_owned());
        fixtures::landing_moved(w, studio.clone());
        fixtures::landing_in_repository(w);
        fixtures::mark_unreachable(w, studio.clone());
        w.model.present_recovery_now(&studio);
        w.drop_hover(true, Some(&[fixtures::workspace().join("screenshot.png")]));
    }),
    // A Turn at work with Groups off: a command opened onto all of its coloured output, under the Working Indicator.
    // `--theme light` and `--theme dark` picture it in both forms.
    ("command-colours", |w| {
        attached(w, Platform::current());
        let _ = w.model.apply(fixtures::settings_event(|settings| {
            settings.transcript.groups = shaman_protocol::GroupPosture::Off;
        }));
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        let (working, _) = fixtures::still_working(&mut snapshot);
        // Twelve seconds at work, on the window's own clock.
        snapshot.session.working_since = Some(shaman_protocol::SessionTimestamp(
            w.session_clock.now().0.saturating_sub(12_000),
        ));
        let coloured = fixtures::act(&mut snapshot, fixtures::coloured(working));
        fixtures::open(w, snapshot);
        w.toggle_turn(working);
        w.open_further(coloured);
        w.open_further(coloured);
    }),
    // A Session on its way open past its quiet time: the band names it from the listing, the main view says so.
    ("opening-loading", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        w.model.set_opening_loading_delay(std::time::Duration::ZERO);
        fixtures::on_its_way(w, open.id);
        let _ = w.model.apply(ClientEvent::OpeningLoadingDelayElapsed(
            std::time::Instant::now(),
        ));
    }),
    // A Session that failed to open: an error row with "Try again".
    ("opening-failed", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        fixtures::on_its_way(w, open.id);
        let _ = w.model.apply(ClientEvent::SessionAttachFailed(
            shaman_client_model::session::AttachFailure::other("The session could not be read"),
        ));
    }),
    // The first half second of a start: the band alone.
    ("opening", |w| {
        w.server = ServerStanding::opening();
    }),
    ("starting", |w| {
        w.server = ServerStanding::WholeWindow(WholeWindow::Starting(Starting::shown()));
    }),
    // Reading the shell's environment past 1.5 seconds.
    ("starting-reading-environment", |w| {
        w.server =
            ServerStanding::WholeWindow(WholeWindow::Starting(Starting::reading_environment()));
    }),
    ("start-failed", |w| {
        failed(w, Cause::Startup(StartupFailure::Exited), false);
    }),
    ("start-failed-log", |w| {
        failed(w, Cause::Startup(StartupFailure::Exited), true);
    }),
    ("start-failed-missing", |w| {
        let carried = PathBuf::from("target/debug/shaman");
        failed(w, Cause::Missing { carried }, false);
    }),
    // A run that ended once attached, the Server having started: its client stopped, or the open Session's stream
    // failed past mending.
    ("run-ended", |w| {
        failed(w, Cause::Ended, false);
    }),
    // A run that ended once attached as its open Session's stream sent what this app cannot read.
    ("session-unreadable", |w| {
        failed(w, Cause::SessionUnreadable, false);
    }),
    // A development build whose `shaman` was built from other source than the app.
    ("start-failed-wire", |w| {
        failed(w, Cause::AnotherRelease(AnotherRelease::Updated), false);
    }),
    // After a Manual stop, or a stop that landed while the app was starting or recovering.
    ("stopped", |w| stands(w, WholeWindow::Stopped)),
    // A `shaman` of another release serves the Channel, by the build of the `shaman` the app carries on disk now.
    ("another-release-updated", |w| {
        stands(w, WholeWindow::AnotherRelease(AnotherRelease::Updated));
    }),
    ("another-release-newer", |w| {
        stands(w, WholeWindow::AnotherRelease(AnotherRelease::ServerNewer));
    }),
    ("another-release-older", |w| {
        stands(w, WholeWindow::AnotherRelease(AnotherRelease::ServerOlder));
    }),
    // Opened from a path that does not last, in each platform's words.
    ("does-not-last-mac", |w| {
        w.platform = Platform::Mac;
        stands(w, WholeWindow::DoesNotLast(DoesNotLast::DiskImage));
    }),
    ("does-not-last-windows", |w| {
        w.platform = Platform::Windows;
        let temporary = PathBuf::from(r"C:\Users\someone\AppData\Local\Temp");
        stands(
            w,
            WholeWindow::DoesNotLast(DoesNotLast::Temporary(temporary)),
        );
    }),
    ("does-not-last-linux", |w| {
        w.platform = Platform::Linux;
        let temporary = PathBuf::from("/tmp");
        stands(
            w,
            WholeWindow::DoesNotLast(DoesNotLast::Temporary(temporary)),
        );
    }),
    // The Server was lost past its 1-second grace: reconnect overlay over a scrim, panes inert beneath it.
    ("reconnecting", |w| {
        working(w, Platform::current());
        lose_local_past_grace(w, None);
    }),
    // A recovery attempt failed outright: the overlay grows to show the last error, "Show log" and "Quit".
    ("reconnecting-failed", |w| {
        working(w, Platform::current());
        w.server_log = Some(PathBuf::from("~/.local/state/shaman/debug/server.log"));
        lose_local_past_grace(
            w,
            Some(shaman_client_model::events::RecoveryFailure::Exited),
        );
    }),
    // The Diff Sheet open when the Server is lost: stays beneath the reconnect overlay's scrim, inert.
    ("reconnecting-over-sheet", |w| {
        let edit = worked_edit(w);
        w.open_diff_sheet(edit);
        fixtures::deliver_edit_diff(w, edit, "src/transcript.rs");
        lose_local_past_grace(w, None);
    }),
    // The notice strip across the top of the main view after an unasked Server restart.
    ("notice-strip", |w| {
        working(w, Platform::current());
        let first = shaman_protocol::SessionId::new();
        let second = shaman_protocol::SessionId::new();
        let identity = |id: shaman_protocol::SessionId| shaman_protocol::ServerIdentity {
            instance_id: id.as_uuid(),
            pid: 1,
            protocol_version: shaman_protocol::PROTOCOL_VERSION,
            build_identity: "shaman-build-v1:test".to_owned(),
        };
        for id in [first, second] {
            let health =
                shaman_protocol::Health::new(identity(id), shaman_protocol::LifecycleState::Ready)
                    .with_onboarded(true);
            let _ = w.apply(ClientEvent::Lifecycle {
                event: Box::new(shaman_client_model::events::ManagedEvent::Connected(health)),
                moment: std::time::Instant::now(),
            });
        }
    }),
    // Desktop onboarding Step 1 (Providers): split guide with native, ACP, and detected provider cards.
    ("onboarding-providers", |w| {
        pose_onboarding(w, crate::onboarding::OnboardingStep::Providers, false);
    }),
    // Desktop onboarding Step 1 with the ACP Registry browser open inline.
    ("onboarding-registry", |w| {
        pose_onboarding(w, crate::onboarding::OnboardingStep::Providers, true);
    }),
    // Desktop onboarding Step 2 (Derivation): quick picks, model chips, and model options.
    ("onboarding-derivation", |w| {
        pose_onboarding(w, crate::onboarding::OnboardingStep::Derivation, false);
    }),
    // Desktop onboarding Step 3 (Workspace roots): configured roots list with Browse… button.
    ("onboarding-roots", |w| {
        pose_onboarding(w, crate::onboarding::OnboardingStep::WorkspaceRoots, false);
    }),
    // A Notice carrying an action button ("Show log") beside its close button.
    ("notice-strip-action", |w| {
        working(w, Platform::current());
        w.server_log = Some(PathBuf::from("~/.local/state/shaman/debug/server.log"));
        let mut snapshot = shaman_protocol::SettingsSnapshot::default();
        snapshot
            .diagnostics
            .push(shaman_protocol::SettingsDiagnostic {
                severity: shaman_protocol::SettingsDiagnosticSeverity::Warning,
                file: PathBuf::from("config.toml"),
                key: Some("appearance.mode".to_owned()),
                message: "ignored because unknown value: neon".to_owned(),
            });
        let _ = w.apply(ClientEvent::Lifecycle {
            event: Box::new(shaman_client_model::events::ManagedEvent::SettingsSnapshot(
                snapshot,
            )),
            moment: std::time::Instant::now(),
        });
    }),
    // Inline live visual PNG capture failed at runtime, raising a Notice offering Save as HTML.
    ("notice-strip-visual-capture-failed", |w| {
        pose_visual_interactive(w);
        let session = w.model.open().reference().cloned().unwrap_or_else(|| {
            shaman_protocol::SessionReference::new(
                Default::default(),
                shaman_protocol::SessionId::new(),
            )
        });
        let visual_id =
            shaman_protocol::VisualId::parse("vis_0123456789abcdef0123456789abcdef").unwrap();
        let visual = shaman_protocol::PublishVisualResult {
            visual_id: visual_id.clone(),
            title: "Build latency explorer".to_owned(),
            description: "Interactive chart comparing p50 and p95 build times across targets."
                .to_owned(),
            markdown_reference: visual_id.markdown_reference("Build latency explorer"),
            measurements: shaman_protocol::VisualMeasurements {
                viewport_width: 760,
                content_width: 760,
                content_height: 360,
                captured_height: 360,
                truncated: false,
                horizontal_overflow: false,
            },
            document_bytes: 4096,
            still_bytes: 24576,
            assets: Vec::new(),
        };
        w.notices.raise(crate::notice_strip::StripNotice {
            kind: crate::notice_strip::StripNoticeKind::VisualCaptureFailure,
            id: crate::notice_strip::StripNoticeId::VisualCaptureFailure(1),
            severity: shaman_client_model::notice::NoticeSeverity::Warning,
            text: "Could not capture live visual: GPU compositor surface unavailable. Save as standalone HTML instead."
                .to_owned(),
            action: Some(crate::notice_strip::NoticeAction::SaveVisualHtml {
                session,
                visual: Box::new(visual),
            }),
        });
    }),
    // Shell environment read fell back to the login shell alone (first grade).
    ("notice-strip-shell-fallback", |w| {
        working(w, Platform::current());
        w.land_shell_environment(crate::shell_env::ShellEnvOutcome::FellShort {
            grade: crate::shell_env::ShellEnvGrade::LoginFallback,
            cause: crate::shell_env::ShellEnvCause::TimedOut,
        });
    }),
    // Shell environment read failed completely (second grade).
    ("notice-strip-shell-failed", |w| {
        working(w, Platform::current());
        w.land_shell_environment(crate::shell_env::ShellEnvOutcome::FellShort {
            grade: crate::shell_env::ShellEnvGrade::Failed,
            cause: crate::shell_env::ShellEnvCause::ShellNotSupported(Some("nushell".to_owned())),
        });
    }),
    // Left for this machine's Landing after a Remote removed this machine, with the Session's draft moved home.
    ("notice-strip-pairing-ended", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        let studio = shaman_protocol::Origin::Remote("studio".to_owned());
        fixtures::remotes(
            w,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
        fixtures::landing_moved(w, studio.clone());
        let session = fixtures::session();
        let snap = fixtures::snapshot(&session, "Deploy check");
        let reference = shaman_protocol::SessionReference::new(studio.clone(), session.id);
        fixtures::open(w, snap);
        w.model
            .drafts_mut()
            .draft_mut(shaman_client_model::draft::DraftKey::Session(reference))
            .replace(0..0, "Draft carried home from studio");
        let _ = w.apply(ClientEvent::Catalog {
            origin: studio,
            event: Box::new(shaman_client_model::events::ManagedEvent::RemoteFailed {
                status: shaman_protocol::RemoteStatus::Revoked,
                message: "Remote revoked this pairing".to_owned(),
            }),
            moment: std::time::Instant::now(),
        });
        w.model.clear_composer_line();
        w.show_draft();
    }),
    // Left for this machine's Landing because a Remote runs an older Shaman (its Pairing still stands).
    ("notice-strip-remote-incompatible", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        let studio = shaman_protocol::Origin::Remote("studio".to_owned());
        fixtures::remotes(
            w,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
        fixtures::landing_moved(w, studio.clone());
        let _ = w.apply(ClientEvent::Catalog {
            origin: studio,
            event: Box::new(shaman_client_model::events::ManagedEvent::RemoteFailed {
                status: shaman_protocol::RemoteStatus::Behind,
                message: "Remote runs an older Shaman".to_owned(),
            }),
            moment: std::time::Instant::now(),
        });
        w.model.clear_composer_line();
        w.show_draft();
    }),
    ("notice-strip-relay", |w| {
        working(w, Platform::current());
        let lapse = uuid::Uuid::from_u128(42);
        let listing = fixtures::lapsed_relay(w, Some(lapse));
        fixtures::relay_listing(w, listing);
        w.sync_notices();
        let address = "https://relay.example";
        let _ = w.model.take_login_claims();
        assert!(w.model.accept_login_claim(address, lapse, true));
        w.raise_login_notice(address.into(), lapse);
    }),
    // This machine keeps its identity key in software where hardware could keep it instead.
    ("notice-strip-identity", |w| {
        working(w, Platform::current());
        let _ = w.apply(ClientEvent::Lifecycle {
            event: Box::new(shaman_client_model::events::ManagedEvent::IdentityStanding(
                shaman_protocol::IdentityStanding {
                    review: Some([1; 32]),
                    backing: shaman_protocol::IdentityBacking::Software {
                        tier: shaman_protocol::SoftwareFallbackTier::System,
                        fingerprint: "sha256:soft".to_owned(),
                        hardware_available: true,
                        notice_dismissed: false,
                    },
                    allow_software: None,
                    release_build: true,
                    blast_radius: shaman_protocol::IdentityBlastRadius::default(),
                    startup_serving_blocked: None,
                    runtime_permanent_failure: None,
                    record: None,
                    upgrade_offer: None,
                    software_consent: None,
                },
            )),
            moment: std::time::Instant::now(),
        });
    }),
    // "Restart server" confirmation dialog (idle) with working Sessions that will be interrupted.
    ("restart-confirm", |w| {
        working(w, Platform::current());
        let first = fixtures::session();
        let second = fixtures::session();
        let now = w.session_clock.now();
        fixtures::listing(
            w,
            vec![
                fixtures::standing(
                    fixtures::listed_at(&first, "Refactor transport", now),
                    shaman_protocol::SessionStanding::Working,
                    now,
                ),
                fixtures::standing(
                    fixtures::listed_at(&second, "Write integration tests", now),
                    shaman_protocol::SessionStanding::Working,
                    now,
                ),
            ],
        );
        w.open_restart_dialog();
    }),
    // "Restart server" confirmation dialog while the Landing stands on a Remote.
    ("restart-confirm-remote", |w| {
        attached(w, Platform::current());
        let local = fixtures::session();
        let now = w.session_clock.now();
        fixtures::listing(
            w,
            vec![fixtures::standing(
                fixtures::listed_at(&local, "Local task", now),
                shaman_protocol::SessionStanding::Working,
                now,
            )],
        );
        fixtures::remotes(
            w,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
        w.move_landing(Origin::Remote("studio".to_owned()));
        w.open_restart_dialog();
    }),
    // "Restart server" confirmation dialog with its button busy while reading the shell's environment.
    ("restart-reading", |w| {
        working(w, Platform::current());
        w.land_restart_stage(shaman_managed_client::RestartStage::ReadingEnvironment);
    }),
    // Reconnect overlay reading "Restarting Shaman…" with no grace while replacing the Server.
    ("restarting", |w| {
        working(w, Platform::current());
        w.land_restart_stage(shaman_managed_client::RestartStage::Stopping);
    }),
    // The software update's quiet pill in the band, beside the Command Palette's button: an update staged and ready.
    ("update-pill", |w| {
        working(w, Platform::current());
        fixtures::update::stand(w, fixtures::update::snapshot(fixtures::update::ready()));
    }),
    // The pill while the release downloads.
    ("update-pill-downloading", |w| {
        working(w, Platform::current());
        fixtures::update::stand(
            w,
            fixtures::update::snapshot(fixtures::update::downloading(42)),
        );
    }),
    // The popover the pill drops, without a scrim: a staged update, signed and verified, ready to install.
    ("update-popover", |w| {
        working(w, Platform::current());
        fixtures::update::stand(w, fixtures::update::snapshot(fixtures::update::ready()));
        w.toggle_update_popover();
    }),
    // The popover over a release found but not downloaded, as `updates.mode` "check only" leaves one.
    ("update-popover-available", |w| {
        working(w, Platform::current());
        fixtures::update::stand(w, fixtures::update::snapshot(fixtures::update::available()));
        w.toggle_update_popover();
    }),
    // The popover over a release Homebrew is to install, with its command to copy.
    ("update-popover-manual", |w| {
        working(w, Platform::current());
        fixtures::update::stand(w, fixtures::update::snapshot(fixtures::update::manual()));
        w.toggle_update_popover();
    }),
    // The popover after a download the reader asked for failed, with "Retry".
    ("update-popover-failed", |w| {
        working(w, Platform::current());
        fixtures::update::stand(w, fixtures::update::snapshot(fixtures::update::failed()));
        w.toggle_update_popover();
    }),
    // The split sheet: every release the update brings beside the rail of what it is and what may be done.
    ("update-sheet", |w| {
        working(w, Platform::current());
        fixtures::update::stand(w, fixtures::update::snapshot(fixtures::update::ready()));
        w.open_update_sheet();
    }),
    // The split sheet while the release downloads.
    ("update-sheet-downloading", |w| {
        working(w, Platform::current());
        fixtures::update::stand(
            w,
            fixtures::update::snapshot(fixtures::update::downloading(42)),
        );
        w.open_update_sheet();
    }),
    // The confirmation an apply is asked through, with two Sessions working on this machine it interrupts.
    ("update-confirm", |w| {
        working(w, Platform::current());
        fixtures::update::stand(w, fixtures::update::snapshot(fixtures::update::ready()));
        w.open_update_sheet();
        w.open_update_confirm();
        w.take_update_answer(shaman_client_model::update::UpdateAnswer::LocalWork(Some(
            vec![
                "Refactor transport".to_owned(),
                "Write integration tests".to_owned(),
            ],
        )));
    }),
    // The confirmation while the Landing stands on a Remote, whose Sessions it leaves be.
    ("update-confirm-remote", |w| {
        attached(w, Platform::current());
        fixtures::remotes(
            w,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
        w.move_landing(Origin::Remote("studio".to_owned()));
        fixtures::update::stand(w, fixtures::update::snapshot(fixtures::update::ready()));
        w.open_update_confirm();
        w.take_update_answer(shaman_client_model::update::UpdateAnswer::LocalWork(Some(
            Vec::new(),
        )));
    }),
    // The overlay an apply is watched through, its helper replacing the installed app.
    ("update-applying", |w| {
        working(w, Platform::current());
        fixtures::update::applying(w, shaman_protocol::update::ApplyPhase::Replacing);
    }),
    // The overlay while the helper puts the old version back, the new one having failed to start.
    ("update-applying-rolling-back", |w| {
        working(w, Platform::current());
        fixtures::update::applying(w, shaman_protocol::update::ApplyPhase::RollingBack);
    }),
    // Shaman updated under the window, which is still open a while after quitting for the new build.
    ("update-updated", |w| {
        working(w, Platform::current());
        fixtures::update::applying(w, shaman_protocol::update::ApplyPhase::Relaunching);
        w.update.handover = Some(crate::update::Handover {
            target: fixtures::update::TARGET.to_owned(),
            since: Some(0.0),
            still_open: true,
        });
    }),
    // The rollback's Notice in the notice strip, with "Show log", after an apply that failed to start.
    ("update-rollback-notice", |w| {
        working(w, Platform::current());
        fixtures::update::rolled_back(w);
    }),
    // The settings view's General tab headed by the "Software update" card, an update ready, `updates.mode` beneath.
    ("settings-update-card", |w| {
        working(w, Platform::current());
        fixtures::update::stand(w, fixtures::update::snapshot(fixtures::update::ready()));
        w.settings.pose_open();
    }),
    // The Command Palette open at top centre under the band with nothing typed, showing its groups and dimmed reasons.
    ("palette", |w| {
        working(w, Platform::current());
        w.open_palette();
    }),
    // The Command Palette filtered by a query: enabled rows, dimmed rows, and TUI commands reading "in the terminal".
    ("palette-query", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        w.open_palette();
        w.palette.search = rune::TextEdit::new("s");
        w.palette.search.focused = true;
        w.model.command_palette_mut().set_query("s");
    }),
    // An open working Remote Session whose Remote stopped answering past its 1-second grace: `unreachable` in the
    // band, stilled "Working when studio last answered", standing composer line with "Try again", draft kept.
    ("unreachable-open", |w| {
        pose_unreachable_remote_open(w, None);
    }),
    // An open Remote Session whose Relay needs a login: standing composer line with "Log in to reconnect" and the
    // TUI's full sentence wrapped beneath, plus the Sidebar's `[unreachable]` row with "login needed".
    ("unreachable-login-needed", |w| {
        pose_unreachable_remote_open(
            w,
            Some(shaman_protocol::UnreachableReason::RelayLoginNeeded {
                relay: "https://relay.example".to_owned(),
            }),
        );
        let listing = fixtures::lapsed_relay(w, None);
        fixtures::relay_listing(w, listing);
    }),
    ("unreachable-different-accounts", |w| {
        let account = shaman_protocol::RelayAccount {
            username: "alex".into(),
            provider: "github".into(),
        };
        pose_unreachable_remote_open(
            w,
            Some(shaman_protocol::UnreachableReason::RelayDifferentAccounts {
                relay: "https://relay.example".into(),
                account: Box::new(account.clone()),
            }),
        );
        let mut listing = fixtures::lapsed_relay(w, None);
        listing.relays[0].account = Some(account);
        listing.relays[0].state = shaman_protocol::RelayState::LoggedIn;
        fixtures::relay_listing(w, listing);
    }),
    ("unreachable-wrong-identity", |w| {
        pose_unreachable_remote_open(w, None);
        w.land_remote_connectivity_checked(
            "studio".into(),
            Ok(shaman_protocol::RemoteHealth {
                status: shaman_protocol::RemoteStatus::Unavailable,
                wrong_pin: true,
                protocol_version: None,
                host: None,
                unreachable: None,
            }),
        );
    }),
    // An unheld Remote Session waiting to open while its Remote is Unreachable.
    ("unreachable-waiting-open", |w| {
        attached(w, Platform::current());
        let remote = Origin::Remote("studio".to_owned());
        fixtures::remotes(
            w,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
        let session = fixtures::session();
        let now = w.session_clock.now();
        fixtures::landing_moved(w, remote.clone());
        fixtures::listing(
            w,
            vec![fixtures::listed_at(
                &session,
                "Remote architecture review",
                now,
            )],
        );
        pose_remote_unreachable_past_grace(w, &remote, None);
        w.open_session(SessionReference::new(remote, session.id));
    }),
    // A Provisional Session caught on its way when its Remote stopped answering.
    ("unreachable-provisional", |w| {
        attached(w, Platform::current());
        let remote = Origin::Remote("studio".to_owned());
        fixtures::remotes(
            w,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
        fixtures::landing_moved(w, remote.clone());
        fixtures::landing_in_repository(w);
        w.composer.text = "Run the remote build suite".to_owned();
        w.composed();
        w.submit(shaman_protocol::PromptDelivery::Queue);
        pose_remote_unreachable_past_grace(w, &remote, None);
    }),
    // The Landing on an Unreachable Remote: `unreachable` in the band and standing composer line.
    ("unreachable-landing", |w| {
        attached(w, Platform::current());
        let remote = Origin::Remote("studio".to_owned());
        fixtures::remotes(
            w,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
        fixtures::landing_moved(w, remote.clone());
        fixtures::landing_in_repository(w);
        pose_remote_unreachable_past_grace(w, &remote, None);
    }),
    // The Workspace Picker standing open when the Landing's Remote stops answering: inline dialog banner, rows kept.
    ("unreachable-dialog", |w| {
        attached(w, Platform::current());
        let remote = Origin::Remote("studio".to_owned());
        fixtures::remotes(
            w,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
        fixtures::landing_moved(w, remote.clone());
        fixtures::landing_in_repository(w);
        pose_workspace_picker(w);
        pose_remote_unreachable_past_grace(w, &remote, None);
    }),
    // A Prompt with one Attachment (220 pt wide) and an Agent Message naming one Picture by a code span (one 220 pt
    // tile beneath).
    ("pictures-one-tile", |w| {
        pose_pictures_one_tile(w);
    }),
    // A Prompt with two Attachments (116 pt wide each) and an Agent Message naming three Pictures by links and code
    // spans (three 116 pt tiles beneath, with a repeated Picture deduplicated to one tile).
    ("pictures-several-tiles", |w| {
        pose_pictures_several_tiles(w);
    }),
    // An Agent Message drawing a Picture inline via `![...](...)` and also linking to the same Picture: inline image
    // stands at its own size up to the column width, with no duplicate tile beneath.
    ("pictures-inline-no-tile", |w| {
        pose_pictures_inline_no_tile(w);
    }),
    // Frames for every non-ready picture state: loading at natural size, failed with "Try again", not kept ("Picture
    // not found"), past 8,192 px ("Too tall to show"), and a web URL left as a link.
    ("pictures-states", |w| {
        pose_pictures_states(w);
    }),
    // Rune's full-window image viewer open over a Session with several pictures, showing the zoom bar and pill.
    ("pictures-viewer", |w| {
        pose_pictures_viewer(w);
    }),
    // An opened Tool Call row showing its output, a kept picture beneath it, an oversize frame ("Too tall to show"),
    // grouped not-kept lines of words with no frame, and an unentered non-text part count.
    ("pictures-tool-call", |w| {
        pose_pictures_tool_call(w);
    }),
    // The unified Model Picker open over an open Session: Claude Models on the left, catalog entry with warning box,
    // prices, limits, Model Options and Approval Posture rows on the right.
    ("model-picker", |w| {
        pose_model_picker_session(w, false, false);
    }),
    // The Model Picker open on the Landing: every enabled Provider listed, including an unavailable Provider with its
    // reason, fix, retry row, and disabled Models.
    ("model-picker-landing", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        let catalog = fixtures::sample_model_catalog();
        w.model
            .model_picker_mut()
            .adopt_catalog(Origin::Local, catalog);
        w.open_model_picker();
    }),
    // The Model Picker in a window too narrow for two columns: stacked single-column layout.
    ("model-picker-narrow", |w| {
        pose_model_picker_session(w, true, false);
    }),
    // The Model Picker with a catalog still loading (nothing cached yet).
    ("model-picker-loading", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        w.open_model_picker();
    }),
    // The Model Picker on a Session whose Approval Posture carries a value this build does not know.
    ("model-picker-unknown-posture", |w| {
        pose_model_picker_session(w, false, true);
    }),
    // The settings view over the window with two pinned rows (dot, "Reset", and rail pinned count shown).
    ("settings", |w| {
        pose_settings_view(w, None);
    }),
    // The settings view at medium width (~660 pt): fixed 44 pt horizontal pill strip with side-by-side Setting rows.
    ("settings-medium", |w| {
        pose_settings_view(w, Some(660.0));
    }),
    // The settings view below 560 points wide: pill strip above controls stacked beneath each row's label and description.
    ("settings-narrow", |w| {
        pose_settings_view(w, Some(520.0));
    }),
    // The permission warning at the foot of General on macOS.
    ("settings-notifications-blocked", |w| {
        pose_settings_view(w, None);
        w.platform = Platform::Mac;
        w.settings.preview_scroll_bottom = true;
        w.settings
            .notification_permission
            .pose(rune_notify::Permission::Denied);
    }),
    // The settings view with a whole-file Config Document error banner, both per-key inline diagnostic tones
    // (Warning and AtNextStart), rail diagnostic dots, and an expanded metadata disclosure.
    ("settings-diagnostics", |w| {
        pose_settings_diagnostics(w);
    }),
    // The settings view's Source control group showing `workspace.roots` with inline entry rows, add bar, and Browse….
    ("settings-source-control", |w| {
        pose_settings_source_control(w);
    }),
    ("settings-orchestration", |w| {
        pose_broker_and_remote_settings(w, shaman_protocol::settings::SettingGroup::Orchestration);
    }),
    ("settings-serving-confirm", |w| pose_serving(w, None, false)),
    ("settings-serving-starting", |w| pose_serving(w, None, true)),
    ("settings-invite-replacement", |w| {
        pose_invite_ways(w, "ways");
        w.model.cancel_invite_ways();
        let live = shaman_protocol::LiveInvite {
            expires_at: std::time::UNIX_EPOCH
                + std::time::Duration::from_millis(w.session_clock.now().0 + 600_000),
            grant: shaman_protocol::PeerGrantPreset::Observe.grant(),
            ways: vec![shaman_protocol::Way::Wsl { port: 50000 }],
            network: None,
            configured_hostnames: vec![],
            automatic_addresses: vec![],
        };
        let _ = w.model.apply(ClientEvent::Lifecycle {
            event: Box::new(shaman_client_model::events::ManagedEvent::InviteStanding(
                shaman_protocol::InviteStanding {
                    serial: 7,
                    live: Some(Box::new(live)),
                    ..Default::default()
                },
            )),
            moment: std::time::Instant::now(),
        });
        w.model.begin_invite_ways();
    }),
    ("interactive-send-ready", |w| {
        pose_interactive_sender(w, false)
    }),
    ("interactive-sending", |w| pose_interactive_sender(w, true)),
    ("interactive-receive-ready", |w| {
        pose_interactive_receiver(w, false)
    }),
    ("interactive-receiving", |w| {
        pose_interactive_receiver(w, true)
    }),
    ("interactive-sender-first", |w| {
        pose_exchange(w, "interactive-sender-first")
    }),
    ("interactive-sender-second", |w| {
        pose_exchange(w, "interactive-sender-second")
    }),
    ("interactive-recipient-first", |w| {
        pose_exchange(w, "interactive-recipient-first")
    }),
    ("interactive-recipient-second", |w| {
        pose_exchange(w, "interactive-recipient-second")
    }),
    ("interactive-uncertain", |w| {
        pose_exchange(w, "interactive-uncertain")
    }),
    ("interactive-invalid", |w| {
        pose_exchange(w, "interactive-invalid")
    }),
    ("interactive-submitted", |w| {
        pose_exchange(w, "interactive-submitted")
    }),
    ("interactive-wrong-code", |w| {
        pose_exchange(w, "interactive-wrong-code")
    }),
    ("interactive-sent", |w| pose_exchange(w, "interactive-sent")),
    ("interactive-timed-out", |w| {
        pose_exchange(w, "interactive-timed-out")
    }),
    ("interactive-recipient-submitted", |w| {
        pose_exchange(w, "interactive-recipient-submitted")
    }),
    ("interactive-busy", |w| {
        pose_interactive_receiver(w, false);
        let _ = w.model.apply(ClientEvent::Lifecycle {
            event: Box::new(shaman_client_model::events::ManagedEvent::InteractiveBusy(
                true,
            )),
            moment: std::time::Instant::now(),
        });
    }),
    ("settings-invite-handoff", |w| pose_handoff(w, None)),
    ("settings-invite-qr", |w| {
        pose_handoff(w, Some(crate::invite::example()))
    }),
    ("settings-invite-qr-overflow", |w| {
        let ways = (1..=15)
            .map(|n| {
                shaman_protocol::Way::Relay(format!(
                    "https://relay{n}.example.com/{}",
                    "x".repeat(200)
                ))
            })
            .collect();
        pose_handoff(w, Some(crate::invite::example_with_ways(ways)));
    }),
    ("settings-invite-permissions", |w| {
        pose_invite_ways(w, "ways");
        w.model.edit_issuance(|draft| draft.expanded = true);
    }),
    ("settings-invite-addresses", |w| {
        pose_invite_addresses(w, false)
    }),
    ("settings-invite-address-error", |w| {
        pose_invite_addresses(w, true)
    }),
    ("settings-invite-ways", |w| pose_invite_ways(w, "ways")),
    ("settings-invite-empty", |w| pose_invite_ways(w, "empty")),
    ("settings-invite-wsl", |w| pose_invite_ways(w, "wsl")),
    ("settings-invite-unreachable", |w| {
        pose_invite_ways(w, "unreachable")
    }),
    ("settings-invite-lapsed", |w| pose_invite_ways(w, "lapsed")),
    ("settings-invite-expanded", |w| {
        pose_invite_ways(w, "expanded")
    }),
    ("settings-serving-running", |w| {
        pose_serving(
            w,
            Some(shaman_protocol::ListenerState::Open {
                address: "192.168.1.5:8443".parse().unwrap(),
            }),
            false,
        )
    }),
    ("settings-serving-partial", |w| {
        pose_serving(
            w,
            Some(shaman_protocol::ListenerState::Failed {
                reason: "Address already in use".into(),
            }),
            false,
        )
    }),
    ("settings-identity-recovery", |w| {
        pose_broker_and_remote_settings(w, shaman_protocol::settings::SettingGroup::RemoteAccess);
        use shaman_client_model::events::ManagedEvent;
        fixtures::peers(w, vec![]);
        fixtures::remotes(w, vec![]);
        let ManagedEvent::IdentityStanding(mut standing) = fixtures::identity_standing() else {
            unreachable!()
        };
        standing.record = Some(shaman_protocol::LocalIdentityRecordState::Unusable {
            storage: Some("In the login keychain".into()),
            algorithm: Some("ML-DSA-87".into()),
            fingerprint: Some("abcd".repeat(16)),
            detail: "The signing key was permanently lost.".into(),
        });
        standing.blast_radius = shaman_protocol::IdentityBlastRadius {
            peers: 2,
            remotes: 1,
            relay_logins: 1,
        };
        let _ = w.apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::IdentityStanding(standing)),
            moment: std::time::Instant::now(),
        });
        w.open_identity_upgrade_confirmation(&mut rune::Tx::default());
    }),
    ("settings-identity-setup", |w| {
        use shaman_client_model::identity_step::{IdentityUse, RequestingOverlay};
        pose_broker_and_remote_settings(w, shaman_protocol::settings::SettingGroup::RemoteAccess);
        w.model
            .identity_step
            .start(RequestingOverlay::Settings, IdentityUse::Create, true, true);
    }),
    ("settings-remote-access", |w| {
        pose_broker_and_remote_settings(w, shaman_protocol::settings::SettingGroup::RemoteAccess);
    }),
    ("settings-wsl", |w| {
        pose_broker_and_remote_settings(w, shaman_protocol::settings::SettingGroup::RemoteAccess);
        w.platform = Platform::Windows;
        w.settings.preview_scroll_bottom = false;
    }),
    ("settings-remote-saving", |w| {
        access::pose_edit(w, false);
        w.model.remote_editor().cycle_icon(true);
        w.model.save_remote();
    }),
    ("settings-remote-icons", |w| {
        access::pose_edit(w, false);
        w.settings.remote_icon_query = rune::TextEdit::new("md-bug");
    }),
    ("settings-connection-details", |w| {
        access::pose_peers(w);
        let remote = w.model.remotes().listed()[0].clone();
        w.settings.peers.manage(remote.fingerprint);
        w.toggle_remote_details(&remote.name);
        use shaman_protocol::{
            ActiveConnectionDetail, RemoteConnectivitySnapshot, ServingPathKind,
        };
        w.settings
            .serving
            .set_connectivity_for_test(RemoteConnectivitySnapshot {
                remote: remote.name,
                selected_work_path: Some(ServingPathKind::RelayQuic),
                connections: vec![ActiveConnectionDetail {
                    path: ServingPathKind::RelayQuic,
                    connections: 1,
                    carrying_selected_work: true,
                    this_device_carrier: None,
                    remote_carrier: None,
                }],
                validated_backup: Some(ServingPathKind::DirectTcp),
                last_check_age_ms: Some(4200),
                ..Default::default()
            });
    }),
    ("settings-remote-edit", |w| access::pose_edit(w, false)),
    ("settings-remote-invalid", |w| access::pose_edit(w, true)),
    ("settings-relays", |w| access::pose_relays(w, false, false)),
    ("settings-relay-pinned", |w| {
        access::pose_relays(w, true, false)
    }),
    ("settings-relay-expired", access::pose_expired_login),
    ("settings-relay-login", |w| access::pose_login(w, false)),
    ("settings-relay-browser-failed", |w| {
        access::pose_login(w, true)
    }),
    ("settings-relay-serving", |w| {
        access::pose_relays(w, true, false);
        w.model.review_relay_serving("https://relay.example", false);
    }),
    ("settings-relay-removal", |w| {
        access::pose_relays(w, false, true)
    }),
    // Paired machines with mutual and one-way access, including a paused peer.
    ("settings-peers", |w| {
        access::pose_peers(w);
    }),
    // A Peer's access being edited, its agents' taken away: the editor, and what saving it stops.
    ("notice-strip-offer", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Notice)
    }),
    ("settings-peer-offer-review", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Review)
    }),
    ("settings-peer-offer-waiting", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Waiting)
    }),
    ("settings-peer-offer-redeeming", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Redeeming)
    }),
    ("settings-peer-offer-check", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Check)
    }),
    ("settings-peer-offer-withdraw", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Withdraw)
    }),
    ("settings-peer-offer-paused", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Paused)
    }),
    ("settings-peer-offer-decline", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Decline)
    }),
    ("settings-peer-offer-cancel", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Cancel)
    }),
    ("settings-peer-offer-error", |w| {
        access::pose_offer(w, crate::settings::peers::offers::Pose::Error)
    }),
    ("settings-peer-resume", access::pose_peer_resume),
    ("settings-peer-confirm", |w| {
        access::pose_peer_edited(w);
        w.save_peer_edit();
    }),
    ("settings-peer-edit", |w| {
        access::pose_peer_edited(w);
    }),
    ("settings-access-discard", |w| {
        access::pose_peer_edited(w);
        w.settings.switch = Some(crate::settings::switch::Destination::Group(
            shaman_protocol::settings::SettingGroup::General,
        ));
    }),
    // The confirmations before one Peer is removed, and before all of them are.
    ("settings-remote-removal", |w| {
        access::pose_peers(w);
        w.settings
            .peers
            .pose_remote_removal(&w.model.remotes().listed()[0]);
    }),
    ("settings-wsl-removal", |w| {
        use shaman_protocol::wsl::{WslDistroState, WslStoppedKind};
        access::pose_peers(w);
        w.platform = Platform::Windows;
        let mut ubuntu = wsl_scene_distro(
            "Ubuntu",
            2,
            true,
            WslDistroState::PairedStopped {
                reason: WslStoppedKind::Dormant,
            },
        );
        let remote = &w.model.remotes().listed()[0];
        ubuntu.remote_name = Some(remote.name.clone());
        ubuntu.paired_back = true;
        w.settings.peers.pose_remote_removal(remote);
        w.model.wsl_mut().hear(wsl_scene_snapshot(vec![ubuntu]));
    }),
    ("settings-end-invite", |w| {
        access::pose_peers(w);
        let _ = w
            .model
            .apply(shaman_client_model::entrance::ClientEvent::Lifecycle {
                event: Box::new(shaman_client_model::events::ManagedEvent::InviteStanding(
                    shaman_protocol::InviteStanding {
                        bound: vec![],
                        serial: 1,
                        state: shaman_protocol::InviteState::Standing,
                        live: None,
                        redeemed_by: None,
                    },
                )),
                moment: std::time::Instant::now(),
            });
        w.settings.peers.pose_end_invite();
    }),
    ("settings-pending-removal", |w| {
        access::pose_peers(w);
        let _ = w
            .model
            .apply(shaman_client_model::entrance::ClientEvent::Lifecycle {
                event: Box::new(shaman_client_model::events::ManagedEvent::InviteStanding(
                    shaman_protocol::InviteStanding {
                        bound: vec![],
                        serial: 1,
                        state: shaman_protocol::InviteState::Standing,
                        live: None,
                        redeemed_by: None,
                    },
                )),
                moment: std::time::Instant::now(),
            });
        crate::fixtures::peers(w, vec![]);
        w.settings
            .peers
            .pose_removal(None, w.model.inbound_review());
    }),
    ("settings-peer-removal", |w| {
        access::pose_peer_removal(w, false);
    }),
    ("settings-peers-removal", |w| {
        access::pose_peer_removal(w, true);
    }),
    // Connection-sharing expansion review, pending offline withdrawal warning, and refusal.
    ("settings-peer-sharing-review", |w| {
        access::pose_peer_sharing_review(w);
    }),
    ("settings-peer-sharing-warning", |w| {
        access::pose_peer_sharing_warning(w);
    }),
    ("settings-peer-sharing-refusal", |w| {
        access::pose_peer_sharing_refusal(w);
    }),
    // Granting network:read on a peer: inline disclosure + local eligible-relationships preview.
    ("settings-peer-network-read-review", |w| {
        access::pose_peer_network_read_review(w);
    }),
    // Fleet-wide Network sharing settings, bulk expansion reviews, and refusal.
    ("settings-network-sharing", |w| {
        access::pose_network_sharing(w);
    }),
    ("settings-network-sharing-bulk-read", |w| {
        access::pose_network_sharing_bulk_read(w);
    }),
    ("settings-network-sharing-bulk-share", |w| {
        access::pose_network_sharing_bulk_share(w);
    }),
    ("settings-network-sharing-refusal", |w| {
        access::pose_network_sharing_refusal(w);
    }),
    // A Remote's Session that may only be read, an Approval waiting in it: the line in the composer's place, no panel.
    ("access-read-only", |w| {
        access::pose_read_only(w);
    }),
    ("access-read-only-landing", |w| {
        access::pose_read_only_landing(w);
    }),
    // A Remote that paused this side: an open Transcript kept as last read, and one slim row for its Sessions.
    ("access-paused", |w| {
        access::pose_paused(w);
    }),
    ("access-paused-landing", |w| {
        access::pose_paused_landing(w);
    }),
    // The Sidebar's scope selector saying what each Remote lets this side do.
    ("access-scope-menu", |w| {
        access::pose_scope_menu(w);
    }),
    // A Session past this side's limit: why nothing may be sent, and one press that brings it down.
    ("access-above-ceiling", |w| {
        access::pose_above_ceiling(w);
    }),
    // A Landing whose Provider's Setting the limit lowers: its posture reads "(capped)".
    ("access-landing-capped", |w| {
        access::pose_capped_landing(w);
    }),
    // The Model Picker's postures past the limit, then an ACP Provider's mode, disabled with why.
    ("access-model-picker", |w| {
        access::pose_capped_picker(w, PostureCeiling::Routine, false);
    }),
    ("access-model-picker-mode", |w| {
        access::pose_capped_picker(w, PostureCeiling::Routine, true);
    }),
    // A limit this build does not know, from a Remote newer than it: the tag, and the postures that may be past it saying what
    // to update.
    ("access-unknown-limit", |w| {
        access::pose_capped_picker(w, PostureCeiling::Unknown, false);
    }),
    // The Workspace Picker and the metrics view of a Remote that allows neither browsing nor usage.
    ("access-no-browsing", |w| {
        access::pose_no_browsing(w);
    }),
    ("access-no-metrics", |w| {
        access::pose_no_metrics(w);
    }),
    // A remote Subagent whose posture was lowered to this side's limit: "(capped)" on its bar.
    ("access-subagent-capped", |w| {
        access::pose_capped_subagent(w);
    }),
    // A Session a Remote refused to begin for what this side may not do: no "Try again", the Prompt in the composer.
    ("access-forbidden-beginning", |w| {
        access::pose_forbidden_beginning(w);
    }),
    // The settings view on Experimental showing `compaction.scheduled.minimumPenalty` with its live `$X.YY` preview.
    ("settings-experimental", |w| {
        pose_settings_experimental(w);
    }),
    // The settings view's Providers group, `920×680 pt`: every kind of Provider listed, an ACP Registry install with an
    // update offered selected.
    ("settings-providers", |w| {
        pose_providers(w, "opencode");
    }),
    // Updating a Provider from its detail where the ACP Registry quarantined what it installs: the question stands in
    // the update button's place.
    ("settings-provider-update-quarantine", |w| {
        pose_providers(w, "opencode");
        w.settings.providers.pose_update_question(
            "opencode",
            shaman_client_model::provider_management::UpdateQuestion {
                version: "1.5.0".to_owned(),
                quarantine: Some("Ships an unsigned updater.".to_owned()),
                offline: false,
            },
        );
    }),
    // The Providers tab on a Native Provider: its Approval Posture as plain words beside each spelling, and Codex's
    // reasoning summary changed from its default.
    ("settings-providers-native", |w| {
        pose_providers(w, "codex");
    }),
    // The Providers tab on a Provider defined by hand over a binary found on this machine, with the note an edit left
    // Working Sessions.
    ("settings-providers-manual", |w| {
        pose_providers(w, "goose");
        w.settings.providers.pose_notice(
            "goose",
            "Saved. 1 working session finishes its turn on the provider as it was.",
        );
    }),
    // The Providers tab on a Native Provider that is not signed in, its fix in plain words.
    ("settings-providers-unavailable", |w| {
        pose_providers(w, "copilot");
    }),
    // The Providers tab on an ACP Provider found on this machine and never turned on.
    ("settings-providers-detected", |w| {
        pose_providers(w, "gemini");
    }),
    // The Providers tab below its two-column floor: the list over the detail, each Approval Posture choice on two
    // lines.
    ("settings-providers-narrow", |w| {
        pose_providers(w, "codex");
        w.settings.preview_width = Some(520.0);
    }),
    // The Providers tab with Config Document diagnostics: left-list diagnostic indicator dots (Warning and
    // AtNextStart), subdued enablement key, enablement Reset, and inline per-key provider diagnostics.
    ("settings-providers-diagnostics", |w| {
        pose_providers_diagnostics(w);
    }),
    // The Providers tab before the initial inventory read has landed (`inventory: None`): Native fallback rows
    // showing `Checking availability…` beside the quiet inline `"Reading providers…"` indicator.
    ("settings-providers-loading", |w| {
        pose_providers_loading(w);
    }),
    // The Integrations tab: this machine's GitHub hosts in a master-detail, github.com signed in by a token saved in
    // Settings, beside a host gh is signed in to, one added by hand and one turned off, with a gh too old to list
    // every host it knows.
    ("settings-integrations", |w| {
        pose_integrations(w, "github.com", "");
    }),
    // Replacing a token in the tab's subview, under its breadcrumb: the one typed masked and known to its host, over
    // the one saved.
    ("settings-integrations-token", |w| {
        const TOKEN: &str = "github_pat_11ABCDEFG0";
        pose_integrations(w, "github.com", TOKEN);
        fixtures::forge::token_checked(w.model.integrations_mut(), TOKEN, "octocat");
    }),
    // The Integrations tab below its two-column floor: the list over the detail, on a host added by hand.
    ("settings-integrations-narrow", |w| {
        pose_integrations(w, "ghe.example.com", "");
        w.settings.preview_width = Some(520.0);
    }),
    // Removing a Provider defined by hand: the confirmation over the sheet, saying what runs in its place.
    ("settings-provider-removal", |w| {
        pose_providers(w, "goose");
        pose_removal(w, "goose", None);
    }),
    // Uninstalling a Provider the Server refused with a 409 Conflict, said inside the confirmation.
    ("settings-provider-removal-conflict", |w| {
        pose_providers(w, "opencode");
        pose_removal(
            w,
            "opencode",
            Some(crate::run::own::ProviderFailure {
                kind: Some(shaman_managed_client::ProviderRefusalKind::Conflict),
                message: "A session of opencode is working; uninstall it once that has finished."
                    .to_owned(),
            }),
        );
    }),
    // The ACP Registry browser inside the Providers tab: an entry whose binary build publishes no checksum selected,
    // another installing, one quarantined, one installed with an update offered, and one with no build for this machine
    // dimmed at the foot.
    ("settings-registry", |w| {
        pose_registry(w, false, Some("kimi-code"));
        w.settings.providers.registry.pose_installing("auggie");
    }),
    // The ACP Registry browser offline: what was read of it three hours ago under a banner offering "Refresh", a search
    // typed, and an installed entry with an update offered selected.
    ("settings-registry-offline", |w| {
        pose_registry(w, true, Some("opencode"));
        w.settings.providers.registry.pose_search("code");
    }),
    // Installing a quarantined entry: the question it asks first, standing where the install button stood.
    ("settings-registry-quarantine", |w| {
        pose_registry(w, false, Some("cline"));
        w.settings.providers.registry.pose_armed("cline");
    }),
    // The ACP Registry browser below the sheet's two-column floor: the list over the details, `npx` chosen.
    ("settings-registry-narrow", |w| {
        pose_registry(w, false, Some("kimi-code"));
        w.settings
            .providers
            .registry
            .pose_channel("kimi-code", shaman_protocol::AcpChannel::Npx);
        w.settings.preview_width = Some(520.0);
    }),
    // Adding an ACP Provider by hand: a draft whose command is a relative path refused beneath its field, one argument,
    // and two variables, the second revealed.
    ("settings-manual-form", |w| {
        pose_manual_form(w, None);
        let form = w
            .settings
            .providers
            .manual
            .as_mut()
            .expect("the form is open");
        form.id = rune::TextEdit::new("my-provider");
        form.command = rune::TextEdit::new("./bin/my-provider");
        form.args = vec![rune::TextEdit::new("--acp")];
        form.env = vec![
            crate::settings::providers::manual::VariableRow::for_scene(
                "API_TOKEN",
                "sk-live-1234",
                false,
            ),
            crate::settings::providers::manual::VariableRow::for_scene("REGION", "eu-west-1", true),
        ];
        form.pose_refused();
    }),
    // Editing the definition of `goose` by hand: its ID locked, its variables masked, and the Server's 409 Conflict in
    // the banner over the form.
    ("settings-manual-form-edit", |w| {
        pose_manual_form(w, Some("goose"));
        let form = w
            .settings
            .providers
            .manual
            .as_mut()
            .expect("the form is open");
        form.pose_failure(crate::run::own::ProviderFailure {
            kind: Some(shaman_managed_client::ProviderRefusalKind::Conflict),
            message: "A session of goose is working; save once that has finished.".to_owned(),
        });
    }),
    // The manual form below the sheet's two-column floor: the ID over the display name.
    ("settings-manual-form-narrow", |w| {
        pose_manual_form(w, Some("goose"));
        w.settings.preview_width = Some(520.0);
    }),
    // Rename dialog open over the open Session, with character count and "Derive a title" offered.
    ("rename-dialog", |w| {
        working(w, Platform::current());
        let session = w.model.open().reference().expect("open session").clone();
        w.open_rename_dialog(session, None);
        w.land_title_proposal_offer(1, true);
    }),
    // Rename dialog showing a save failure inside it.
    ("rename-dialog-error", |w| {
        working(w, Platform::current());
        let session = w.model.open().reference().expect("open session").clone();
        w.open_rename_dialog(session.clone(), None);
        w.land_title_proposal_offer(1, true);
        let _ = w.dialogs.rename.save();
        w.land_session_title_failed(
            &session,
            "Could not reach the server to rename this session".to_owned(),
        );
    }),
    // Delete confirm dialog open over an idle Session, naming it by Title with keys starting on "Cancel".
    ("delete-dialog", |w| {
        let rows = sidebar(w, SidebarRowDensity::Detailed);
        w.open_delete_dialog(rows[1].clone());
    }),
    // Delete confirm dialog after the Session began working while the dialog stood open: refusal in a line of its own.
    ("delete-dialog-working", |w| {
        let rows = sidebar(w, SidebarRowDensity::Detailed);
        let target = rows[1].clone();
        w.open_delete_dialog(target.clone());
        w.model.sidebar_mut().take_catalog_event(
            &target.origin,
            &shaman_client_model::events::ManagedEvent::SessionWorkingChanged(
                shaman_protocol::SessionWorkingChanged {
                    session_id: target.session_id,
                    working_since: Some(shaman_protocol::SessionTimestamp(10)),
                },
            ),
        );
    }),
    // Icon Picker open over the open Session with the full Icon Catalog grid in its two groups.
    ("icon-picker", |w| {
        working(w, Platform::current());
        let session = w.model.open().reference().expect("open session").clone();
        w.open_session_icon_picker(session);
    }),
    // Workspace Picker with the secondary-press menu open on a Workspace row ("Choose icon" and "Edit description").
    ("workspace-row-menu", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        pose_workspace_picker(w);
        if let Some((_, workspace_id)) = w.model.workspace_picker().selected_target() {
            w.pickers.workspace_menu = Some(crate::pickers::WorkspaceRowMenu {
                workspace_id,
                at: (540.0, 340.0),
            });
        }
    }),
    // Move Picker open over an open Session: Worktree Selector rows, then "Another workspace…" and "Browse…".
    ("move-picker", |w| {
        working(w, Platform::current());
        pose_move_picker(w);
    }),
    // A Move waiting on work under way: Working Indicator says "Waiting to move", composer line says where it moves,
    // composer button is Stop, and the Transcript holds the active Move row.
    ("move-waiting", |w| {
        pose_move_waiting(w);
    }),
    // A Move that applied: Transcript holds the completed Move row and the band shows the new Workspace and Checkout
    // State.
    ("move-applied", |w| {
        pose_move_applied(w);
    }),
    // Context Breakdown dialog showing total fill, sources with tokens and share of window, top 5 items + "N more",
    // then Reserved and Free.
    ("context-breakdown", |w| {
        working(w, Platform::current());
        pose_context_breakdown(w);
    }),
    // Context Breakdown dialog where the Provider cannot say what fills its context, beside the Session's Context Fill.
    ("context-unsupported", |w| {
        working(w, Platform::current());
        pose_context_unsupported(w);
    }),
    // Aside Context & Cost section (collapsed) above Subagents and Changes.
    ("aside-context", |w| {
        pose_aside_context(w, AsideContextPose::Collapsed);
    }),
    // Aside Context & Cost section with Details expanded, breakdown loaded, and Instructions items open.
    ("aside-context-open", |w| {
        pose_aside_context(w, AsideContextPose::Open);
    }),
    // Aside Context & Cost section at high occupancy with a lapsed Prompt Cache and cold-prompt penalty.
    ("aside-context-cold", |w| {
        pose_aside_context(w, AsideContextPose::HighCold);
    }),
    // Band fallback telemetry pill while the Aside is closed.
    ("aside-context-aside-shut", |w| {
        pose_aside_context(w, AsideContextPose::AsideShut);
    }),
    // Usage Metrics view: Spending lens with stacked daily trend, top sessions, and Inspector donut.
    ("metrics", |w| {
        pose_metrics(w, MetricsPose::Spending);
    }),
    // Usage Metrics view: Cadence lens with 7×24 activity heatmap, turn duration distribution, and workspaces.
    ("metrics-cadence", |w| {
        pose_metrics(w, MetricsPose::Cadence);
    }),
    // Usage Metrics view: Reliability lens with tools used table, approvals, and compactions.
    ("metrics-reliability", |w| {
        pose_metrics(w, MetricsPose::Reliability);
    }),
    // Usage Metrics view: Spending lens with a chart bucket selected, showing the live drill-down Inspector.
    ("metrics-bucket", |w| {
        pose_metrics(w, MetricsPose::SelectedBucket);
    }),
    // Usage Metrics view: empty period with no recorded activity.
    ("metrics-empty", |w| {
        pose_metrics(w, MetricsPose::Empty);
    }),
    // Usage Metrics view: read error card with "Try again".
    ("metrics-error", |w| {
        pose_metrics(w, MetricsPose::Error);
    }),
    // The Issues browser: the inbox in the Sidebar's place, an issue whole in the main view with its image, and the
    // inspector in the Aside's.
    ("issues-browser", |w| {
        pose_issues(w, |_| {});
    }),
    // The same with both panes given way, as a window with room for the reader alone has them: "Sessions" in the band
    // and "Start a session" in the reader's head. `--size 720x760` is such a window.
    ("issues-browser-narrow", |w| {
        pose_issues(w, |_| {});
        w.panes.sidebar.set_open(false);
        w.panes.aside.set_open(false);
        w.panes.settle();
    }),
    // Filing an issue, its first step: a fork that takes none, the templates, and one that opens in a browser.
    ("issues-create-template", |w| {
        let mut world = pose_issues(w, |_| {});
        w.model.issues_mut().open_create(None);
        world.settle(w);
    }),
    // Its second step, the form begun from a template.
    ("issues-create-form", |w| {
        let mut world = pose_issues(w, |_| {});
        w.model
            .issues_mut()
            .open_create(Some(shaman_client_model::issues::ActiveSession {
                session: SessionReference::new(Origin::Local, shaman_protocol::SessionId::new()),
                title: "Clamp the scope menu".to_owned(),
            }));
        world.settle(w);
        let browser = w.model.issues_mut();
        let _ = browser.sheet_activate();
        browser.read_draft_labels();
        world.settle(w);
        w.settle_issues();
    }),
    // GitHub's rate limit reached, what was last read still shown beneath, and `studio` signed in to no GitHub.
    ("issues-rate-limited", |w| {
        pose_issues(w, |world| {
            let retry_at = world.now + 4 * 60_000;
            world.errors.insert(
                Origin::Local,
                vec![fixtures::issues::rate_limited(retry_at)],
            );
            world.errors.insert(
                fixtures::issues::studio(),
                vec![fixtures::issues::signed_out()],
            );
        });
    }),
    // The inbox's filters open over its rows, some of them on.
    ("issues-filters", |w| {
        let mut world = pose_issues(w, |_| {});
        w.issues.filters_open = true;
        w.model
            .issues_mut()
            .choose_filter(FilterChoice::Labels("bug".to_owned()));
        let hidden = w.model.issues().workspace_filters().remove(1);
        w.model.issues_mut().choose_filter(FilterChoice::Workspace {
            origin: hidden.origin,
            id: hidden.id,
            shown: false,
        });
        world.settle(w);
        w.settle_issues();
    }),
    // The labels' picker by the inspector.
    ("issues-labels", |w| {
        let mut world = pose_issues(w, |_| {});
        w.model.issues_mut().open_labels_sheet();
        world.settle(w);
    }),
    // The views' menu, a saved one asked after before it is removed.
    ("issues-views", |w| {
        let mut world = pose_issues(w, |_| {});
        let browser = w.model.issues_mut();
        browser.open_views_sheet();
        browser.sheet_point(3);
        browser.remove_view();
        world.settle(w);
    }),
    // An issue being edited in its own place, letting go of what was typed asked after.
    ("issues-edit", |w| {
        pose_issues(w, |_| {});
        let browser = w.model.issues_mut();
        browser.open_edit_sheet();
        browser.type_into(
            TextField::EditTitle,
            "The scope menu opens over the band".to_owned(),
        );
        browser.sheet_back();
        w.settle_issues();
    }),
    // An issue outside the reader's Workspaces: read, and changed nowhere.
    ("issues-read-only", |w| {
        let mut world = pose_issues(w, |_| {});
        let at = w
            .model
            .issues()
            .rows()
            .into_iter()
            .find(|row| !row.summary.writable)
            .map(|row| row.at)
            .expect("one is read-only");
        w.model.issues_mut().select(&at);
        world.settle(w);
        w.settle_issues();
    }),
    // A comment that could not be sent, kept where it was written with why.
    ("issues-comment-failed", |w| {
        let mut world = pose_issues(w, |world| {
            let whole = world.issue(&Origin::Local, "128").expect("the first issue");
            whole.body = "It opens over the band.".to_owned();
            whole.timeline.truncate(1);
        });
        let browser = w.model.issues_mut();
        browser.open_comment_sheet();
        browser.type_into(
            TextField::Comment,
            "The filters' menu does it too, at `720x600`.".to_owned(),
        );
        browser.sheet_submit();
        for ask in browser.take_asks() {
            let refused = matches!(ask.request, IssuesRequest::Comment(_));
            let result = if refused {
                Err(IssueFailure::new(
                    Some(shaman_protocol::IssueErrorKind::UpstreamUnavailable),
                    "bad gateway",
                ))
            } else {
                world.answer(&ask.origin, &ask.request)
            };
            browser.take_answer(IssuesAnswer { id: ask.id, result });
        }
        world.settle(w);
        w.settle_issues();
    }),
    // A Landing begun from an issue: its pill, a new Worktree, and the words it would be begun with.
    ("landing-issue", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in_repository(w);
        w.model.begin_from_issue(&StartFromIssue {
            origin: Origin::Local,
            link: shaman_protocol::IssueLinkRequest {
                issue: fixtures::issues::scope("acme/widgets").issue("128"),
                display_key: Some("#128".to_owned()),
                title: Some("The scope menu opens over the band and can't be pressed".to_owned()),
                url: None,
            },
            workspace: None,
        });
        // No agent is chosen here to make one with, as a Landing with its Server behind it has.
        w.model
            .landing_mut()
            .set_new_worktree(Some(fixtures::worktree_intent()));
    }),
    // The open Session's pull request, checks and Watch at the band's end, beside what its branch wants done, and the
    // Sidebar's rows of three lines saying theirs.
    ("session-pr-band", |w| {
        pose_pull_requests(w, SidebarRowDensity::Detailed);
    }),
    // The same rows at the other two densities, and the card a one-line row shows.
    ("sidebar-pr-balanced", |w| {
        pose_pull_requests(w, SidebarRowDensity::Balanced);
    }),
    ("sidebar-pr-card", |w| {
        pose_pull_requests(w, SidebarRowDensity::Compact);
        w.sidebar.resting_on = w.model.open().reference().cloned();
    }),
    // What the Session links, dropped beneath the band: one pull request holding it monitoring with its checks shown
    // by name, one watched quietly, one merged, and an issue.
    ("session-links-watches-popover", |w| {
        let mut world = pose_pull_requests(w, SidebarRowDensity::Detailed);
        w.model.open_links_sheet();
        world.settle(w);
        let links = w.model.shown_links().expect("its links stand open");
        w.model.work_mut().act_on_link(
            &links,
            shaman_client_model::pull_request_work::LinkAct::Checks,
        );
        world.settle(w);
    }),
    // Watching a pull request and an independent workflow run in one session.
    ("session-watches", |w| {
        let mut world = pose_pull_requests(w, SidebarRowDensity::Detailed);
        w.open_watches();
        world.settle(w);
    }),
    // Linking something more.
    ("session-link-form", |w| {
        let mut world = pose_pull_requests(w, SidebarRowDensity::Detailed);
        w.open_link_form();
        world.settle(w);
    }),
    // The git actions set out: a commit of chosen files, pushed and opened as a pull request, its words written.
    ("git-stacked-actions-modal", |w| {
        let mut world = pose_git_actions(w);
        w.model.work_mut().toggle_files();
        w.model.work_mut().toggle_file(Some("tests/menu.rs"));
        world.settle(w);
    }),
    // The same refused: another Session is working in the Worktree.
    ("git-stacked-actions-refused", |w| {
        let mut world = pose_work(w, SidebarRowDensity::Detailed, Work::Beside);
        w.open_git_actions(Some(shaman_protocol::GitStackedAction::CommitPush));
        world.settle(w);
    }),
    // The same in a window with no room for all of what it does, which nothing begins.
    ("git-stacked-actions-too-small", |w| {
        pose_git_actions(w);
        w.pr.small_preview = true;
    }),
    // One as it runs, its commit made and its push's hook at work.
    ("git-stacked-actions-running", |w| {
        let mut world = pose_git_actions(w);
        run_to_its_push(w, &mut world);
    }),
    // One that did all of it.
    ("git-stacked-actions-finished", |w| {
        let mut world = pose_git_actions(w);
        run_to_its_end(w, &mut world);
    }),
    // One that stopped at its push, what its hooks wrote above, to be tried again from there.
    ("git-stacked-actions-failed", |w| {
        let mut world = pose_git_actions(w);
        run_to_a_failed_push(w, &mut world);
    }),
    // A fork's pull request found, and where it goes.
    ("pr-checkout-modal", |w| {
        let mut world = pose_pull_requests(w, SidebarRowDensity::Detailed);
        w.open_pull_request_checkout(Some("#159".to_owned()));
        world.settle(w);
        w.settle_work();
    }),
    // The Landing it hands over to, the pull request attached.
    ("landing-pull-request", |w| {
        attached(w, Platform::current());
        listed(w);
        fixtures::landing_in(
            w,
            &fixtures::pr::checked_out_at(),
            fixtures::pr::CHECKED_OUT,
        );
        let now = w.session_clock.now();
        let mut link = fixtures::pr::link(
            159,
            "Fix the outbound proxy bypass for self-hosted hosts",
            now,
        );
        link.source = shaman_protocol::PullRequestLinkSource::Checkout;
        w.model.begin_from_pull_request(
            &shaman_client_model::pull_request_work::StartFromPullRequest {
                origin: Origin::Local,
                directory: shaman_protocol::ExecutionDirectory {
                    path: fixtures::pr::checked_out_at(),
                },
                link,
                note: None,
            },
        );
    }),
    ("invite-entry", |w| {
        working(w, Platform::Windows);
        w.model.open_invite_entry();
        w.present_invite();
    }),
    ("invite-discovery", |w| {
        working(w, Platform::Windows);
        crate::invite::pose_discovery(w, false);
    }),
    ("invite-mismatch", |w| {
        working(w, Platform::Windows);
        crate::invite::pose_discovery(w, false);
        w.model.discovery.select(&"ab".repeat(32));
        w.model.expect_selected_machine();
        w.model.review_raw(&crate::invite::example());
        w.present_invite();
    }),
    ("invite-login", |w| {
        working(w, Platform::Windows);
        crate::invite::pose_login(w);
    }),
    ("invite-missing", |w| {
        working(w, Platform::Windows);
        crate::invite::pose_discovery(w, true);
    }),
    ("invite-review", |w| {
        working(w, Platform::Windows);
        w.model.review_raw(&crate::invite::example());
        w.present_invite();
    }),
    ("invite-verifying", |w| {
        invite_verification(w, InvitePose::Checking)
    }),
    ("invite-verified", |w| {
        invite_verification(w, InvitePose::Verified)
    }),
    ("invite-offer-available", |w| pose_offer(w, "available")),
    ("invite-offer-no-way", |w| pose_offer(w, "no-way")),
    ("invite-offer-overflow", |w| pose_offer(w, "overflow")),
    ("invite-offer-changed", |w| pose_offer(w, "changed")),
    ("invite-offer-existing", |w| pose_offer(w, "existing")),
    ("invite-offer-waiting", |w| pose_offer(w, "waiting")),
    ("invite-replacement", |w| {
        invite_verification(w, InvitePose::Replacement)
    }),
    ("invite-uncertain", |w| invite_completion(w, false)),
    ("invite-retry-saving", |w| invite_completion(w, true)),
    ("invite-refused", |w| {
        invite_verification(w, InvitePose::Refused)
    }),
    ("invite-error", |w| {
        working(w, Platform::Windows);
        w.model.review_raw("shaman-v2-ABCD");
        w.present_invite();
    }),
    // Windows Sidebar scope selector with zero paired WSL remotes: active "Set up WSL…" directly above the pairing action.
    ("wsl-scope-menu-setup", |w| {
        pose_wsl_scope_menu(w, false);
    }),
    // Windows Sidebar scope selector with a paired WSL remote: active "WSL distros…" directly above the pairing action.
    ("wsl-scope-menu-distros", |w| {
        pose_wsl_scope_menu(w, true);
    }),
    // Windows Onboarding Step 1 (Providers) with detected WSL2 distros showing the quiet escape hatch.
    ("wsl-onboarding-escape", |w| {
        pose_wsl_onboarding_escape(w);
    }),
    // Windows WSL modal dialog listing ready, paired + update available, stopped, broken, and disabled WSL1 distros.
    ("wsl-sheet-distros", |w| {
        pose_wsl_sheet_distros(w);
    }),
    // Windows WSL modal dialog with an in-progress binary installation phase, inline progress bar, and Cancel.
    ("wsl-sheet-setup-progress", |w| {
        pose_wsl_sheet_setup_progress(w);
    }),
    // Windows WSL modal dialog paused on guarded ADR-0096 identity-key consent (focus defaulting to Cancel).
    ("wsl-sheet-identity-consent", |w| {
        pose_wsl_sheet_identity_consent(w);
    }),
    // Windows WSL modal dialog showing the guarded Remove confirmation explaining non-destructive disconnect.
    ("wsl-sheet-confirm", |w| {
        pose_wsl_sheet_confirm(w);
    }),
    // Windows WSL modal dialog showing the post-setup handoff with copyable WSL command, PATH hint, and Begin there.
    ("wsl-sheet-handoff", |w| {
        pose_wsl_sheet_handoff(w);
    }),
    // Desktop network map in Graph presentation with bidirectional pairing, paused connected peer, and idle remote.
    ("network-map", |w| {
        pose_network_map_scene(w, crate::network_map::model::MapPresentation::Graph);
    }),
    // Desktop network map in equivalent searchable List presentation.
    ("network-map-list", |w| {
        pose_network_map_scene(w, crate::network_map::model::MapPresentation::List);
    }),
    // Desktop network map with complete evidence and zero pairings.
    ("network-map-empty", |w| {
        pose_network_map_empty(w);
    }),
    // Desktop network map when local pairing evidence is unavailable.
    ("network-map-unavailable", |w| {
        pose_network_map_unavailable(w);
    }),
    // Desktop network map with per-interface local discovery groups alongside a Shaman relay path.
    ("network-map-discovery", |w| {
        pose_network_map_discovery(w, crate::network_map::model::MapPresentation::Graph);
    }),
    // Desktop network map list view with per-interface local discovery groups.
    ("network-map-discovery-list", |w| {
        pose_network_map_discovery(w, crate::network_map::model::MapPresentation::List);
    }),
    // Desktop network map with a corroborated inferred Ethernet + Wi-Fi discovery group alongside an unmerged WSL group and Shaman relay path.
    ("network-map-discovery-inferred", |w| {
        pose_network_map_discovery_inferred(w, crate::network_map::model::MapPresentation::Graph);
    }),
    // Desktop network map list view with a corroborated inferred Ethernet + Wi-Fi discovery group.
    ("network-map-discovery-inferred-list", |w| {
        pose_network_map_discovery_inferred(w, crate::network_map::model::MapPresentation::List);
    }),
    // Desktop network map in Graph presentation with concurrent same-kind, draining, quiet-subscription,
    // incoming reverse-pairing, and missing-evidence live connections (#1278).
    ("network-map-connections", |w| {
        pose_network_map_connections(w, crate::network_map::model::MapPresentation::Graph, false);
    }),
    // Desktop network map in List presentation inspecting one live connection's opaque identity,
    // path instance, work state, active subscriptions, primary response age, and backup ages (#1278, #1280).
    ("network-map-connection-inspector", |w| {
        pose_network_map_connections(w, crate::network_map::model::MapPresentation::List, true);
    }),
    // Desktop network map showing A promoted atomically to Relay · QUIC (both legs labelled with A's
    // reference, far leg unknown, old primary not ready) while B stays Direct · QUIC and reverse stays idle (#1279).
    ("network-map-handoff", |w| {
        pose_network_map_handoff(w);
    }),
    // Desktop network map showing selected ended connection A ("Connection ended") with fresh HTTP/2
    // replacement C linked separately on the same pairing (#1279).
    ("network-map-connection-ended", |w| {
        pose_network_map_connection_ended(w);
    }),
    // Desktop network map showing aggregate-only backup evidence preserved once at the pairing when
    // per-connection backup ownership is unknown across concurrent connections (#1279).
    ("network-map-aggregate-backup", |w| {
        pose_network_map_aggregate_backup(w);
    }),
    // Desktop network map with temporarily stale local connectivity stream: live claims withdrawn
    // while saved pairings remain visible (#1280).
    ("network-map-stale", |w| {
        pose_network_map_connections(w, crate::network_map::model::MapPresentation::Graph, false);
        w.land_local_connectivity_stream_lost();
    }),
    // Desktop network map in Graph presentation showing Mac -> Studio, discovered Studio -> NAS
    // and iPhone -> Studio, and partial source coverage across paired servers (#1295).
    ("network-map-remote-topology", |w| {
        pose_network_map_remote_topology(
            w,
            crate::network_map::model::MapPresentation::Graph,
            false,
        );
    }),
    // Desktop network map in List presentation showing source coverage and attributed discovered
    // machines and relationships (#1295).
    ("network-map-remote-topology-list", |w| {
        pose_network_map_remote_topology(
            w,
            crate::network_map::model::MapPresentation::List,
            false,
        );
    }),
    // Desktop network map inspecting a discovered machine (NAS via Studio) with attributed
    // identity, direction, source coverage, and zero administration or session actions (#1295).
    ("network-map-discovered-inspector", |w| {
        pose_network_map_remote_topology(
            w,
            crate::network_map::model::MapPresentation::Graph,
            true,
        );
    }),
    ("network-map-recent-changes", |w| {
        pose_network_map_recent_changes(w);
    }),
    ("network-map-evidence-inspector", |w| {
        pose_network_map_evidence_inspector(w, false);
    }),
    ("network-map-evidence-revealed", |w| {
        pose_network_map_evidence_inspector(w, true);
    }),
    // Desktop network map inspecting an authorised reported remote connection with
    // revealed addresses, interfaces, relay legs, and attributed observations (#1298).
    ("network-map-remote-details-revealed", |w| {
        pose_network_map_remote_details_revealed(w);
    }),
    // Desktop network map inspecting a reported remote connection whose on-demand
    // detail reference expired or was rejected (#1298).
    ("network-map-remote-details-unavailable", |w| {
        pose_network_map_remote_handoff(w);
        w.network_map.pose_remote_connection_detail_unavailable(
            shaman_protocol::RemoteConnectionDetailStatus::ReferenceExpired,
        );
    }),
    ("network-map-connection-performance", |w| {
        pose_network_map_connections(w, crate::network_map::model::MapPresentation::Graph, true);
        // Feed a second sample 1s later so the shared traffic rate sampler shows live rates.
        let live = w.settings.serving.live_connections().to_vec();
        let bumped: Vec<_> = live
            .into_iter()
            .map(|mut c| {
                if let Some(primary) = &mut c.primary
                    && let Some(counters) = &mut primary.traffic_counters
                {
                    counters.bytes_sent = counters.bytes_sent.saturating_add(12_800);
                    counters.bytes_received = counters.bytes_received.saturating_add(49_152);
                    counters.sampled_at_ms = counters.sampled_at_ms.saturating_add(1_000);
                }
                c
            })
            .collect();
        w.network_map.sample_traffic_rates(1, Some(1.0), &bumped);
        w.reconcile_network_map();
        if let Some(map) = w
            .network_map
            .window_mut(&crate::network_map::MapTarget::InPlace)
        {
            map.performance_details_open = true;
        }
    }),
    // Desktop network map inspecting a reporter's live connection (iPhone -> Studio) after
    // promoting its validated relay backup to primary, with delayed reporter coverage (#1296).
    ("network-map-remote-handoff", |w| {
        pose_network_map_remote_handoff(w);
    }),
    ("network-map-remote-latency-history", |w| {
        pose_network_map_remote_latency_history(w);
    }),
    ("network-map-tailscale-match", |w| {
        pose_network_map_tailscale_match(w);
    }),
    ("network-map-tailscale-denied", |w| {
        pose_network_map_tailscale_denied(w);
    }),
    // Desktop network map reconciling overlapping reports across multiple machines with a
    // positive correlation match showing Reports differ and full coverage states (#1297).
    ("network-map-reconciled", |w| {
        pose_network_map_reconciled(w);
    }),
    ("network-map-tailscale-likely", |w| {
        pose_network_map_tailscale_likely(w);
    }),
    ("network-map-tailscale-subnet-router", |w| {
        pose_network_map_tailscale_subnet_router(w);
    }),
    ("network-map-tailscale-exit-node", |w| {
        pose_network_map_tailscale_exit_node(w);
    }),
    // Crowded desktop network map scenes exercising 26 machines (graph and list) and 100
    // machines with concentric ring layout, per-direction aggregation, and selected connection
    // leg tracing (#1284).
    ("network-map-crowded-26", |w| {
        pose_network_map_crowded(w, 26, crate::network_map::model::MapPresentation::Graph);
    }),
    ("network-map-crowded-26-list", |w| {
        pose_network_map_crowded(w, 26, crate::network_map::model::MapPresentation::List);
    }),
    ("network-map-crowded-100", |w| {
        pose_network_map_crowded(w, 100, crate::network_map::model::MapPresentation::Graph);
    }),
];

#[derive(Clone, Copy)]
enum MetricsPose {
    Spending,
    Cadence,
    Reliability,
    SelectedBucket,
    Empty,
    Error,
}

/// Builds a realistic 30-day UsageMetricsReport, InsightsReport, and WorkspaceRow list for scenes and tests.
pub(crate) fn sample_metrics_reports(
    zone: &jiff::tz::TimeZone,
) -> (
    crate::metrics::calendar::RangeBuckets,
    shaman_protocol::UsageMetricsReport,
    shaman_protocol::InsightsReport,
    Vec<crate::metrics::report::WorkspaceRow>,
) {
    use shaman_client_model::metrics::MetricsRange;
    use shaman_protocol::{
        ApprovalInsights, CacheInsights, CompactionCounts, CompactionInsights, Cost, CostTotal,
        CountedCost, DelegationInsights, EstimatedSaving, FreedShare, InsightsReport, InsightsTool,
        KeyedUsageMetrics, ModelId, ProviderId, QuarterHourTurns, SessionId, SessionTimestamp,
        ToolTally, TurnDurations, TurnInsights, UsageMetricsAggregate, UsageMetricsBucket,
        UsageMetricsKey, UsageMetricsKeyLabel, UsageMetricsReport, UsageMetricsSession,
        WorkspaceId,
    };

    // Fixed anchor: 2026-04-17 15:00:00 UTC so scenes are deterministic across machines.
    let now = SessionTimestamp(1_776_438_000_000);
    let buckets = crate::metrics::calendar::resolve(MetricsRange::ThirtyDays, now, zone, None)
        .expect("30d calendar buckets");

    let k_opus = UsageMetricsKey::Model {
        provider: ProviderId::new("claude"),
        model: ModelId::new("claude-opus-4-6"),
    };
    let k_sonnet = UsageMetricsKey::Model {
        provider: ProviderId::new("claude"),
        model: ModelId::new("claude-sonnet-4-6"),
    };
    let k_gpt = UsageMetricsKey::Model {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-5.4"),
    };
    let k_haiku = UsageMetricsKey::Model {
        provider: ProviderId::new("claude"),
        model: ModelId::new("claude-haiku-4-5"),
    };
    let k_errands = UsageMetricsKey::Errands;

    let keys = vec![
        UsageMetricsKeyLabel {
            key: k_opus.clone(),
            label: "Claude Opus 4.6".to_owned(),
        },
        UsageMetricsKeyLabel {
            key: k_sonnet.clone(),
            label: "Claude Sonnet 4.6".to_owned(),
        },
        UsageMetricsKeyLabel {
            key: k_gpt.clone(),
            label: "GPT-5.4".to_owned(),
        },
        UsageMetricsKeyLabel {
            key: k_haiku.clone(),
            label: "Claude Haiku 4.5".to_owned(),
        },
        UsageMetricsKeyLabel {
            key: k_errands.clone(),
            label: "Errands".to_owned(),
        },
    ];

    let mk_agg = |cents: u64,
                  fresh: u64,
                  cache_read: u64,
                  cache_write: u64,
                  output: u64,
                  reasoning: u64,
                  sessions: u64,
                  turns: u64,
                  failed: u64| UsageMetricsAggregate {
        fresh_input_tokens: Some(fresh),
        cache_read_tokens: Some(cache_read),
        cache_write_tokens: Some(cache_write),
        output_tokens: Some(output),
        reasoning_tokens: Some(reasoning),
        cost: CountedCost {
            amount: Some(Cost::from_nano_usd(cents * 10_000_000)),
            is_partial: false,
        },
        estimated_cost: None,
        sessions,
        subagent_sessions: sessions / 3,
        turns,
        failed_turns: failed,
        interrupted_turns: usize::from(failed > 0) as u64,
    };

    let daily_shapes: [(u64, u64, u64, u64, u64); 30] = [
        (380, 190, 140, 42, 12),
        (510, 260, 180, 50, 15),
        (690, 310, 240, 65, 18),
        (460, 240, 165, 48, 14),
        (210, 120, 80, 25, 8),
        (165, 90, 60, 20, 6),
        (490, 270, 190, 55, 16),
        (780, 340, 290, 72, 22),
        (920, 410, 350, 88, 26),
        (640, 320, 230, 62, 18),
        (540, 280, 210, 54, 15),
        (290, 140, 110, 30, 9),
        (180, 95, 70, 22, 6),
        (610, 310, 240, 60, 18),
        (840, 390, 310, 78, 22),
        (1_120, 480, 420, 96, 28),
        (890, 420, 340, 82, 24),
        (740, 350, 275, 70, 20),
        (310, 155, 120, 32, 10),
        (205, 110, 85, 24, 8),
        (680, 340, 260, 65, 19),
        (950, 440, 370, 88, 25),
        (1_280, 530, 460, 108, 30),
        (1_040, 470, 390, 94, 27),
        (820, 380, 310, 76, 22),
        (360, 180, 140, 38, 11),
        (240, 125, 95, 28, 9),
        (760, 370, 290, 72, 21),
        (1_090, 490, 410, 98, 28),
        (880, 415, 345, 84, 24),
    ];

    let mut report_buckets = Vec::with_capacity(buckets.buckets.len());
    let mut sum_by_key = [0u64; 5];
    let mut total_cents = 0u64;
    let mut total_fresh = 0u64;
    let mut total_cache_read = 0u64;
    let mut total_cache_write = 0u64;
    let mut total_output = 0u64;
    let mut total_reasoning = 0u64;
    let mut total_turns = 0u64;
    let mut total_failed = 0u64;

    for (idx, _) in buckets.buckets.iter().enumerate() {
        let (c_opus, c_sonnet, c_gpt, c_haiku, c_errands) = daily_shapes[idx % daily_shapes.len()];
        let parts = [c_opus, c_sonnet, c_gpt, c_haiku, c_errands];
        let day_cents: u64 = parts.iter().sum();
        let day_fresh = day_cents * 1_650;
        let day_cache_read = day_cents * 14_200;
        let day_cache_write = day_cents * 2_100;
        let day_output = day_cents * 940;
        let day_reasoning = day_cents * 420;
        let day_sessions = (day_cents / 260).max(2);
        let day_turns = (day_cents / 24).max(6);
        let day_failed = u64::from(idx % 4 == 1);

        total_cents += day_cents;
        total_fresh += day_fresh;
        total_cache_read += day_cache_read;
        total_cache_write += day_cache_write;
        total_output += day_output;
        total_reasoning += day_reasoning;
        total_turns += day_turns;
        total_failed += day_failed;

        let by_key_defs = [
            (&k_opus, c_opus, 0usize),
            (&k_sonnet, c_sonnet, 1),
            (&k_gpt, c_gpt, 2),
            (&k_haiku, c_haiku, 3),
            (&k_errands, c_errands, 4),
        ];
        let mut by_key = Vec::with_capacity(5);
        for (k, c, slot) in by_key_defs {
            sum_by_key[slot] += c;
            by_key.push(KeyedUsageMetrics {
                key: k.clone(),
                aggregate: mk_agg(
                    c,
                    c * 1_650,
                    c * 14_200,
                    c * 2_100,
                    c * 940,
                    c * 420,
                    if slot == 4 { 0 } else { (c / 280).max(1) },
                    if slot == 4 { 0 } else { (c / 26).max(2) },
                    0,
                ),
            });
        }

        report_buckets.push(UsageMetricsBucket {
            total: mk_agg(
                day_cents,
                day_fresh,
                day_cache_read,
                day_cache_write,
                day_output,
                day_reasoning,
                day_sessions,
                day_turns,
                day_failed,
            ),
            by_key,
        });
    }

    let across_total = mk_agg(
        total_cents,
        total_fresh,
        total_cache_read,
        total_cache_write,
        total_output,
        total_reasoning,
        118,
        total_turns,
        total_failed,
    );

    let across_by_key = [
        (&k_opus, sum_by_key[0]),
        (&k_sonnet, sum_by_key[1]),
        (&k_gpt, sum_by_key[2]),
        (&k_haiku, sum_by_key[3]),
        (&k_errands, sum_by_key[4]),
    ]
    .into_iter()
    .map(|(k, c)| KeyedUsageMetrics {
        key: k.clone(),
        aggregate: mk_agg(
            c,
            c * 1_650,
            c * 14_200,
            c * 2_100,
            c * 940,
            c * 420,
            if *k == k_errands { 0 } else { (c / 340).max(4) },
            if *k == k_errands { 0 } else { (c / 26).max(10) },
            0,
        ),
    })
    .collect();

    let prev_cents = (total_cents * 88) / 100;
    let comparison = Some(mk_agg(
        prev_cents,
        (total_fresh * 90) / 100,
        (total_cache_read * 82) / 100,
        (total_cache_write * 95) / 100,
        (total_output * 89) / 100,
        (total_reasoning * 86) / 100,
        104,
        (total_turns * 91) / 100,
        total_failed + 3,
    ));

    let top_sessions = vec![
        UsageMetricsSession {
            session_id: SessionId::new(),
            title: "Design and build desktop metrics view".to_owned(),
            workspace: "shaman".to_owned(),
            model: Some("Claude Opus 4.6".to_owned()),
            cost: CostTotal {
                cost: Cost::from_nano_usd(42_800_000_000),
                is_partial: false,
            },
        },
        UsageMetricsSession {
            session_id: SessionId::new(),
            title: "Pairing wire backward-compatibility audit".to_owned(),
            workspace: "shaman".to_owned(),
            model: Some("Claude Opus 4.6".to_owned()),
            cost: CostTotal {
                cost: Cost::from_nano_usd(28_450_000_000),
                is_partial: false,
            },
        },
        UsageMetricsSession {
            session_id: SessionId::new(),
            title: "Migrate provider runtime transport".to_owned(),
            workspace: "relay".to_owned(),
            model: Some("GPT-5.4".to_owned()),
            cost: CostTotal {
                cost: Cost::from_nano_usd(19_200_000_000),
                is_partial: false,
            },
        },
        UsageMetricsSession {
            session_id: SessionId::new(),
            title: "Rune virtual list scroll stability".to_owned(),
            workspace: "rune".to_owned(),
            model: Some("Claude Sonnet 4.6".to_owned()),
            cost: CostTotal {
                cost: Cost::from_nano_usd(14_600_000_000),
                is_partial: false,
            },
        },
        UsageMetricsSession {
            session_id: SessionId::new(),
            title: "Snapshot harness flaky timing fix".to_owned(),
            workspace: "shaman".to_owned(),
            model: Some("Claude Sonnet 4.6".to_owned()),
            cost: CostTotal {
                cost: Cost::from_nano_usd(9_850_000_000),
                is_partial: false,
            },
        },
    ];

    let usage = UsageMetricsReport {
        buckets: report_buckets,
        across_buckets: UsageMetricsBucket {
            total: across_total,
            by_key: across_by_key,
        },
        untimed: UsageMetricsBucket::default(),
        across_buckets_and_untimed: across_total,
        comparison,
        earliest_at: Some(SessionTimestamp(now.0 - 90 * 86_400_000)),
        keys,
        top_sessions,
    };

    // Populate a rich 7×24 activity pattern across quarter-hours in the past 7 days.
    let mut quarter_hours = Vec::new();
    let day_ms = 86_400_000u64;
    let base_day_start = (now.0 / day_ms - 7) * day_ms;
    for d in 0..7u64 {
        let weekend = d == 5 || d == 6;
        for h in 7..23u64 {
            let weight = if weekend {
                if (10..=16).contains(&h) { 2 } else { 0 }
            } else if (9..=12).contains(&h) || (14..=18).contains(&h) {
                6 + ((d + h) % 5)
            } else if (19..=21).contains(&h) {
                3 + (d % 3)
            } else {
                1
            };
            if weight == 0 {
                continue;
            }
            let ts = base_day_start + d * day_ms + h * 3_600_000;
            quarter_hours.push(QuarterHourTurns {
                start: SessionTimestamp(ts),
                turns: weight,
                tokens: Some(weight * 48_000),
                cost: CountedCost {
                    amount: Some(Cost::from_nano_usd(weight * 420_000_000)),
                    is_partial: false,
                },
            });
        }
    }

    let own_nano = (total_cents * 64) * 100_000;
    let native_nano = (total_cents * 16) * 100_000;
    let brokered_nano = (total_cents * 9) * 100_000;
    let sidekicks_nano = (total_cents * 9) * 100_000;
    let errands_nano = (total_cents * 2) * 100_000;

    let insights = InsightsReport {
        turns: TurnInsights {
            durations: Some(TurnDurations {
                median_ms: 18_400,
                p90_ms: 94_000,
                longest_ms: 482_000,
                bins: [218, 342, 246, 164, 112, 48, 12, 4],
            }),
            completed: total_turns.saturating_sub(total_failed + 5),
            failed: total_failed,
            interrupted: 5,
        },
        quarter_hours,
        tools: vec![
            ToolTally {
                tool: InsightsTool::Command,
                uses: 1_284,
                failed: 38,
            },
            ToolTally {
                tool: InsightsTool::FileChange,
                uses: 842,
                failed: 9,
            },
            ToolTally {
                tool: InsightsTool::Named {
                    name: "read_file".to_owned(),
                    server: None,
                },
                uses: 2_410,
                failed: 14,
            },
            ToolTally {
                tool: InsightsTool::Subagent,
                uses: 96,
                failed: 3,
            },
            ToolTally {
                tool: InsightsTool::Named {
                    name: "search_docs".to_owned(),
                    server: Some("context7".to_owned()),
                },
                uses: 164,
                failed: 11,
            },
        ],
        compactions: CompactionInsights {
            automatic: CompactionCounts {
                active: 0,
                completed: 19,
                failed: 1,
                interrupted: 0,
            },
            manual: CompactionCounts {
                active: 0,
                completed: 6,
                failed: 0,
                interrupted: 0,
            },
            scheduled: CompactionCounts {
                active: 0,
                completed: 9,
                failed: 0,
                interrupted: 0,
            },
            freed: Some(FreedShare {
                compactions: 34,
                average_millionths: 540_000,
            }),
        },
        approvals: ApprovalInsights {
            asked: 142,
            accepted: 94,
            accepted_for_session: 36,
            declined: 7,
            declined_and_interrupted: 2,
            waiting: 0,
            expired: 3,
        },
        delegation: DelegationInsights {
            own_sessions: CountedCost {
                amount: Some(Cost::from_nano_usd(own_nano)),
                is_partial: false,
            },
            native_subagents: CountedCost {
                amount: Some(Cost::from_nano_usd(native_nano)),
                is_partial: false,
            },
            brokered_subagents: CountedCost {
                amount: Some(Cost::from_nano_usd(brokered_nano)),
                is_partial: false,
            },
            sidekicks: CountedCost {
                amount: Some(Cost::from_nano_usd(sidekicks_nano)),
                is_partial: false,
            },
            errands: CountedCost {
                amount: Some(Cost::from_nano_usd(errands_nano)),
                is_partial: false,
            },
        },
        cache: CacheInsights {
            fresh_input_tokens: Some(total_fresh),
            cache_read_tokens: Some(total_cache_read),
            cache_write_tokens: Some(total_cache_write),
            saving: EstimatedSaving {
                nano_usd: Some((total_cents * 10_000_000) as i64 * 72 / 100),
                is_partial: false,
            },
        },
    };

    let ws_agg = |cents: u64, sessions: u64, turns: u64| UsageMetricsAggregate {
        cost: CountedCost {
            amount: Some(Cost::from_nano_usd(cents * 10_000_000)),
            is_partial: false,
        },
        sessions,
        turns,
        ..UsageMetricsAggregate::default()
    };
    let root = fixtures::workspace();
    let workspaces = vec![
        crate::metrics::report::WorkspaceRow {
            key: UsageMetricsKey::Workspace {
                workspace: WorkspaceId::directory(&root.join("shaman")),
            },
            label: "shaman".to_owned(),
            aggregate: ws_agg((total_cents * 58) / 100, 68, (total_turns * 58) / 100),
        },
        crate::metrics::report::WorkspaceRow {
            key: UsageMetricsKey::Workspace {
                workspace: WorkspaceId::directory(&root.join("relay")),
            },
            label: "relay".to_owned(),
            aggregate: ws_agg((total_cents * 24) / 100, 29, (total_turns * 24) / 100),
        },
        crate::metrics::report::WorkspaceRow {
            key: UsageMetricsKey::Workspace {
                workspace: WorkspaceId::directory(&root.join("rune")),
            },
            label: "rune".to_owned(),
            aggregate: ws_agg((total_cents * 14) / 100, 16, (total_turns * 14) / 100),
        },
        crate::metrics::report::WorkspaceRow {
            key: UsageMetricsKey::Workspace {
                workspace: WorkspaceId::directory(&root.join("docs")),
            },
            label: "docs".to_owned(),
            aggregate: ws_agg((total_cents * 4) / 100, 5, (total_turns * 4) / 100),
        },
    ];

    (buckets, usage, insights, workspaces)
}

/// Poses the desktop Usage Metrics view in `pose` inside an attached desktop window.
fn pose_metrics(w: &mut Window, pose: MetricsPose) {
    use shaman_client_model::metrics::{MetricsRange, MetricsReadRefusal};

    working(w, Platform::current());
    w.composer.focused = false;
    w.sidebar.search.focused = false;
    w.panes.aside.set_open(true);
    w.panes.settle();

    let zone = jiff::tz::TimeZone::UTC;
    w.metrics.zone_override = Some(zone.clone());

    match pose {
        MetricsPose::Spending
        | MetricsPose::Cadence
        | MetricsPose::Reliability
        | MetricsPose::SelectedBucket => {
            let (buckets, usage, insights, workspaces) = sample_metrics_reports(&zone);
            w.metrics.pose_reports(
                crate::metrics::PosedMetricsReports {
                    origin: Origin::Local,
                    range: MetricsRange::ThirtyDays,
                    buckets,
                    usage,
                    insights,
                    workspaces,
                },
                &zone,
            );
            w.metrics.lens = match pose {
                MetricsPose::Spending | MetricsPose::SelectedBucket => {
                    crate::metrics::MetricsLens::Spending
                }
                MetricsPose::Cadence => crate::metrics::MetricsLens::Cadence,
                MetricsPose::Reliability => crate::metrics::MetricsLens::Reliability,
                _ => crate::metrics::MetricsLens::Spending,
            };
            if matches!(pose, MetricsPose::SelectedBucket) {
                w.metrics.selected_bucket = Some(22);
            }
        }
        MetricsPose::Empty => {
            let now = shaman_protocol::SessionTimestamp(1_776_438_000_000);
            let buckets =
                crate::metrics::calendar::resolve(MetricsRange::ThirtyDays, now, &zone, None)
                    .expect("30d calendar buckets");
            let empty_usage = shaman_protocol::UsageMetricsReport {
                buckets: vec![
                    shaman_protocol::UsageMetricsBucket::default();
                    buckets.buckets.len()
                ],
                across_buckets: shaman_protocol::UsageMetricsBucket::default(),
                untimed: shaman_protocol::UsageMetricsBucket::default(),
                across_buckets_and_untimed: shaman_protocol::UsageMetricsAggregate::default(),
                comparison: None,
                earliest_at: None,
                keys: Vec::new(),
                top_sessions: Vec::new(),
            };
            let empty_insights = shaman_protocol::InsightsReport {
                turns: shaman_protocol::TurnInsights::default(),
                quarter_hours: Vec::new(),
                tools: Vec::new(),
                compactions: shaman_protocol::CompactionInsights::default(),
                approvals: shaman_protocol::ApprovalInsights::default(),
                delegation: shaman_protocol::DelegationInsights::default(),
                cache: shaman_protocol::CacheInsights::default(),
            };
            w.metrics.pose_reports(
                crate::metrics::PosedMetricsReports {
                    origin: Origin::Local,
                    range: MetricsRange::ThirtyDays,
                    buckets,
                    usage: empty_usage,
                    insights: empty_insights,
                    workspaces: Vec::new(),
                },
                &zone,
            );
        }
        MetricsPose::Error => {
            w.metrics.pose_refusal(
                Origin::Local,
                MetricsRange::ThirtyDays,
                MetricsReadRefusal::Failed(
                    "Could not read metrics from this machine's server".to_owned(),
                ),
            );
        }
    }
}

/// Poses `window` with this machine's own Server lost past its 1-second grace, and with `failure` as the latest failed
/// recovery attempt when given.
fn lose_local_past_grace(
    window: &mut Window,
    failure: Option<shaman_client_model::events::RecoveryFailure>,
) {
    let _ = window.apply(ClientEvent::Lifecycle {
        event: Box::new(shaman_client_model::events::ManagedEvent::Recovering(
            shaman_managed_client::RecoveryStatus {
                attempt: if failure.is_some() { 2 } else { 1 },
                retry_in: std::time::Duration::from_millis(50),
                unreachable: None,
            },
        )),
        moment: std::time::Instant::now(),
    });
    if let Some(failure) = failure {
        let _ = window.apply(ClientEvent::Lifecycle {
            event: Box::new(
                shaman_client_model::events::ManagedEvent::RecoveryAttemptFailed(failure),
            ),
            moment: std::time::Instant::now(),
        });
    }
    let _ = window.apply(ClientEvent::GraceElapsed(Origin::Local));
}

/// Standing in the whole-window state `state`.
fn stands(window: &mut Window, state: WholeWindow) {
    window.server = ServerStanding::WholeWindow(state);
}

/// Attached to its Server, whose Settings say "system", laid out for `platform`.
fn attached(window: &mut Window, platform: Platform) {
    window.platform = platform;
    window.server = ServerStanding::Attached;
    fixtures::settled(window, AppearanceMode::System);
    // Its Server has said it opens in its user's home.
    let home = window.model.landing().source_directory();
    window
        .model
        .adopt_landing(shaman_protocol::ResolvedWorkspace::directory(home));
    // And that nothing was chosen on the Landing before.
    let _ = window.apply(ClientEvent::Lifecycle {
        event: Box::new(shaman_client_model::events::ManagedEvent::LandingMemory(
            Box::default(),
        )),
        moment: std::time::Instant::now(),
    });
}

/// Attached to its Server, laid out for `platform`, with this machine's Sessions listed and the first open, working in
/// a Worktree of its own on a branch.
fn working(window: &mut Window, platform: Platform) {
    attached(window, platform);
    open_on_a_branch(
        window,
        &Origin::Local,
        CheckoutKind::Main,
        "desktop-app-window",
    );
}

/// Lists a Session for each of [`TITLES`] on `origin`, the Landing standing on it, and opens the first, which works in
/// a Worktree of the kind `kind` that its Server reads as standing on `branch`, with an Icon beside its Title.
fn open_on_a_branch(window: &mut Window, origin: &Origin, kind: CheckoutKind, branch: &str) {
    let mut open = listed(window);
    let association = fixtures::worktree(fixtures::workspace(), kind);
    open.checkout = Some(association.clone());
    fixtures::reads_branch(window, origin, &association, branch);
    let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
    snapshot.icon = Some(ICON.to_owned());
    fixtures::conversation(&mut snapshot, 2);
    fixtures::open(window, snapshot);
}

/// The Icon a scene's open Session has beside its Title.
pub(crate) const ICON: &str = "md-rocket_launch";

/// Attached, laid out for this build's platform, under Settings that pin the form `mode` names. A scene sets no
/// native frame, which a scene's picture does not hold: the frame is forced as Settings land.
fn pinned(window: &mut Window, mode: AppearanceMode) {
    attached(window, Platform::current());
    fixtures::settled(window, mode);
}

/// The Titles of the Sessions a scene lists.
pub(crate) const TITLES: [&str; 4] = [
    "Draw the first window",
    "Keep a Transcript's rows in the model",
    "Hand the start's client to the runtime",
    "Measure a frame",
];

/// Attached, laid out for this build's platform, with the first listed Session open holding a Turn that worked for 48
/// seconds and settled, after a Turn of conversation; answers that Turn.
fn worked(window: &mut Window) -> shaman_protocol::TurnId {
    attached(window, Platform::current());
    let open = listed(window);
    let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
    fixtures::settled_conversation(&mut snapshot, 1);
    let (turn, _) = fixtures::worked(&mut snapshot);
    fixtures::open(window, snapshot);
    turn
}

/// Same as [`worked`], answering the settled Turn's File Change id.
pub(crate) fn worked_edit(window: &mut Window) -> shaman_protocol::ActivityId {
    let turn = worked(window);
    window
        .model
        .open()
        .snapshot()
        .expect("the worked Session is open")
        .activities
        .iter()
        .find_map(|activity| {
            (activity.turn_id() == Some(turn)
                && matches!(activity, shaman_protocol::Activity::FileChange { .. }))
            .then_some(activity.id())
        })
        .expect("the worked Turn holds a File Change")
}

/// Lists a Session for each of [`TITLES`], answering the first.
fn listed(window: &mut Window) -> shaman_protocol::Session {
    let now = window.sidebar.clock.now();
    let sessions = TITLES.map(|_| fixtures::session());
    fixtures::listing(
        window,
        sessions
            .iter()
            .zip(TITLES)
            .map(|(session, title)| fixtures::listed_at(session, title, now))
            .collect(),
    );
    sessions[0].clone()
}

/// The Issues browser over fixtures' issues as `adjust` leaves them, the first read whole with its image and linked to
/// the first Session listed, and the world that answers what is asked next.
pub(crate) fn pose_issues(
    w: &mut Window,
    adjust: impl FnOnce(&mut fixtures::issues::World),
) -> fixtures::issues::World {
    attached(w, Platform::current());
    let session = listed(w);
    w.composer.focused = false;
    let now = w.session_clock.now();
    let mut world = fixtures::issues::World::new(now);
    world.linked = vec![fixtures::issues::linked(session.id, TITLES[0], now.0)];
    adjust(&mut world);
    w.forge_media.pose(
        ForgeMedia {
            origin: Origin::Local,
            url: fixtures::issues::SHOT.to_owned(),
            repo: Some("acme/widgets".to_owned()),
        },
        crate::pictures::assets::solid_png(640, 280, [74, 112, 176]),
        now,
    );
    fixtures::issues::open(w, &mut world);
    world
}

/// The Sessions [`sidebar`] lists with a pull request each, standing every way one may, and the first open on its branch
/// with four files changed. Answers what its Servers would say.
pub(crate) fn pose_pull_requests(
    window: &mut Window,
    density: SidebarRowDensity,
) -> fixtures::pr::World {
    pose_work(window, density, Work::Opened)
}

/// How the open Session's work stands in [`pose_work`].
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Work {
    /// Its branch's pull request is open, and watched.
    Opened,
    /// The same, with another Session working in its Worktree.
    Beside,
    /// Its branch has no pull request yet.
    Unopened,
}

/// [`pose_pull_requests`], the open Session's work standing as `work` says.
pub(crate) fn pose_work(
    window: &mut Window,
    density: SidebarRowDensity,
    work: Work,
) -> fixtures::pr::World {
    use fixtures::pr::{NUMBER, TITLE, link, read, watched};
    use shaman_protocol::{PullRequestChecksState, PullRequestState, PullRequestWatchUntil};
    window.platform = Platform::current();
    window.server = ServerStanding::Attached;
    let _ = window.model.apply(fixtures::settings_event(|settings| {
        settings.sidebar.row_density = density;
    }));
    // A test holds each clock still at a moment of its own.
    let now = window.session_clock.now();
    let moved = window.sidebar.clock.now();
    let main = watched(
        link(NUMBER, TITLE, now),
        PullRequestWatchUntil::Checks,
        true,
        now,
    );
    let follows = watched(
        read(link(150, "Measure the band in every theme", now), |read| {
            read.is_draft = true;
            read.checks_state = PullRequestChecksState::Success;
            read.review_decision = shaman_protocol::PullRequestReviewDecision::Approved;
        }),
        PullRequestWatchUntil::Merged,
        false,
        now,
    );
    let merged = read(link(97, "Draw the band once", now), |read| {
        read.state = PullRequestState::Merged;
        read.checks_state = PullRequestChecksState::Success;
    });
    let closed = read(link(88, "Try the menu in the aside", now), |read| {
        read.state = PullRequestState::Closed;
    });
    let failing = read(link(161, "Chase the flaky pairing test", now), |read| {
        read.checks_state = PullRequestChecksState::Failure;
    });
    let opened = work != Work::Unopened;
    let rows = [
        (TITLES[0], opened.then(|| main.clone()), false),
        (
            "Measure the band in every theme",
            Some(follows.clone()),
            false,
        ),
        ("Chase the flaky pairing test", Some(failing), false),
        ("Try the menu in the aside", Some(closed), false),
        ("Port the keymap to chords", None, false),
        ("Draw the band once", Some(merged.clone()), true),
    ];
    let mut sessions = Vec::new();
    let mut items = Vec::new();
    for (place, (title, linked, settled)) in rows.into_iter().enumerate() {
        let mut session = fixtures::session();
        let beside = work == Work::Beside && place == 4;
        if place == 0 || beside {
            session = fixtures::pr::on_the_branch(session);
        }
        let mut item = fixtures::on_branch(
            fixtures::listed_at(&session, title, moved),
            if place == 0 {
                fixtures::pr::BRANCH
            } else {
                "topic"
            },
        );
        let summary = fixtures::summary_of(&mut item);
        summary.created_at = fixtures::before(moved, (place as u64 + 1) * 10 * fixtures::MINUTE);
        summary.linked_pull_requests = linked.into_iter().collect();
        if place == 0 && opened {
            item = fixtures::standing(item, SessionStanding::Monitoring, moved);
        }
        if beside {
            item = fixtures::standing(item, SessionStanding::Working, moved);
        }
        items.push(if settled {
            fixtures::set_aside(item, 1, moved)
        } else {
            item
        });
        sessions.push(session);
    }
    fixtures::listing(window, items);
    let mut snapshot = fixtures::snapshot(&sessions[0], TITLES[0]);
    snapshot.icon = Some(ICON.to_owned());
    fixtures::settled_conversation(&mut snapshot, 2);
    let mut world = fixtures::pr::World::new(now);
    if opened {
        world.links = vec![main, follows, merged];
        world.branch = Some(fixtures::pr::snapshot(TITLE, now));
    }
    fixtures::pr::open(
        window,
        snapshot,
        world.links.clone(),
        vec![fixtures::pr::issue_link(now)],
    );
    world.settle(window);
    world
}

/// The same with no pull request of its branch yet, the git actions open on all three steps.
fn pose_git_actions(window: &mut Window) -> fixtures::pr::World {
    let mut world = pose_work(window, SidebarRowDensity::Detailed, Work::Unopened);
    window.open_git_actions(Some(shaman_protocol::GitStackedAction::CommitPushPr));
    world.settle(window);
    world
}

/// The git action set out begun, its commit made and its push's hook at work. Answers what follows it, and the place in
/// what is said of it that comes next.
fn run_to_its_push(
    window: &mut Window,
    world: &mut fixtures::pr::World,
) -> (shaman_client_model::pull_request_work::WorkAsk, u64) {
    use shaman_client_model::pull_request_work::{CONFIRMS_AFTER_MS, WorkRequest};
    use shaman_protocol::{GitActionEventKind as Heard, GitActionPhase};
    // No frame draws here, so what one would have shown its reader is told of outright, longer ago than it must be:
    // the model's own clock stands where it was last told the time.
    let now = window.session_clock.now();
    let work = window.model.work_mut();
    let plan = work.action_plan().expect("it may be begun");
    work.note_plan_shown(
        plan,
        shaman_protocol::SessionTimestamp(now.0.saturating_sub(10 * CONFIRMS_AFTER_MS)),
    );
    work.begin_action();
    let followed = world
        .settle(window)
        .into_iter()
        .find(|ask| matches!(ask.request, WorkRequest::FollowAction { .. }))
        .expect("what began is followed");
    let next = hear(
        window,
        &followed,
        1,
        [
            Heard::PhaseStarted {
                phase: GitActionPhase::Commit,
            },
            Heard::HookStarted {
                hook: "pre-commit".to_owned(),
            },
            hook_wrote("cargo fmt --check"),
            Heard::HookFinished {
                hook: "pre-commit".to_owned(),
                exit_code: 0,
            },
            Heard::PhaseStarted {
                phase: GitActionPhase::Push,
            },
            Heard::HookStarted {
                hook: "pre-push".to_owned(),
            },
            hook_wrote("running 418 tests"),
        ],
    );
    (followed, next)
}

/// Says each of `heard` of the action `followed`, from the `seq`th, answering the place of what comes next.
fn hear(
    window: &mut Window,
    followed: &shaman_client_model::pull_request_work::WorkAsk,
    mut seq: u64,
    heard: impl IntoIterator<Item = shaman_protocol::GitActionEventKind>,
) -> u64 {
    for heard in heard {
        window
            .model
            .take_work_answer(shaman_client_model::pull_request_work::WorkAnswer {
                id: followed.id,
                result: Ok(fixtures::pr::event(seq, heard)),
            });
        seq += 1;
    }
    seq
}

fn hook_wrote(text: &str) -> shaman_protocol::GitActionEventKind {
    shaman_protocol::GitActionEventKind::HookOutput {
        stream: shaman_protocol::GitHookStream::Stdout,
        text: text.to_owned(),
    }
}

/// What the action came to by its commit.
fn its_commit() -> shaman_protocol::GitActionOutcome {
    shaman_protocol::GitActionOutcome {
        branch: None,
        commit: Some(shaman_protocol::GitCommitOutcome {
            sha: "9a4f1c2d".to_owned(),
            subject: "fix(menu): keep the scope menu clear of the band".to_owned(),
            copy: None,
            index_problem: None,
        }),
        push: None,
        pr: None,
        failed_phase: None,
        error: None,
    }
}

/// The same stopped by that hook.
fn run_to_a_failed_push(window: &mut Window, world: &mut fixtures::pr::World) {
    use shaman_protocol::{GitActionError, GitActionErrorKind, GitActionEventKind as Heard};
    let (followed, next) = run_to_its_push(window, world);
    let outcome = shaman_protocol::GitActionOutcome {
        failed_phase: Some(shaman_protocol::GitActionPhase::Push),
        error: Some(GitActionError::new(
            GitActionErrorKind::HookFailed,
            "the pre-push hook failed with code 101",
        )),
        ..its_commit()
    };
    hear(
        window,
        &followed,
        next,
        [
            hook_wrote("test menu::tests::the_menu_stands_clear_of_the_band ... FAILED"),
            hook_wrote("test result: FAILED. 417 passed; 1 failed; 0 ignored"),
            Heard::HookFinished {
                hook: "pre-push".to_owned(),
                exit_code: 101,
            },
            Heard::ActionFailed {
                outcome: Box::new(outcome),
            },
        ],
    );
    nothing_changed(window, world, 1);
}

/// The same pushed, and its pull request opened.
fn run_to_its_end(window: &mut Window, world: &mut fixtures::pr::World) {
    use fixtures::pr::{NUMBER, TITLE, named};
    use shaman_protocol::{GitActionEventKind as Heard, GitActionPhase};
    let (followed, next) = run_to_its_push(window, world);
    world.branch = Some(fixtures::pr::snapshot(TITLE, world.now));
    let outcome = shaman_protocol::GitActionOutcome {
        pr: Some(shaman_protocol::GitPullRequestOutcome {
            pull_request: named(NUMBER),
            url: named(NUMBER).page(),
            title: TITLE.to_owned(),
            base_branch: "main".to_owned(),
            is_draft: false,
            already_open: false,
            linked: true,
            copy: None,
        }),
        ..its_commit()
    };
    hear(
        window,
        &followed,
        next,
        [
            hook_wrote("test result: ok. 418 passed; 0 failed; 0 ignored"),
            Heard::HookFinished {
                hook: "pre-push".to_owned(),
                exit_code: 0,
            },
            Heard::PhaseStarted {
                phase: GitActionPhase::Pr,
            },
            Heard::ActionFinished {
                outcome: Box::new(outcome),
            },
        ],
    );
    nothing_changed(window, world, 0);
}

/// The commit an action made is no longer changed, and `ahead` commits of its branch are nobody else's.
fn nothing_changed(window: &mut Window, world: &mut fixtures::pr::World, ahead: u64) {
    world.tree.unstaged.clear();
    world.tree.untracked.clear();
    world.tree.ahead_count = ahead;
    world.settle(window);
}

/// The Sessions a Sidebar scene lists among the active: each Title, and the Standing it stands in.
pub(crate) const SIDEBAR_ACTIVE: [(&str, Option<SessionStanding>); 5] = [
    (
        "Draw the Sidebar at three densities",
        Some(SessionStanding::Working),
    ),
    (
        "Migrate relay storage to SQLite, keeping every Login a Relay holds as it stood before the move",
        Some(SessionStanding::NeedsIntervention(Waiting {
            approvals: 1,
            questionnaires: 0,
        })),
    ),
    (
        "Chase the flaky pairing test",
        Some(SessionStanding::Failed),
    ),
    (
        "Watch CI on the release branch",
        Some(SessionStanding::Monitoring),
    ),
    ("Port the keymap to chords", None),
];

/// How many Sessions a Sidebar scene's settled shelf holds: more than the shelf opens on.
pub(crate) const SIDEBAR_SETTLED: usize = 14;

/// Attached, with `density` the row density its Settings choose, listing [`SIDEBAR_ACTIVE`], a Session it cannot read
/// and [`SIDEBAR_SETTLED`] set aside, and the first open. Answers the active rows' Sessions, the unreadable one last.
fn sidebar(window: &mut Window, density: SidebarRowDensity) -> Vec<SessionReference> {
    window.platform = Platform::current();
    window.server = ServerStanding::Attached;
    let _ = window.model.apply(fixtures::settings_event(|settings| {
        settings.sidebar.row_density = density;
    }));
    // One moment, the Sidebar's own, the whole listing is stamped from.
    let now = window.sidebar.clock.now();
    let sessions = (0..SIDEBAR_ACTIVE.len() + 1 + SIDEBAR_SETTLED)
        .map(|_| fixtures::session())
        .collect::<Vec<_>>();
    let mut items = Vec::new();
    for (at, (session, (title, standing))) in sessions.iter().zip(SIDEBAR_ACTIVE).enumerate() {
        let mut item = fixtures::on_branch(
            fixtures::listed_at(session, title, now),
            &format!("branch-{at}"),
        );
        // Newest created first: the first is the newest.
        fixtures::summary_of(&mut item).created_at =
            fixtures::before(now, (at as u64 + 1) * fixtures::MINUTE * 10);
        if let Some(standing) = standing {
            item = fixtures::standing(item, standing, now);
        }
        items.push(item);
    }
    let unreadable = &sessions[SIDEBAR_ACTIVE.len()];
    items.push(fixtures::unreadable(
        unreadable,
        "Thread from an older Shaman that cannot be read",
        now,
    ));
    for (day, session) in sessions[SIDEBAR_ACTIVE.len() + 1..].iter().enumerate() {
        let title = format!("Settled work {}", day + 1);
        items.push(fixtures::set_aside(
            fixtures::listed_at(session, &title, now),
            day as u64 + 1,
            now,
        ));
    }
    fixtures::listing(window, items);
    fixtures::open(
        window,
        fixtures::snapshot(&sessions[0], SIDEBAR_ACTIVE[0].0),
    );
    sessions[..=SIDEBAR_ACTIVE.len()]
        .iter()
        .map(|session| window.model.on_landing_origin(session.id))
        .collect()
}

/// A development build's start that failed for `cause`, its log's tail shown where `log_open`.
fn failed(window: &mut Window, cause: Cause, log_open: bool) {
    window.development = true;
    window.server = ServerStanding::WholeWindow(WholeWindow::StartFailed(StartFailed {
        failure: start_failure(cause),
        log_open,
    }));
}

/// A start that failed for `cause`, with a log of a few lines.
pub(crate) fn start_failure(cause: Cause) -> StartFailure {
    StartFailure {
        cause,
        error: None,
        log: Some(PathBuf::from("~/.local/state/shaman/debug/server.log")),
        log_tail: Some(
            "2026-11-28T09:14:02Z  INFO shaman::server: starting\n\
             2026-11-28T09:14:02Z ERROR shaman::server: open the Session database: disk I/O error"
                .to_owned(),
        ),
    }
}

/// A bare Repository resolution with no working copy yet.
fn bare_repository_resolved() -> shaman_protocol::ResolvedWorkspace {
    let root = fixtures::workspace().join("bare.git");
    let repository = shaman_protocol::Repository {
        id: shaman_protocol::RepositoryId("bare-repo".to_owned()),
        system: "git".to_owned(),
        metadata_directory: root.clone(),
        location: shaman_protocol::RepositoryLocation::Bare { root: root.clone() },
        availability: shaman_protocol::SourceControlAvailability::Available,
        capabilities: shaman_protocol::SourceControlCapabilities {
            create_checkout: shaman_protocol::SourceControlCapability::Available,
            remove_checkout: shaman_protocol::SourceControlCapability::Available,
            ..shaman_protocol::SourceControlCapabilities::discovery_only()
        },
        origin_url: None,
    };
    let mut workspace = shaman_protocol::Workspace::directory(root);
    workspace.repository = Some(Box::new(repository));
    workspace.source_control = shaman_protocol::SourceControlAvailability::Available;
    shaman_protocol::ResolvedWorkspace {
        execution_status: shaman_protocol::ExecutionDirectoryStatus::RequiresWorkingCopy,
        workspace,
        execution_directory: None,
        checkout: None,
        checkouts: Vec::new(),
    }
}

/// Stands the Landing in the Sidekick Workspace, knowing its Server's paths so it reads "Sidekick".
fn pose_sidekick(window: &mut Window) {
    let home = fixtures::workspace()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(fixtures::workspace);
    let sidekick_path = home.join(".shaman").join("sidekick");
    let paths = shaman_protocol::WorkspacePaths {
        home: Some(home.to_string_lossy().into_owned()),
        sidekick_workspace: Some(sidekick_path.to_string_lossy().into_owned()),
        ..shaman_protocol::WorkspacePaths::default()
    };
    let listing = shaman_protocol::WorkspaceListing {
        revision: shaman_protocol::WorkspaceListingRevision {
            run: Default::default(),
            changes: 1,
        },
        workspace_paths: paths.clone(),
        workspaces: Vec::new(),
    };
    let origin = window.model.landing_origin().clone();
    let _ = window.model.apply(ClientEvent::Lifecycle {
        event: Box::new(shaman_managed_client::ManagedEvent::WorkspaceListing(
            listing,
        )),
        moment: std::time::Instant::now(),
    });
    if origin != Origin::Local {
        let _ = window.model.apply(ClientEvent::Catalog {
            origin,
            event: Box::new(shaman_managed_client::ManagedEvent::WorkspaceListing(
                shaman_protocol::WorkspaceListing {
                    revision: shaman_protocol::WorkspaceListingRevision {
                        run: Default::default(),
                        changes: 1,
                    },
                    workspace_paths: paths,
                    workspaces: Vec::new(),
                },
            )),
            moment: std::time::Instant::now(),
        });
    }
    let resolved = shaman_protocol::ResolvedWorkspace::directory(sidekick_path);
    window.model.adopt_landing(resolved);
}

/// Opens the Workspace Picker populated with current, normal, bare, and unavailable Workspaces.
fn pose_workspace_picker(window: &mut Window) {
    let root = fixtures::workspace();
    let home = root
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.clone());
    let mut current = window.model.landing().workspace().clone();
    current.description = Some(shaman_protocol::WorkspaceDescription {
        text: "Desktop client and shared protocol workspace".to_owned(),
        set: true,
    });
    let mut bare = bare_repository_resolved().workspace;
    bare.description = Some(shaman_protocol::WorkspaceDescription {
        text: "Bare repository waiting for a working copy".to_owned(),
        set: true,
    });
    let mut missing = shaman_protocol::Workspace::directory(home.join("archived"));
    missing.unavailable = Some(shaman_protocol::WorkspaceUnavailability::Gone);
    let listing = shaman_protocol::WorkspaceListing {
        revision: shaman_protocol::WorkspaceListingRevision {
            run: Default::default(),
            changes: 1,
        },
        workspace_paths: shaman_protocol::WorkspacePaths {
            home: Some(home.to_string_lossy().into_owned()),
            ..shaman_protocol::WorkspacePaths::default()
        },
        workspaces: vec![current, bare, missing],
    };
    let request = window.model.open_workspace_picker(
        shaman_client_model::destination::DestinationPurpose::Landing(
            shaman_client_model::landing::LandedBy::Choice,
        ),
    );
    window.model.workspace_picker_mut().load(&request, listing);
    window.model.workspace_picker_mut().select_next();
}

/// Opens the Worktree Selector with main + linked Worktrees, optionally showing the removal preview.
fn pose_worktree_picker(window: &mut Window, with_removal_preview: bool) {
    let root = fixtures::workspace();
    let linked_root = root.parent().unwrap_or(&root).join("work-feature");
    let mut resolved = fixtures::in_a_repository(&root, &root, "main");
    if let Some(repo) = resolved.workspace.repository.as_deref_mut() {
        repo.capabilities.create_checkout = shaman_protocol::SourceControlCapability::Available;
        repo.capabilities.remove_checkout = shaman_protocol::SourceControlCapability::Available;
    }
    let linked_assoc = fixtures::worktree(linked_root.clone(), CheckoutKind::Linked);
    let linked_summary = shaman_protocol::CheckoutSummary {
        association: linked_assoc.clone(),
        revision: Some(shaman_protocol::CheckoutRevision::Branch {
            name: "feature/pickers".to_owned(),
            commit: Some("abcdef0123456789".to_owned()),
        }),
        availability: shaman_protocol::SourceControlAvailability::Available,
    };
    resolved.checkouts.push(linked_summary.clone());
    let repo = resolved
        .workspace
        .repository
        .as_deref()
        .cloned()
        .expect("fixture repository");
    window.model.worktree_picker_mut().open(
        shaman_client_model::destination::DestinationPurpose::Landing(
            shaman_client_model::landing::LandedBy::Choice,
        ),
    );
    window.model.worktree_picker_mut().load(resolved);
    if with_removal_preview {
        window.model.worktree_picker_mut().select_index(2);
        let ask = window
            .model
            .worktree_picker_mut()
            .request_preview_for_selected()
            .expect("linked worktree is removable");
        let request_id = match ask {
            shaman_client_model::worktree_picker::WorktreeRemovalAsk::Preview {
                request_id,
                ..
            } => request_id,
            _ => unreachable!(),
        };
        let preview = shaman_protocol::CheckoutRemovalPreview {
            target: shaman_protocol::CheckoutRemovalTarget {
                repository: repo,
                checkout: linked_assoc,
            },
            inspection: shaman_protocol::CheckoutRemovalInspection {
                checkout: linked_summary,
                tracked: vec![
                    "src/lib.rs".to_owned(),
                    "src/main.rs".to_owned(),
                    "Cargo.toml".to_owned(),
                ],
                untracked: vec!["notes.txt".to_owned()],
                ignored: vec![
                    "target/a".to_owned(),
                    "target/b".to_owned(),
                    "target/c".to_owned(),
                    "target/d".to_owned(),
                ],
                lock: Some("pinned by release check".to_owned()),
                initialized_submodules: Vec::new(),
            },
            branch_outcome: shaman_protocol::CheckoutBranchOutcome::Retained,
            affected_sessions: 2,
            working_sessions: 0,
            pending_moves: 0,
        };
        let _ = window.model.take_checkout_removal_result(
            request_id,
            Ok(shaman_protocol::RemoveCheckoutResult {
                preview,
                removed: false,
                error: None,
            }),
        );
    }
}

/// Opens the Directory Browser with sample child directories loaded.
fn pose_directory_browser(window: &mut Window) {
    let root = fixtures::workspace();
    let origin = window.model.landing_origin().clone();
    let ask = window.model.directory_browser_mut().open(
        origin,
        root.clone(),
        shaman_client_model::directory_browser::DirectoryBrowserProvenance::Standalone(
            shaman_client_model::destination::DestinationPurpose::Landing(
                shaman_client_model::landing::LandedBy::Choice,
            ),
        ),
    );
    window.pickers.browser_path = rune::TextEdit::new(window.model.directory_browser().field());
    let listing = shaman_protocol::DirectoryListing {
        root: root.clone(),
        parent: root.parent().map(PathBuf::from),
        source_control: shaman_protocol::DirectorySourceControl::RepositoryRoot {
            revision: Some(shaman_protocol::CheckoutRevision::Branch {
                name: "main".to_owned(),
                commit: None,
            }),
        },
        children: vec![
            shaman_protocol::ChildDirectory {
                name: "crates".to_owned(),
                path: root.join("crates"),
                source_control: shaman_protocol::DirectorySourceControl::Plain,
                hidden: false,
            },
            shaman_protocol::ChildDirectory {
                name: "docs".to_owned(),
                path: root.join("docs"),
                source_control: shaman_protocol::DirectorySourceControl::Plain,
                hidden: false,
            },
            shaman_protocol::ChildDirectory {
                name: "mirror.git".to_owned(),
                path: root.join("mirror.git"),
                source_control: shaman_protocol::DirectorySourceControl::BareRepository,
                hidden: false,
            },
        ],
    };
    let _ = window
        .model
        .directory_browser_mut()
        .load(ask.listing_id, Ok(listing));
}

/// Attached, the Landing on `studio`, listing studio's Sessions with the first open.
fn sidebar_remote(window: &mut Window) {
    attached(window, Platform::current());
    let studio = Origin::Remote("studio".to_owned());
    fixtures::remotes(
        window,
        vec![
            fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available),
            fixtures::remote("laptop", "bb", shaman_protocol::RemoteStatus::Available),
        ],
    );
    fixtures::landing_moved(window, studio.clone());
    let now = window.sidebar.clock.now();
    let first = fixtures::session();
    let second = fixtures::session();
    let mut first_listed = fixtures::standing(
        fixtures::on_branch(
            fixtures::listed_at(&first, "Compile on studio GPU", now),
            "remote-work",
        ),
        SessionStanding::Working,
        now,
    );
    fixtures::summary_of(&mut first_listed).created_at =
        fixtures::before(now, 10 * fixtures::MINUTE);
    let mut second_listed = fixtures::on_branch(
        fixtures::listed_at(&second, "Index remote repository", now),
        "main",
    );
    fixtures::summary_of(&mut second_listed).created_at =
        fixtures::before(now, 20 * fixtures::MINUTE);
    fixtures::listing(window, vec![first_listed, second_listed]);
    let mut snapshot = fixtures::snapshot(&first, "Compile on studio GPU");
    let association = fixtures::worktree(fixtures::workspace(), CheckoutKind::Linked);
    snapshot.session.checkout = Some(association.clone());
    fixtures::open(window, snapshot);
    fixtures::reads_branch(window, &studio, &association, "remote-work");
}

/// Attached, listing every machine: mixing this machine's Sessions with `studio`'s; when `studio_unreachable` is true,
/// `studio` is recovering so its rows stand dimmed above its slim `[unreachable]` row.
fn sidebar_machines(window: &mut Window, studio_unreachable: bool) {
    attached(window, Platform::current());
    let studio = Origin::Remote("studio".to_owned());
    let now = window.sidebar.clock.now();
    let local_active = fixtures::session();
    let local_settled = fixtures::session();
    let remote_active = fixtures::session();
    let remote_settled = fixtures::session();

    let mut local_active_item = fixtures::standing(
        fixtures::on_branch(
            fixtures::listed_at(&local_active, "Local desktop polish", now),
            "main",
        ),
        SessionStanding::Working,
        now,
    );
    fixtures::summary_of(&mut local_active_item).created_at =
        fixtures::before(now, 5 * fixtures::MINUTE);

    let local_settled_item = fixtures::set_aside(
        fixtures::listed_at(&local_settled, "Local settled session", now),
        2,
        now,
    );

    let mut remote_active_item = fixtures::standing(
        fixtures::on_branch(
            fixtures::listed_at(&remote_active, "Studio build pipeline", now),
            "release",
        ),
        SessionStanding::Done,
        now,
    );
    fixtures::summary_of(&mut remote_active_item).created_at =
        fixtures::before(now, 10 * fixtures::MINUTE);

    let remote_settled_item = fixtures::set_aside(
        fixtures::listed_at(&remote_settled, "Studio old migration", now),
        3,
        now,
    );

    fixtures::listing_across(
        window,
        vec![fixtures::remote(
            "studio",
            "aa",
            if studio_unreachable {
                shaman_protocol::RemoteStatus::Unavailable
            } else {
                shaman_protocol::RemoteStatus::Available
            },
        )],
        vec![
            (Origin::Local, vec![local_active_item, local_settled_item]),
            (
                studio.clone(),
                vec![remote_active_item, remote_settled_item],
            ),
        ],
    );
    if studio_unreachable {
        fixtures::mark_unreachable(window, studio);
    }
    let snapshot = fixtures::snapshot(&local_active, "Local desktop polish");
    fixtures::open(window, snapshot);
}

#[derive(Clone, Copy)]
enum SubagentScenePose {
    ChildOpen,
    GrandchildIntervention,
    TopLevelPicker,
    ReadingBack,
    Monitoring,
}

/// Poses a nested Subagent tree (`top` -> `scout` -> `tracer`, plus settled `verifier`) for visual inspection.
fn pose_subagent_tree(window: &mut Window, pose: SubagentScenePose) {
    attached(window, Platform::current());
    let top = listed(window);
    let scout = fixtures::subagent_session(top.id, "claude", Some("claude-sonnet-4-6"));
    let tracer = fixtures::subagent_session(scout.id, "claude", Some("claude-haiku-4-5"));
    let verifier = fixtures::subagent_session(top.id, "claude", Some("claude-sonnet-4-6"));
    let top_ref = SessionReference::new(Origin::Local, top.id);

    let mut tracer_entry = fixtures::tree_entry(
        tracer.id,
        scout.id,
        0,
        "Tracer",
        "Trace subagent focus transitions",
        shaman_protocol::ActivityStatus::Active,
        Some("claude-haiku-4-5"),
    );
    tracer_entry.needs_intervention = true;
    let mut tree = shaman_protocol::SubagentTreeSnapshot {
        revision: shaman_protocol::SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &top,
            TITLES[0],
            Some("claude"),
            Some(shaman_protocol::ActivityStatus::Active),
        ),
        subagents: vec![
            fixtures::tree_entry(
                scout.id,
                top.id,
                0,
                "Scout",
                "Inspect the Aside tree",
                shaman_protocol::ActivityStatus::Active,
                Some("claude-sonnet-4-6"),
            ),
            tracer_entry,
            fixtures::tree_entry(
                verifier.id,
                top.id,
                1,
                "Verifier",
                "Check cross-platform list keys",
                shaman_protocol::ActivityStatus::Completed,
                Some("claude-sonnet-4-6"),
            ),
        ],
    };

    match pose {
        SubagentScenePose::Monitoring => {
            let now = window.session_clock.now().0;
            let ago = |ms| Some(shaman_protocol::SessionTimestamp(now.saturating_sub(ms)));
            let since = ago(31 * 60_000);
            tree.top_level.status = Some(shaman_protocol::ActivityStatus::Completed);
            tree.top_level.working_since = None;
            tree.top_level.own_working_since = None;
            tree.top_level.monitoring_since = since;
            let [scout, tracer, _] = &mut tree.subagents[..] else {
                unreachable!("the tree holds three Subagents");
            };
            for (entry, status, since) in [
                (scout, shaman_protocol::ActivityStatus::Completed, since),
                (
                    tracer,
                    shaman_protocol::ActivityStatus::Failed,
                    ago(2 * 60_000),
                ),
            ] {
                entry.status = status;
                entry.working_since = None;
                entry.needs_intervention = false;
                entry.monitoring_since = since;
            }
            let mut snapshot = fixtures::snapshot(&top, TITLES[0]);
            fixtures::settled_conversation(&mut snapshot, 3);
            snapshot.session.monitoring_since = since;
            snapshot.running_subagents = 2;
            fixtures::open(window, snapshot);
            fixtures::subagent_tree(window, top_ref, tree);
        }
        SubagentScenePose::ChildOpen => {
            let mut snapshot = fixtures::snapshot(&scout, "Inspect the Aside tree");
            snapshot.session.status = shaman_protocol::SessionStatus::Active;
            snapshot.session.working_since = Some(shaman_protocol::SessionTimestamp(
                window.session_clock.now().0.saturating_sub(34_000),
            ));
            let working = fixtures::turn(shaman_protocol::TurnStatus::Active);
            let turn_id = working.id;
            fixtures::say(
                &mut snapshot,
                turn_id,
                shaman_protocol::MessageRole::User,
                shaman_protocol::MessageStatus::Completed,
                "Inspect the Aside tree and trace focus transitions.",
            );
            fixtures::act(
                &mut snapshot,
                fixtures::subagent_activity(
                    turn_id,
                    tracer.id,
                    "Tracer",
                    "Trace subagent focus transitions",
                    shaman_protocol::ActivityStatus::Active,
                    Some("claude-haiku-4-5"),
                    false,
                ),
            );
            snapshot.turns.push(working);
            snapshot.current_model = Some(fixtures::working_model(
                turn_id,
                "claude",
                "claude-sonnet-4-6",
            ));
            snapshot
                .subagent_interventions
                .push(fixtures::subagent_pending_intervention(
                    tracer.id, tracer.id,
                ));
            fixtures::open(window, snapshot);
            fixtures::subagent_tree(window, SessionReference::new(Origin::Local, scout.id), tree);
        }
        SubagentScenePose::GrandchildIntervention => {
            let mut snapshot = fixtures::snapshot(&tracer, "Trace subagent focus transitions");
            snapshot.session.status = shaman_protocol::SessionStatus::Active;
            let (working, _) = fixtures::still_working(&mut snapshot);
            snapshot.current_model = Some(fixtures::working_model(
                working,
                "claude",
                "claude-haiku-4-5",
            ));
            fixtures::pending_approval(
                &mut snapshot,
                working,
                shaman_protocol::ApprovalSubject::Command {
                    command: "cargo nextest run -p shaman-desktop".to_owned(),
                    cwd: Some(fixtures::workspace()),
                    actions: Vec::new(),
                },
                None,
                Some("Verify subagent focus handling"),
            );
            fixtures::open(window, snapshot);
            fixtures::subagent_tree(
                window,
                SessionReference::new(Origin::Local, tracer.id),
                tree,
            );
            window.present_intervention_if_unblocked();
        }
        SubagentScenePose::TopLevelPicker | SubagentScenePose::ReadingBack => {
            let mut snapshot = fixtures::snapshot(&top, TITLES[0]);
            let reading_back = matches!(pose, SubagentScenePose::ReadingBack);
            if reading_back {
                fixtures::settled_conversation(&mut snapshot, 20);
            }
            let since = Some(shaman_protocol::SessionTimestamp(
                window.session_clock.now().0.saturating_sub(52_000),
            ));
            snapshot.session.working_since = since;
            let (working, _) = fixtures::still_working(&mut snapshot);
            if reading_back {
                tree.top_level.working_since = since;
                tree.top_level.own_working_since = since;
                for entry in &mut tree.subagents {
                    if entry.working_since.is_some() {
                        entry.working_since = since;
                    }
                }
                snapshot.current_model = Some(fixtures::working_model(
                    working,
                    "claude",
                    "claude-sonnet-4-5-20250929[1m]",
                ));
            }
            fixtures::act(
                &mut snapshot,
                fixtures::subagent_activity(
                    working,
                    scout.id,
                    "Scout",
                    "Inspect the Aside tree",
                    shaman_protocol::ActivityStatus::Active,
                    Some("claude-sonnet-4-6"),
                    false,
                ),
            );
            fixtures::open(window, snapshot);
            fixtures::subagent_tree(window, top_ref, tree);
            if !reading_back {
                window.open_subagent_picker();
            }
        }
    }
}

#[derive(Clone, Copy)]
enum RemoteTreePose {
    TopLevelPicker,
    RemoteOpen,
    RemoteUnreachable,
    FromPeer,
}

/// Poses the tree `fixtures::remote_tree` holds, spanning Workspaces and Servers, for visual inspection.
fn pose_remote_tree(window: &mut Window, pose: RemoteTreePose) {
    use fixtures::remote_tree::{STUDIO_FP, p_snapshot, r_snapshot, r_worktree, studio, tree};

    attached(window, Platform::current());
    let mut tree = tree();
    let now = window.session_clock.now();
    // What works has worked a while before the scene's now.
    let since = |ago: u64| Some(shaman_protocol::SessionTimestamp(now.0.saturating_sub(ago)));
    let top = &mut tree.snapshot.top_level;
    if top.working_since.is_some() {
        top.working_since = since(260_000);
        top.own_working_since = since(260_000);
    }
    for (at, entry) in tree.snapshot.subagents.iter_mut().enumerate() {
        if entry.working_since.is_some() {
            entry.working_since = since(20_000 + 37_000 * at as u64);
        }
    }
    if let RemoteTreePose::FromPeer = pose {
        // On the Server serving it, R is a Session of this machine's, and its parent's tree is not.
        let mut snapshot = r_snapshot(&tree, now);
        snapshot.session.checkout = None;
        snapshot.queued_delegations = 1;
        fixtures::open(window, snapshot);
        return;
    }
    fixtures::remotes(
        window,
        vec![fixtures::remote(
            "studio",
            STUDIO_FP,
            shaman_protocol::RemoteStatus::Available,
        )],
    );
    let listed = window.sidebar.clock.now();
    fixtures::listing(
        window,
        vec![fixtures::standing(
            fixtures::listed_at(&tree.p, "Balance the books", listed),
            SessionStanding::Working,
            listed,
        )],
    );
    let p = p_snapshot(&tree);
    let turns = p.turns.iter().map(|turn| turn.id).collect::<Vec<_>>();
    fixtures::open(window, p);
    fixtures::subagent_tree(window, tree.p_ref(), tree.snapshot.clone());
    if let RemoteTreePose::TopLevelPicker = pose {
        // The delegations stand behind their Turn's fold.
        for turn in turns {
            window.toggle_turn(turn);
        }
        window.open_subagent_picker();
        return;
    }
    fixtures::reads_branch(window, &studio(), &r_worktree(), "ledger-audit");
    let snapshot = r_snapshot(&tree, now);
    let _ = window.model.apply(ClientEvent::Reader(
        shaman_client_model::entrance::ReaderAct::OpenSession(
            tree.r_ref(),
            std::time::Instant::now(),
        ),
    ));
    let _ = window.model.apply(ClientEvent::SessionAttached {
        snapshot: Box::new(snapshot),
        moment: std::time::Instant::now(),
    });
    if let RemoteTreePose::RemoteUnreachable = pose {
        pose_remote_unreachable_past_grace(window, &studio(), None);
    }
}

/// Poses a Sidekick's Session open with its Subagents in the Aside and the Subagent Picker docked over the composer,
/// two Sessions of the user's listed beside it in the Sidebar.
fn pose_sidekick_tree(window: &mut Window) {
    attached(window, Platform::current());
    let now = window.sidebar.clock.now();
    let sidekick = fixtures::session();
    let scout = fixtures::subagent_session(sidekick.id, "claude", Some("claude-sonnet-4-6"));
    let reviewer = fixtures::subagent_session(sidekick.id, "claude", Some("claude-sonnet-4-6"));
    let began = fixtures::session();
    let acted_on = fixtures::session();

    fixtures::listing(
        window,
        vec![
            fixtures::standing(
                fixtures::listed_at(&sidekick, "Sidekick", now),
                SessionStanding::Working,
                now,
            ),
            fixtures::standing(
                fixtures::listed_at(&began, "Refactor client tree", now),
                SessionStanding::Working,
                now,
            ),
            fixtures::listed_at(&acted_on, "Triage flaky test", now),
        ],
    );

    let tree = shaman_protocol::SubagentTreeSnapshot {
        revision: shaman_protocol::SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &sidekick,
            "Sidekick",
            Some("claude"),
            Some(shaman_protocol::ActivityStatus::Active),
        ),
        subagents: vec![
            fixtures::tree_entry(
                scout.id,
                sidekick.id,
                0,
                "Scout",
                "Check open issues",
                shaman_protocol::ActivityStatus::Active,
                Some("claude-sonnet-4-6"),
            ),
            fixtures::tree_entry(
                reviewer.id,
                sidekick.id,
                1,
                "Reviewer",
                "Read the release notes",
                shaman_protocol::ActivityStatus::Completed,
                Some("claude-sonnet-4-6"),
            ),
        ],
    };
    let mut snapshot = fixtures::snapshot(&sidekick, "Sidekick");
    fixtures::still_working(&mut snapshot);
    fixtures::open(window, snapshot);
    fixtures::subagent_tree(
        window,
        SessionReference::new(Origin::Local, sidekick.id),
        tree,
    );
    window.open_subagent_picker();
}

/// Marks `origin` as Unreachable past its 1-second grace in both the connection tracker and Sidebar.
fn pose_remote_unreachable_past_grace(
    window: &mut Window,
    origin: &Origin,
    reason: Option<shaman_protocol::UnreachableReason>,
) {
    let status = shaman_client_model::events::RecoveryStatus {
        attempt: 1,
        retry_in: std::time::Duration::from_millis(50),
        unreachable: reason,
    };
    window
        .model
        .sidebar_mut()
        .mark_origin_recovering(origin.clone());
    let _ = window.apply(ClientEvent::Catalog {
        origin: origin.clone(),
        event: Box::new(shaman_client_model::events::ManagedEvent::Recovering(
            status,
        )),
        moment: std::time::Instant::now(),
    });
    window.model.present_recovery_now(origin);
}

/// Poses an open working Remote Session on `studio` whose Remote stopped answering past its grace.
fn pose_unreachable_remote_open(
    window: &mut Window,
    reason: Option<shaman_protocol::UnreachableReason>,
) {
    attached(window, Platform::current());
    let remote = Origin::Remote("studio".to_owned());
    let local = fixtures::session();
    let studio_session = fixtures::session();
    let now = window.session_clock.now();
    fixtures::listing_across(
        window,
        vec![fixtures::remote(
            "studio",
            "aa",
            shaman_protocol::RemoteStatus::Available,
        )],
        vec![
            (
                Origin::Local,
                vec![fixtures::listed_at(&local, TITLES[0], now)],
            ),
            (
                remote.clone(),
                vec![fixtures::listed_at(
                    &studio_session,
                    "Ship desktop release",
                    now,
                )],
            ),
        ],
    );
    fixtures::landing_moved(window, remote.clone());
    let mut snapshot = fixtures::snapshot(&studio_session, "Ship desktop release");
    fixtures::still_working(&mut snapshot);
    snapshot.session.working_since = Some(shaman_protocol::SessionTimestamp(
        window.session_clock.now().0.saturating_sub(12_000),
    ));
    fixtures::open(window, snapshot);
    window.composer.text = "Follow up once studio answers".to_owned();
    window.composed();
    pose_remote_unreachable_past_grace(window, &remote, reason);
}

/// Builds an [`shaman_protocol::AttachmentDescriptor`] for a PNG seeded into `window.pictures`.
fn seed_scene_png(
    window: &mut Window,
    width: u32,
    height: u32,
    rgb: [u8; 3],
) -> shaman_protocol::AttachmentDescriptor {
    let bytes = crate::pictures::assets::solid_png(width, height, rgb);
    let descriptor = shaman_protocol::AttachmentDescriptor {
        id: shaman_protocol::AttachmentId::of_bytes(&bytes),
        kind: shaman_protocol::AttachmentKind::Image { width, height },
        mime_type: "image/png".to_owned(),
        byte_length: bytes.len() as u64,
    };
    window.pictures.seed_ready(descriptor.id.clone(), bytes);
    descriptor
}

/// Opens a clean single-Turn picture scene with user Attachments and an Agent Message carrying `pictures`.
fn open_picture_scene(
    window: &mut Window,
    title: &str,
    prompt_text: &str,
    prompt_attachments: Vec<(String, shaman_protocol::AttachmentDescriptor)>,
    agent_content: &str,
    agent_pictures: Vec<shaman_protocol::MessagePicture>,
) -> (
    shaman_protocol::SessionReference,
    shaman_protocol::MessageId,
    shaman_protocol::MessageId,
) {
    attached(window, Platform::current());
    let session = fixtures::session();
    let now = window.session_clock.now();
    fixtures::listing(window, vec![fixtures::listed_at(&session, title, now)]);
    let mut snapshot = fixtures::snapshot(&session, title);
    let turn_id = shaman_protocol::TurnId::new();
    let user_id = shaman_protocol::MessageId::new();
    let agent_id = shaman_protocol::MessageId::new();

    let mut bindings = Vec::new();
    for (label, descriptor) in prompt_attachments {
        let start = prompt_text.find(&label).unwrap_or(0);
        let end = (start + label.len()).min(prompt_text.len());
        bindings.push(shaman_protocol::AttachmentBinding {
            attachment_id: descriptor.id.clone(),
            label,
            span: shaman_protocol::TextSpan::from(start..end),
        });
        snapshot.attachments.push(descriptor);
    }

    snapshot.turns = vec![shaman_protocol::Turn {
        id: turn_id,
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status: shaman_protocol::TurnStatus::Completed,
        started_at: Some(shaman_protocol::SessionTimestamp(
            now.0.saturating_sub(2_000),
        )),
        settled_at: Some(now),
        last_output_at: Some(now),
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    }];
    snapshot.messages = vec![
        shaman_protocol::Message {
            id: user_id,
            turn_id,
            role: shaman_protocol::MessageRole::User,
            status: shaman_protocol::MessageStatus::Completed,
            content: prompt_text.to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: bindings,
            pictures: Vec::new(),
            truncated: false,
            author: None,
        },
        shaman_protocol::Message {
            id: agent_id,
            turn_id,
            role: shaman_protocol::MessageRole::Agent,
            status: shaman_protocol::MessageStatus::Completed,
            content: agent_content.to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: agent_pictures,
            truncated: false,
            author: None,
        },
    ];
    snapshot.transcript = vec![
        shaman_protocol::TranscriptItem::Message {
            message_id: user_id,
        },
        shaman_protocol::TranscriptItem::Message {
            message_id: agent_id,
        },
    ];
    let reference = SessionReference::new(Origin::Local, session.id);
    fixtures::open(window, snapshot);
    (reference, user_id, agent_id)
}

fn pose_pictures_one_tile(window: &mut Window) {
    let prompt_att = seed_scene_png(window, 320, 200, [68, 128, 210]);
    let tile_pic = seed_scene_png(window, 480, 300, [56, 168, 124]);
    open_picture_scene(
        window,
        "Single picture tile",
        "Inspect [Image 1] and save the updated chart.",
        vec![("[Image 1]".to_owned(), prompt_att)],
        "Saved the updated chart to `exports/revenue.png`.",
        vec![shaman_protocol::MessagePicture::new(
            "exports/revenue.png",
            shaman_protocol::PictureNaming::CodeSpan,
            shaman_protocol::PictureOutcome::kept(tile_pic),
        )],
    );
}

fn pose_pictures_several_tiles(window: &mut Window) {
    let att_a = seed_scene_png(window, 240, 240, [92, 112, 212]);
    let att_b = seed_scene_png(window, 320, 180, [196, 124, 68]);
    let tile_1 = seed_scene_png(window, 360, 240, [64, 152, 132]);
    let tile_2 = seed_scene_png(window, 360, 240, [178, 86, 148]);
    let tile_3 = seed_scene_png(window, 360, 240, [92, 148, 204]);
    open_picture_scene(
        window,
        "Several picture tiles",
        "Compare [Image 1] and [Image 2].",
        vec![
            ("[Image 1]".to_owned(), att_a),
            ("[Image 2]".to_owned(), att_b),
        ],
        "Wrote [first chart](docs/first.png), `docs/second.png`, [third chart](docs/third.png), and a second link to [first again](./docs/first.png).",
        vec![
            shaman_protocol::MessagePicture::new(
                "docs/first.png",
                shaman_protocol::PictureNaming::Link,
                shaman_protocol::PictureOutcome::kept(tile_1.clone()),
            ),
            shaman_protocol::MessagePicture::new(
                "docs/second.png",
                shaman_protocol::PictureNaming::CodeSpan,
                shaman_protocol::PictureOutcome::kept(tile_2),
            ),
            shaman_protocol::MessagePicture::new(
                "docs/third.png",
                shaman_protocol::PictureNaming::Link,
                shaman_protocol::PictureOutcome::kept(tile_3),
            ),
            shaman_protocol::MessagePicture::new(
                "./docs/first.png",
                shaman_protocol::PictureNaming::Link,
                shaman_protocol::PictureOutcome::kept(tile_1),
            ),
        ],
    );
}

fn pose_pictures_inline_no_tile(window: &mut Window) {
    let inline = seed_scene_png(window, 420, 220, [74, 142, 198]);
    open_picture_scene(
        window,
        "Inline image without duplicate tile",
        "Draw the architecture diagram.",
        Vec::new(),
        "Here is the diagram:\n\n![Architecture diagram](docs/architecture.png)\n\nAlso linked at [docs/architecture.png](./docs/architecture.png).",
        vec![
            shaman_protocol::MessagePicture::new(
                "docs/architecture.png",
                shaman_protocol::PictureNaming::Image,
                shaman_protocol::PictureOutcome::kept(inline.clone()),
            ),
            shaman_protocol::MessagePicture::new(
                "./docs/architecture.png",
                shaman_protocol::PictureNaming::Link,
                shaman_protocol::PictureOutcome::kept(inline),
            ),
        ],
    );
}

fn pose_pictures_states(window: &mut Window) {
    let loading = shaman_protocol::AttachmentDescriptor {
        id: shaman_protocol::AttachmentId::new("scene-loading-pic"),
        kind: shaman_protocol::AttachmentKind::Image {
            width: 320,
            height: 120,
        },
        mime_type: "image/png".to_owned(),
        byte_length: 2048,
    };
    let failed = shaman_protocol::AttachmentDescriptor {
        id: shaman_protocol::AttachmentId::new("scene-failed-pic"),
        kind: shaman_protocol::AttachmentKind::Image {
            width: 320,
            height: 120,
        },
        mime_type: "image/png".to_owned(),
        byte_length: 2048,
    };
    window.pictures.seed_failed(failed.id.clone());
    let oversize = shaman_protocol::AttachmentDescriptor {
        id: shaman_protocol::AttachmentId::new("scene-tall-pic"),
        kind: shaman_protocol::AttachmentKind::Image {
            width: 400,
            height: 9_000,
        },
        mime_type: "image/png".to_owned(),
        byte_length: 4096,
    };
    open_picture_scene(
        window,
        "Picture frame states",
        "Show each picture state.",
        Vec::new(),
        "![Waiting](docs/loading.png)\n\n![Failed](docs/failed.png)\n\n![Missing](docs/missing.png)\n\n![Very tall](docs/tall.png)\n\n![Remote logo](https://example.com/logo.png)",
        vec![
            shaman_protocol::MessagePicture::new(
                "docs/loading.png",
                shaman_protocol::PictureNaming::Image,
                shaman_protocol::PictureOutcome::kept(loading),
            ),
            shaman_protocol::MessagePicture::new(
                "docs/failed.png",
                shaman_protocol::PictureNaming::Image,
                shaman_protocol::PictureOutcome::kept(failed),
            ),
            shaman_protocol::MessagePicture::new(
                "docs/missing.png",
                shaman_protocol::PictureNaming::Image,
                shaman_protocol::PictureOutcome::not_kept(shaman_protocol::PictureNotKept::NoFile),
            ),
            shaman_protocol::MessagePicture::new(
                "docs/tall.png",
                shaman_protocol::PictureNaming::Image,
                shaman_protocol::PictureOutcome::kept(oversize),
            ),
        ],
    );
}

fn pose_pictures_viewer(window: &mut Window) {
    let att = seed_scene_png(window, 400, 300, [88, 128, 212]);
    let chart = seed_scene_png(window, 640, 420, [52, 162, 134]);
    let tile = seed_scene_png(window, 360, 280, [186, 114, 72]);
    let (reference, _, agent_id) = open_picture_scene(
        window,
        "Picture viewer",
        "Compare with [Image 1].",
        vec![("[Image 1]".to_owned(), att)],
        "![Revenue chart](docs/chart.png)\n\nSee also `docs/detail.png`.",
        vec![
            shaman_protocol::MessagePicture::new(
                "docs/chart.png",
                shaman_protocol::PictureNaming::Image,
                shaman_protocol::PictureOutcome::kept(chart),
            ),
            shaman_protocol::MessagePicture::new(
                "docs/detail.png",
                shaman_protocol::PictureNaming::CodeSpan,
                shaman_protocol::PictureOutcome::kept(tile),
            ),
        ],
    );
    window.pictures.viewer = Some(crate::pictures::viewer::PictureViewer {
        session: reference,
        current: shaman_client_model::pictures::PictureSource::MessageImage {
            message_id: agent_id,
            occurrence: 0,
        },
    });
}

fn pose_pictures_tool_call(window: &mut Window) {
    attached(window, Platform::current());
    let _ = window.model.apply(fixtures::settings_event(|settings| {
        settings.transcript.groups = shaman_protocol::GroupPosture::Off;
    }));
    let session = fixtures::session();
    let now = window.session_clock.now();
    fixtures::listing(
        window,
        vec![fixtures::listed_at(&session, "Tool call pictures", now)],
    );
    let mut snapshot = fixtures::snapshot(&session, "Tool call pictures");
    let turn_id = shaman_protocol::TurnId::new();
    let user_id = shaman_protocol::MessageId::new();
    let tool_id = shaman_protocol::ActivityId::new();
    let agent_id = shaman_protocol::MessageId::new();

    let shot = seed_scene_png(window, 420, 220, [68, 148, 184]);
    let tall = shaman_protocol::AttachmentDescriptor {
        id: shaman_protocol::AttachmentId::new("scene-tool-tall"),
        kind: shaman_protocol::AttachmentKind::Image {
            width: 800,
            height: 12_000,
        },
        mime_type: "image/png".to_owned(),
        byte_length: 4096,
    };

    snapshot.turns = vec![shaman_protocol::Turn {
        id: turn_id,
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status: shaman_protocol::TurnStatus::Completed,
        started_at: Some(shaman_protocol::SessionTimestamp(
            now.0.saturating_sub(2_000),
        )),
        settled_at: Some(now),
        last_output_at: Some(now),
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    }];
    snapshot.messages = vec![
        shaman_protocol::Message {
            id: user_id,
            turn_id,
            role: shaman_protocol::MessageRole::User,
            status: shaman_protocol::MessageStatus::Completed,
            content: "Capture the dashboard.".to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
        },
        shaman_protocol::Message {
            id: agent_id,
            turn_id,
            role: shaman_protocol::MessageRole::Agent,
            status: shaman_protocol::MessageStatus::Completed,
            content: "Captured the current dashboard view.".to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
        },
    ];
    snapshot.activities = vec![shaman_protocol::Activity::ToolCall {
        id: tool_id,
        turn_id,
        status: shaman_protocol::ActivityStatus::Completed,
        name: "mcp__browser__screenshot".to_owned(),
        server: None,
        input: "full_page=true".to_owned(),
        input_truncated: false,
        output: "Captured viewport and full page.".to_owned(),
        output_truncated: false,
        omitted_parts: 6,
        pictures: vec![
            shaman_protocol::PictureOutcome::kept(shot),
            shaman_protocol::PictureOutcome::kept(tall),
            shaman_protocol::PictureOutcome::not_kept(shaman_protocol::PictureNotKept::TooMany),
            shaman_protocol::PictureOutcome::not_kept(shaman_protocol::PictureNotKept::TooMany),
            shaman_protocol::PictureOutcome::not_kept(shaman_protocol::PictureNotKept::TooMany),
        ],
        read: None,
        progress: None,
    }];
    snapshot.transcript = vec![
        shaman_protocol::TranscriptItem::Message {
            message_id: user_id,
        },
        shaman_protocol::TranscriptItem::Activity {
            activity_id: tool_id,
        },
        shaman_protocol::TranscriptItem::Message {
            message_id: agent_id,
        },
    ];
    fixtures::open(window, snapshot);
    window.toggle_turn(turn_id);
    window.open_further(tool_id);
}

/// Poses an open Claude Session with the Model Picker standing over it, optionally in narrow single-column mode or
/// carrying an unknown Approval Posture.
fn pose_model_picker_session(window: &mut Window, narrow: bool, unknown_posture: bool) {
    use shaman_protocol::{
        ApprovalPosture, ApprovalPostureApplication, ClaudePermissionMode, ModelId, ProviderId,
        SessionApprovalPosture,
    };

    attached(window, Platform::current());
    let catalog = fixtures::sample_model_catalog();
    let sonnet = catalog
        .model(
            &ProviderId::new("claude"),
            &ModelId::new("claude-sonnet-4-6"),
        )
        .expect("fixture sonnet")
        .default_agent_selection();
    window
        .model
        .model_picker_mut()
        .adopt_catalog(Origin::Local, catalog);
    let open = listed(window);
    let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
    snapshot.session.agent_selection = Some(sonnet);
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: if unknown_posture {
                ClaudePermissionMode::Unknown
            } else {
                ClaudePermissionMode::Default
            },
        },
        pinned: unknown_posture,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    });
    fixtures::settled_conversation(&mut snapshot, 1);
    fixtures::open(window, snapshot);
    window.narrow_picker_preview = narrow;
    window.open_model_picker();
}

/// Sample fresh Skill Catalog for composer completion and pill scenes.
fn sample_skill_catalog(
    request: &shaman_protocol::SkillCatalogRequest,
) -> shaman_protocol::SkillCatalog {
    let skill =
        |name: &str, description: &str, scope: Option<&str>| shaman_protocol::SkillDescriptor {
            id: shaman_protocol::SkillId::new(format!("skill:{name}")),
            name: name.to_owned(),
            description: description.to_owned(),
            scope: scope.map(str::to_owned),
        };
    shaman_protocol::SkillCatalog {
        provider: request.provider.clone(),
        execution_directory: request.execution_directory.clone(),
        skills: vec![
            skill(
                "review",
                "Inspect the diff for bugs and regressions",
                Some("repo"),
            ),
            skill("release", "Prepare changelog and release tags", None),
            skill("lint", "Run formatting and clippy checks", None),
            skill("security", "Audit auth and input boundaries", Some("user")),
        ],
        capabilities: shaman_protocol::SkillCatalogCapabilities {
            max_distinct_invocations: None,
            supported_deliveries: Vec::new(),
        },
        status: shaman_protocol::SkillCatalogStatus::Fresh { warning: None },
    }
}

/// Opens the Move Picker over the open Session with main + linked Worktrees, `"Another workspace…"`, and `"Browse…"`.
fn pose_move_picker(window: &mut Window) {
    let session = window
        .model
        .open()
        .reference()
        .expect("open session")
        .clone();
    let root = fixtures::workspace();
    let linked_root = root.parent().unwrap_or(&root).join("work-feature");
    let mut resolved = fixtures::in_a_repository(&root, &root, "main");
    if let Some(repo) = resolved.workspace.repository.as_deref_mut() {
        repo.capabilities.create_checkout = shaman_protocol::SourceControlCapability::Available;
    }
    let linked_assoc = fixtures::worktree(linked_root, CheckoutKind::Linked);
    resolved.checkouts.push(shaman_protocol::CheckoutSummary {
        association: linked_assoc,
        revision: Some(shaman_protocol::CheckoutRevision::Branch {
            name: "feature/move".to_owned(),
            commit: Some("abcdef0123456789".to_owned()),
        }),
        availability: shaman_protocol::SourceControlAvailability::Available,
    });
    window.open_move_picker(session);
    window
        .model
        .worktree_picker_mut()
        .take_move_reading(Ok(resolved));
}

/// Opens an idle Session with a waiting Move: Working Indicator says `"Waiting to move"`, composer line names the
/// destination, composer button is Stop, and the Transcript holds the active Move row.
fn pose_move_waiting(window: &mut Window) {
    attached(window, Platform::current());
    let open = listed(window);
    let root = fixtures::workspace();
    let dest = root.parent().unwrap_or(&root).join("work-feature");
    let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
    fixtures::settled_conversation(&mut snapshot, 1);
    let move_id = shaman_protocol::ActivityId::new();
    snapshot.activities.push(shaman_protocol::Activity::Move {
        id: move_id,
        status: shaman_protocol::ActivityStatus::Active,
        from: shaman_protocol::MoveLocation {
            execution_directory: shaman_protocol::ExecutionDirectory { path: root },
            branch: Some("main".to_owned()),
        },
        to: shaman_protocol::MoveLocation {
            execution_directory: shaman_protocol::ExecutionDirectory { path: dest.clone() },
            branch: Some("feature/move".to_owned()),
        },
        to_checkout: None,
        error: None,
        new_worktree: false,
        settled_at: None,
    });
    snapshot
        .transcript
        .push(shaman_protocol::TranscriptItem::Activity {
            activity_id: move_id,
        });
    snapshot.session.pending_move = Some(shaman_protocol::PendingMove {
        activity_id: move_id,
        destination: shaman_protocol::ExecutionDirectory { path: dest },
        checkout: None,
    });
    let summary = match fixtures::listed_at(
        &snapshot.session,
        &snapshot.title,
        shaman_protocol::SessionTimestamp(10_000),
    ) {
        shaman_protocol::SessionListItem::Readable(summary) => *summary,
        shaman_protocol::SessionListItem::Unreadable(_) => unreachable!(),
    };
    let reference = shaman_protocol::SessionReference::new(Origin::Local, open.id);
    fixtures::open(window, snapshot);
    let _ = window.apply(ClientEvent::SessionMoved {
        session: reference,
        outcome: Box::new(shaman_protocol::MoveOutcome::Pending {
            session: summary,
            not_run: Vec::new(),
        }),
    });
}

/// Opens a Session after a Move applied: Transcript holds the completed Move row and the band shows the new Workspace
/// and Checkout State.
fn pose_move_applied(window: &mut Window) {
    attached(window, Platform::current());
    let open = listed(window);
    let root = fixtures::workspace();
    let dest = root.parent().unwrap_or(&root).join("work-feature");
    let checkout = fixtures::worktree(dest.clone(), CheckoutKind::Linked);
    let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
    fixtures::settled_conversation(&mut snapshot, 1);
    let move_id = shaman_protocol::ActivityId::new();
    snapshot.activities.push(shaman_protocol::Activity::Move {
        id: move_id,
        status: shaman_protocol::ActivityStatus::Completed,
        from: shaman_protocol::MoveLocation {
            execution_directory: shaman_protocol::ExecutionDirectory { path: root },
            branch: Some("main".to_owned()),
        },
        to: shaman_protocol::MoveLocation {
            execution_directory: shaman_protocol::ExecutionDirectory { path: dest.clone() },
            branch: Some("feature/move".to_owned()),
        },
        to_checkout: Some(checkout.id.clone()),
        error: None,
        new_worktree: false,
        settled_at: Some(1),
    });
    snapshot
        .transcript
        .push(shaman_protocol::TranscriptItem::Activity {
            activity_id: move_id,
        });
    snapshot.session.workspace = shaman_protocol::Workspace::directory(dest.clone());
    snapshot.session.execution_directory = shaman_protocol::ExecutionDirectory { path: dest };
    snapshot.session.checkout = Some(checkout.clone());
    fixtures::reads_branch(window, &Origin::Local, &checkout, "feature/move");
    fixtures::open(window, snapshot);
}

/// Opens the Context Breakdown dialog showing total fill, sources with tokens & window share, top 5 items + `"2 more"`,
/// then Reserved and Free.
fn pose_context_breakdown(window: &mut Window) {
    let session = window
        .model
        .open()
        .reference()
        .expect("open session")
        .clone();
    let request_id = uuid::Uuid::from_u128(1);
    window.dialogs.context.open(
        Some(session),
        request_id,
        Some(shaman_protocol::ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        }),
        Some("Claude".to_owned()),
    );
    window.land_context_breakdown(
        request_id,
        Ok(shaman_protocol::ContextBreakdown {
            fill: shaman_protocol::ContextFill {
                occupied_tokens: 54_200,
                capacity_tokens: Some(200_000),
            },
            parts: vec![
                shaman_protocol::ContextPart {
                    source: shaman_protocol::ContextSource::SystemPrompt,
                    tokens: 3_400,
                    items: Vec::new(),
                },
                shaman_protocol::ContextPart {
                    source: shaman_protocol::ContextSource::Instructions,
                    tokens: 14_800,
                    items: vec![
                        shaman_protocol::ContextItem {
                            label: "AGENTS.md".to_owned(),
                            tokens: 4_800,
                        },
                        shaman_protocol::ContextItem {
                            label: "CONTEXT.md".to_owned(),
                            tokens: 3_600,
                        },
                        shaman_protocol::ContextItem {
                            label: "crates/shaman-desktop/AGENTS.md".to_owned(),
                            tokens: 2_400,
                        },
                        shaman_protocol::ContextItem {
                            label: "docs/adr/0084-shared-model.md".to_owned(),
                            tokens: 1_500,
                        },
                        shaman_protocol::ContextItem {
                            label: "docs/adr/0083-desktop-app.md".to_owned(),
                            tokens: 1_100,
                        },
                        shaman_protocol::ContextItem {
                            label: "docs/agents/domain.md".to_owned(),
                            tokens: 800,
                        },
                        shaman_protocol::ContextItem {
                            label: "docs/agents/issue-tracker.md".to_owned(),
                            tokens: 600,
                        },
                    ],
                },
                shaman_protocol::ContextPart {
                    source: shaman_protocol::ContextSource::McpTools,
                    tokens: 6_000,
                    items: vec![
                        shaman_protocol::ContextItem {
                            label: "shaman/sessions".to_owned(),
                            tokens: 3_600,
                        },
                        shaman_protocol::ContextItem {
                            label: "github/issues".to_owned(),
                            tokens: 2_400,
                        },
                    ],
                },
                shaman_protocol::ContextPart {
                    source: shaman_protocol::ContextSource::Messages,
                    tokens: 30_000,
                    items: Vec::new(),
                },
            ],
            reserved_tokens: Some(33_000),
            recorded: false,
        }),
    );
}

/// Opens the Context Breakdown dialog where the Provider cannot say what fills its context, beside the Session's
/// Context Fill.
fn pose_context_unsupported(window: &mut Window) {
    let session = window
        .model
        .open()
        .reference()
        .expect("open session")
        .clone();
    let request_id = uuid::Uuid::from_u128(2);
    window.dialogs.context.open(
        Some(session),
        request_id,
        Some(shaman_protocol::ContextFill {
            occupied_tokens: 42_500,
            capacity_tokens: Some(128_000),
        }),
        Some("Codex".to_owned()),
    );
    window.land_context_breakdown(
        request_id,
        Err(shaman_client_model::context::ContextBreakdownRefusal::Unsupported),
    );
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AsideContextPose {
    Collapsed,
    Open,
    HighCold,
    AsideShut,
}

/// Poses an open Session with Context Fill, own/tree Cost, Subagents, and Changed Files for the
/// Aside Context & Cost section scenes.
fn pose_aside_context(window: &mut Window, pose: AsideContextPose) {
    let open_details = pose == AsideContextPose::Open;
    let high_cold = pose == AsideContextPose::HighCold;
    let shut_aside = pose == AsideContextPose::AsideShut;
    attached(window, Platform::current());
    let mut open = listed(window);
    let association = fixtures::worktree(fixtures::workspace(), CheckoutKind::Main);
    open.checkout = Some(association.clone());
    fixtures::reads_branch(window, &Origin::Local, &association, "desktop-context-cost");
    let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
    snapshot.icon = Some(ICON.to_owned());
    fixtures::settled_conversation(&mut snapshot, 1);
    let _ = fixtures::worked(&mut snapshot);

    let fill = if high_cold {
        shaman_protocol::ContextFill {
            occupied_tokens: 176_000,
            capacity_tokens: Some(200_000),
        }
    } else {
        shaman_protocol::ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        }
    };
    snapshot.session.context_fill = Some(fill);
    snapshot.total_cost = Some(shaman_protocol::CostTotal {
        cost: shaman_protocol::Cost::from_usd(if high_cold { 12.64 } else { 1.42 }).unwrap(),
        is_partial: false,
    });
    snapshot.own_cost = Some(shaman_protocol::CostTotal {
        cost: shaman_protocol::Cost::from_usd(if high_cold { 4.18 } else { 0.48 }).unwrap(),
        is_partial: false,
    });
    if high_cold {
        let now = window.session_clock.now();
        snapshot.session.prompt_cache = Some(shaman_protocol::PromptCache {
            lapses_at: shaman_protocol::SessionTimestamp(now.0.saturating_sub(15_000)),
            written_in: None,
            written_by: shaman_protocol::ModelId::new("claude-opus-4-6"),
            lifetime_ms: Some(300_000),
            write_price: shaman_protocol::CacheWritePrice::Default,
            prompt_limit_tokens: None,
            lapse_penalty: Some(shaman_protocol::LapsePenalty::from_nano_usd(380_000_000)),
            compaction_due_at: None,
        });
    }
    let latest_turn = snapshot.turns.last().map(|turn| turn.id);
    fixtures::open(window, snapshot);

    let open_ref = SessionReference::new(Origin::Local, open.id);
    let scout = fixtures::subagent_session(open.id, "claude", Some("claude-sonnet-4-6"));
    let verifier = fixtures::subagent_session(open.id, "claude", Some("claude-haiku-4-5"));
    let tree = shaman_protocol::SubagentTreeSnapshot {
        revision: shaman_protocol::SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &open,
            TITLES[0],
            Some("claude"),
            Some(shaman_protocol::ActivityStatus::Completed),
        ),
        subagents: vec![
            fixtures::tree_entry(
                scout.id,
                open.id,
                0,
                "Scout",
                "Inspect TUI footer metrics",
                shaman_protocol::ActivityStatus::Completed,
                Some("claude-sonnet-4-6"),
            ),
            fixtures::tree_entry(
                verifier.id,
                open.id,
                1,
                "Verifier",
                "Check cost formatting rules",
                shaman_protocol::ActivityStatus::Completed,
                Some("claude-haiku-4-5"),
            ),
        ],
    };
    fixtures::subagent_tree(window, open_ref.clone(), tree);

    if matches!(pose, AsideContextPose::Collapsed | AsideContextPose::Open) {
        window.aside_state.context.pose_breakdown(
            open_ref,
            Some(fill),
            latest_turn,
            shaman_protocol::ContextBreakdown {
                fill,
                parts: vec![
                    shaman_protocol::ContextPart {
                        source: shaman_protocol::ContextSource::SystemPrompt,
                        tokens: 3_400,
                        items: Vec::new(),
                    },
                    shaman_protocol::ContextPart {
                        source: shaman_protocol::ContextSource::Instructions,
                        tokens: 14_800,
                        items: vec![
                            shaman_protocol::ContextItem {
                                label: "AGENTS.md".to_owned(),
                                tokens: 4_800,
                            },
                            shaman_protocol::ContextItem {
                                label: "CONTEXT.md".to_owned(),
                                tokens: 3_600,
                            },
                            shaman_protocol::ContextItem {
                                label: "crates/shaman-desktop/AGENTS.md".to_owned(),
                                tokens: 2_400,
                            },
                            shaman_protocol::ContextItem {
                                label: "docs/adr/0084-shared-model.md".to_owned(),
                                tokens: 1_500,
                            },
                            shaman_protocol::ContextItem {
                                label: "docs/adr/0083-desktop-app.md".to_owned(),
                                tokens: 1_100,
                            },
                            shaman_protocol::ContextItem {
                                label: "docs/agents/domain.md".to_owned(),
                                tokens: 800,
                            },
                            shaman_protocol::ContextItem {
                                label: "docs/agents/issue-tracker.md".to_owned(),
                                tokens: 600,
                            },
                        ],
                    },
                    shaman_protocol::ContextPart {
                        source: shaman_protocol::ContextSource::McpTools,
                        tokens: 6_000,
                        items: vec![
                            shaman_protocol::ContextItem {
                                label: "shaman/sessions".to_owned(),
                                tokens: 3_600,
                            },
                            shaman_protocol::ContextItem {
                                label: "github/issues".to_owned(),
                                tokens: 2_400,
                            },
                        ],
                    },
                    shaman_protocol::ContextPart {
                        source: shaman_protocol::ContextSource::Messages,
                        tokens: 30_000,
                        items: Vec::new(),
                    },
                ],
                reserved_tokens: Some(33_000),
                recorded: false,
            },
            open_details,
            open_details.then_some(shaman_protocol::ContextSource::Instructions),
        );
    }

    if shut_aside {
        window.panes.aside.set_open(false);
    }
}

/// The scene named `name`.
#[cfg(test)]
pub(crate) fn scene(name: &str) -> fn(&mut Window) {
    SCENES
        .iter()
        .find(|(scene, _)| *scene == name)
        .map(|(_, set)| *set)
        .unwrap_or_else(|| panic!("no scene named {name:?}"))
}

/// A settled transcript with an inline interactive visual card seeded ready for live hosting.
fn pose_visual_interactive(w: &mut Window) {
    attached(w, Platform::current());
    let open = listed(w);
    let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
    let turn = fixtures::turn(shaman_protocol::TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let placed_id =
        shaman_protocol::VisualId::parse("vis_0123456789abcdef0123456789abcdef").unwrap();
    fixtures::say(
        &mut snapshot,
        turn_id,
        shaman_protocol::MessageRole::User,
        shaman_protocol::MessageStatus::Completed,
        "Build an interactive latency explorer",
    );
    let output = format!(
        concat!(
            "{{\"visual_id\":\"{id}\",\"title\":\"Build latency explorer\",",
            "\"description\":\"Interactive chart comparing p50 and p95 build times across targets.\",",
            "\"markdown_reference\":\"[Build latency explorer](shaman-visual://{id})\",",
            "\"measurements\":{{\"viewport_width\":760,\"content_width\":760,",
            "\"content_height\":360,\"captured_height\":360}},",
            "\"document_bytes\":4096,\"still_bytes\":24576}}"
        ),
        id = placed_id,
    );
    let activity = shaman_protocol::Activity::ToolCall {
        id: shaman_protocol::ActivityId::new(),
        turn_id,
        status: shaman_protocol::ActivityStatus::Completed,
        name: shaman_protocol::PUBLISH_VISUAL_TOOL.to_owned(),
        server: Some(shaman_protocol::BROKER_SERVER_NAME.to_owned()),
        input: r#"{"title":"Build latency explorer"}"#.to_owned(),
        input_truncated: false,
        output,
        output_truncated: false,
        omitted_parts: 0,
        read: None,
        pictures: Vec::new(),
        progress: None,
    };
    fixtures::act(&mut snapshot, activity);
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        shaman_protocol::MessageRole::Agent,
        shaman_protocol::MessageStatus::Completed,
        &format!(
            "Explore each target's warm and cold build timings below:\n\n{}\n\nClick any bar to inspect individual build phases.",
            placed_id.markdown_reference("Build latency explorer")
        ),
    );
    let session_ref = shaman_protocol::SessionReference::new(Default::default(), open.id);
    fixtures::open(w, snapshot);
    w.visuals.seed_ready(
        session_ref.clone(),
        placed_id.clone(),
        crate::pictures::assets::solid_png(760, 360, [0x24, 0x5c, 0x99]),
    );
    let msg_unit = shaman_client_model::transcript::UnitKey::Message(msg_id).to_string();
    let card_key = crate::visuals::inline_card_key(&msg_unit, 0);
    w.visuals.seed_live_scene(card_key, session_ref, placed_id);
}

fn pose_visual_viewer_live(w: &mut Window) {
    attached(w, Platform::current());
    let open = listed(w);
    let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
    let turn = fixtures::turn(shaman_protocol::TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let placed_id =
        shaman_protocol::VisualId::parse("vis_0123456789abcdef0123456789abcdef").unwrap();
    let published = shaman_protocol::PublishVisualResult {
        visual_id: placed_id.clone(),
        title: "Build latency explorer".to_owned(),
        description: "Interactive chart comparing p50 and p95 build times across targets."
            .to_owned(),
        markdown_reference: placed_id.markdown_reference("Build latency explorer"),
        measurements: shaman_protocol::VisualMeasurements {
            viewport_width: 760,
            content_width: 760,
            content_height: 360,
            captured_height: 360,
            truncated: false,
            horizontal_overflow: false,
        },
        document_bytes: 4096,
        still_bytes: 24576,
        assets: Vec::new(),
    };
    let output = format!(
        concat!(
            "{{\"visual_id\":\"{id}\",\"title\":\"Build latency explorer\",",
            "\"description\":\"Interactive chart comparing p50 and p95 build times across targets.\",",
            "\"markdown_reference\":\"[Build latency explorer](shaman-visual://{id})\",",
            "\"measurements\":{{\"viewport_width\":760,\"content_width\":760,",
            "\"content_height\":360,\"captured_height\":360}},",
            "\"document_bytes\":4096,\"still_bytes\":24576}}"
        ),
        id = placed_id,
    );
    let activity = shaman_protocol::Activity::ToolCall {
        id: shaman_protocol::ActivityId::new(),
        turn_id,
        status: shaman_protocol::ActivityStatus::Completed,
        name: shaman_protocol::PUBLISH_VISUAL_TOOL.to_owned(),
        server: Some(shaman_protocol::BROKER_SERVER_NAME.to_owned()),
        input: r#"{"title":"Build latency explorer"}"#.to_owned(),
        input_truncated: false,
        output,
        output_truncated: false,
        omitted_parts: 0,
        read: None,
        pictures: Vec::new(),
        progress: None,
    };
    fixtures::act(&mut snapshot, activity);
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        shaman_protocol::MessageRole::Agent,
        shaman_protocol::MessageStatus::Completed,
        &format!(
            "Explore each target's warm and cold build timings below:\n\n{}",
            placed_id.markdown_reference("Build latency explorer")
        ),
    );
    let session_ref = shaman_protocol::SessionReference::new(Default::default(), open.id);
    fixtures::open(w, snapshot);
    w.visuals.seed_ready(
        session_ref.clone(),
        placed_id.clone(),
        crate::pictures::assets::solid_png(760, 360, [0x24, 0x5c, 0x99]),
    );
    let msg_unit = shaman_client_model::transcript::UnitKey::Message(msg_id).to_string();
    let card_key = crate::visuals::inline_card_key(&msg_unit, 0);
    w.visuals
        .seed_live_scene(card_key.clone(), session_ref.clone(), placed_id);
    w.visuals.viewer = Some(crate::visuals::VisualViewer {
        session: session_ref,
        display_title: published.title.clone(),
        instance_key: card_key,
        visual: published,
        show_source: false,
        status: None,
        status_offer_html: false,
        returns_to: Some(crate::visuals::inline_expand_key(&msg_unit, 0)),
    });
}

/// The settings view open on `General` over a working Session with two pinned rows (dot, "Reset", and rail pinned
/// count shown), optionally constrained to `preview_width` to picture medium or narrow responsive bands.
fn pose_settings_view(w: &mut Window, preview_width: Option<f32>) {
    working(w, Platform::current());
    let _ = w.model.apply(fixtures::settings_snapshot_event(|snapshot| {
        snapshot.settings.sidebar.row_density = SidebarRowDensity::Balanced;
        snapshot.settings.composer.collapse_pastes = false;
        snapshot.pinned.insert(
            "sidebar.rowDensity".to_owned(),
            std::path::PathBuf::from("~/.config/shaman/config.toml"),
        );
        snapshot.pinned.insert(
            "composer.collapsePastes".to_owned(),
            std::path::PathBuf::from("~/.config/shaman/config.toml"),
        );
    }));
    w.settings.preview_width = preview_width;
    w.settings.pose_open();
}

/// The settings view open on `Source control` with pinned `workspace.roots` entries and `worktree.autoReclaim` set.
fn pose_settings_source_control(w: &mut Window) {
    working(w, Platform::current());
    let _ = w.model.apply(fixtures::settings_snapshot_event(|snapshot| {
        snapshot.settings.worktree.auto_reclaim = shaman_protocol::AutoReclaim::AfterDays(14);
        snapshot.settings.workspace.roots = vec!["~/Projects".to_owned(), "~/Work".to_owned()];
        snapshot.pinned.insert(
            shaman_protocol::settings::keys::WORKSPACE_ROOTS.to_owned(),
            std::path::PathBuf::from("~/.config/shaman/shaman.jsonc"),
        );
    }));
    w.settings.pose_open();
    w.settings.group = shaman_protocol::settings::SettingGroup::SourceControl;
    let rows = crate::settings::group_rows(
        shaman_protocol::settings::SCHEMA,
        shaman_protocol::settings::SettingGroup::SourceControl,
    );
    if let Some(roots_idx) = rows
        .iter()
        .position(|d| d.key == shaman_protocol::settings::keys::WORKSPACE_ROOTS)
    {
        w.settings.set_selected_row(
            shaman_protocol::settings::SettingGroup::SourceControl,
            roots_idx,
        );
    }
}

/// The settings view open on `General` with a whole-file Config Document error banner, both per-key inline diagnostic
/// tones (`Warning` on `updates.mode`, `AtNextStart` on `sidebar.initialVisibility`, plus an `AtNextStart` diagnostic
/// on `appearance.mode` for a second rail dot), and an expanded `i` metadata disclosure on `sidebar.initialVisibility`
/// positioned so every line (key, `Copy`, `"Pinned in …"`, default, Applies, Sidekicks) fits unclipped in the frame.
fn pose_settings_diagnostics(w: &mut Window) {
    working(w, Platform::current());
    let home = fixtures::workspace()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(fixtures::workspace);
    let paths = shaman_protocol::WorkspacePaths {
        home: Some(home.to_string_lossy().into_owned()),
        ..shaman_protocol::WorkspacePaths::default()
    };
    let health = shaman_protocol::Health::new(
        shaman_protocol::ServerIdentity {
            instance_id: shaman_protocol::SessionId::new().as_uuid(),
            pid: 1,
            protocol_version: shaman_protocol::PROTOCOL_VERSION,
            build_identity: "shaman-build-v1:test".to_owned(),
        },
        shaman_protocol::LifecycleState::Ready,
    )
    .with_onboarded(true)
    .with_workspace_paths(paths);
    let _ = w.model.apply(ClientEvent::Lifecycle {
        event: Box::new(shaman_client_model::events::ManagedEvent::Connected(health)),
        moment: std::time::Instant::now(),
    });
    let config_file = home.join(".config").join("shaman").join("shaman.jsonc");
    let _ = w.model.apply(fixtures::settings_snapshot_event(|snapshot| {
        snapshot.settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
        snapshot.pinned.insert(
            shaman_protocol::settings::keys::SIDEBAR_INITIAL_VISIBILITY.to_owned(),
            config_file.clone(),
        );
        snapshot
            .diagnostics
            .push(shaman_protocol::SettingsDiagnostic {
                severity: shaman_protocol::SettingsDiagnosticSeverity::Error,
                file: config_file.clone(),
                key: None,
                message: "ignored because it is not valid JSONC: unexpected token at line 14"
                    .to_owned(),
            });
        snapshot
            .diagnostics
            .push(shaman_protocol::SettingsDiagnostic {
                severity: shaman_protocol::SettingsDiagnosticSeverity::Warning,
                file: config_file.clone(),
                key: Some(shaman_protocol::settings::keys::UPDATES_MODE.to_owned()),
                message:
                    "ignored because its value is not one of \"auto\", \"check_only\", or \"off\""
                        .to_owned(),
            });
        snapshot
            .diagnostics
            .push(shaman_protocol::SettingsDiagnostic {
                severity: shaman_protocol::SettingsDiagnosticSeverity::AtNextStart,
                file: config_file.clone(),
                key: Some(shaman_protocol::settings::keys::SIDEBAR_INITIAL_VISIBILITY.to_owned()),
                message: "changed outside Shaman; takes effect at the next start".to_owned(),
            });
        snapshot
            .diagnostics
            .push(shaman_protocol::SettingsDiagnostic {
                severity: shaman_protocol::SettingsDiagnosticSeverity::AtNextStart,
                file: config_file,
                key: Some(shaman_protocol::settings::keys::APPEARANCE_MODE.to_owned()),
                message: "changed outside Shaman; takes effect at the next start".to_owned(),
            });
    }));
    w.settings.pose_open();
    w.settings
        .expand_info(shaman_protocol::settings::keys::SIDEBAR_INITIAL_VISIBILITY);
}

/// The same saved pins viewed from either group.
fn pose_broker_and_remote_settings(w: &mut Window, group: shaman_protocol::settings::SettingGroup) {
    working(w, Platform::current());
    let config_file = std::path::PathBuf::from("~/.config/shaman/shaman.jsonc");
    let _ = w.model.apply(fixtures::settings_snapshot_event(|snapshot| {
        snapshot.settings.server.description = "Desk".into();
        snapshot.settings.broker.max_depth = 6;
        snapshot.settings.serving.port = 8443;
        snapshot.settings.serving.bind_address =
            std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 5));
        snapshot.settings.serving.relays = vec!["https://relay.shaman.test".to_owned()];
        for key in [
            shaman_protocol::settings::keys::BROKER_MAX_DEPTH,
            shaman_protocol::settings::keys::SERVING_PORT,
            shaman_protocol::settings::keys::SERVING_BIND_ADDRESS,
            shaman_protocol::settings::keys::SERVING_RELAYS,
        ] {
            snapshot.pinned.insert(key.to_owned(), config_file.clone());
        }
    }));
    w.settings.pose_open();
    w.settings.group = group;
    w.settings.preview_scroll_bottom = true;
}

/// The settings view open on `Experimental` showing `compaction.scheduled.minimumPenalty` with its live `$X.YY`
/// preview beside the inline monospace cents input.
fn pose_settings_experimental(w: &mut Window) {
    working(w, Platform::current());
    let _ = w.model.apply(fixtures::settings_snapshot_event(|snapshot| {
        snapshot.settings.compaction.scheduled.enabled = true;
        snapshot.settings.compaction.scheduled.minimum_penalty =
            shaman_protocol::PenaltyThreshold::from_cents(250).expect("250 cents is valid");
        snapshot.pinned.insert(
            shaman_protocol::settings::keys::COMPACTION_SCHEDULED_ENABLED.to_owned(),
            std::path::PathBuf::from("~/.config/shaman/shaman.jsonc"),
        );
        snapshot.pinned.insert(
            shaman_protocol::settings::keys::COMPACTION_SCHEDULED_MINIMUM_PENALTY.to_owned(),
            std::path::PathBuf::from("~/.config/shaman/shaman.jsonc"),
        );
    }));
    w.settings.pose_open();
    w.settings.group = shaman_protocol::settings::SettingGroup::Experimental;
}

/// The settings view open on its Providers tab over a working Session, as though the fixtures' inventory had been
/// read under their Settings, `selected` chosen.
fn pose_providers(w: &mut Window, selected: &str) {
    working(w, Platform::current());
    let _ = w.model.apply(fixtures::settings_snapshot_event(
        fixtures::provider_settings_snapshot,
    ));
    w.settings
        .pose_providers(fixtures::provider_inventory(), Some(selected));
}

/// The settings view open on its Integrations tab, reading [`fixtures::forge::read`] with `selected` chosen and `token`
/// typed for where its token's subview stands.
fn pose_integrations(w: &mut Window, selected: &str, token: &str) {
    working(w, Platform::current());
    w.settings.pose_open();
    w.settings.group = shaman_protocol::settings::SettingGroup::Integrations;
    w.settings.integrations.pose(token);
    fixtures::forge::read(w.model.integrations_mut(), selected);
}

/// The settings view open on its Providers tab with active Config Document diagnostics: Warning on Codex enablement,
/// AtNextStart on Codex approval policy, and AtNextStart on OpenCode permissions, lighting up left-list diagnostic
/// dots, rail badges, subdued enablement key, enablement Reset, and inline diagnostic strips.
fn pose_providers_diagnostics(w: &mut Window) {
    working(w, Platform::current());
    let home = fixtures::workspace()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(fixtures::workspace);
    let paths = shaman_protocol::WorkspacePaths {
        home: Some(home.to_string_lossy().into_owned()),
        ..shaman_protocol::WorkspacePaths::default()
    };
    let health = shaman_protocol::Health::new(
        shaman_protocol::ServerIdentity {
            instance_id: shaman_protocol::SessionId::new().as_uuid(),
            pid: 1,
            protocol_version: shaman_protocol::PROTOCOL_VERSION,
            build_identity: "shaman-build-v1:test".to_owned(),
        },
        shaman_protocol::LifecycleState::Ready,
    )
    .with_onboarded(true)
    .with_workspace_paths(paths);
    let _ = w.model.apply(ClientEvent::Lifecycle {
        event: Box::new(shaman_client_model::events::ManagedEvent::Connected(health)),
        moment: std::time::Instant::now(),
    });
    let config_file = home.join(".config").join("shaman").join("shaman.jsonc");
    let _ = w.model.apply(fixtures::settings_snapshot_event(|snapshot| {
        fixtures::provider_settings_snapshot(snapshot);
        for file in snapshot.pinned.values_mut() {
            *file = config_file.clone();
        }
        snapshot
            .diagnostics
            .push(shaman_protocol::SettingsDiagnostic {
                severity: shaman_protocol::SettingsDiagnosticSeverity::Warning,
                file: config_file.clone(),
                key: Some(shaman_protocol::settings::keys::PROVIDER_CODEX_ENABLED.to_owned()),
                message: "ignored because its value is not a boolean".to_owned(),
            });
        snapshot
            .diagnostics
            .push(shaman_protocol::SettingsDiagnostic {
                severity: shaman_protocol::SettingsDiagnosticSeverity::AtNextStart,
                file: config_file.clone(),
                key: Some(
                    shaman_protocol::settings::keys::PROVIDER_CODEX_APPROVAL_POLICY.to_owned(),
                ),
                message: "changed outside Shaman; takes effect at the next start".to_owned(),
            });
        snapshot
            .diagnostics
            .push(shaman_protocol::SettingsDiagnostic {
                severity: shaman_protocol::SettingsDiagnosticSeverity::AtNextStart,
                file: config_file,
                key: Some("provider.opencode.permissions".to_owned()),
                message: "changed outside Shaman; takes effect at the next start".to_owned(),
            });
    }));
    w.settings
        .pose_providers(fixtures::provider_inventory(), Some("codex"));
}

/// The settings view open on its Providers tab before initial inventory arrives (`inventory: None`), showing enabled
/// Native fallback rows (`Checking availability…`) beside the quiet inline `"Reading providers…"` indicator.
fn pose_providers_loading(w: &mut Window) {
    working(w, Platform::current());
    let _ = w.model.apply(fixtures::settings_snapshot_event(
        fixtures::provider_settings_snapshot,
    ));
    w.settings.pose_providers_loading(Some("codex"));
}

/// The ACP Registry browser open over the Providers tab, reading [`fixtures::registry_catalog`] with `selected` chosen.
fn pose_registry(w: &mut Window, stale: bool, selected: Option<&str>) {
    pose_providers(w, "opencode");
    w.settings.providers.subview = crate::settings::providers::ProvidersSubview::Registry;
    w.settings
        .providers
        .registry
        .pose(fixtures::registry_catalog(stale), selected);
}

/// The manual form open over the Providers tab: a new definition, or the one of `editing` in the fixtures.
fn pose_manual_form(w: &mut Window, editing: Option<&str>) {
    pose_providers(w, editing.unwrap_or("goose"));
    let editing = editing.map(shaman_protocol::ProviderId::new);
    w.settings.providers.pose_manual_form(editing);
}

/// The removal confirmation open on `provider`, refused with `failure` where one is given.
fn pose_removal(w: &mut Window, provider: &str, failure: Option<crate::run::own::ProviderFailure>) {
    let entry = fixtures::provider_inventory()
        .providers
        .into_iter()
        .find(|entry| entry.id.as_str() == provider)
        .expect("the fixtures list the provider");
    let removal = shaman_client_model::provider_management::removal(&entry)
        .expect("the provider can be removed");
    w.settings.providers.removal = Some(crate::settings::providers::RemovalDialog {
        provider: entry.id,
        name: entry.display_name,
        removal,
        removing: None,
        failure,
    });
}

/// Poses the desktop onboarding flow on `step`, optionally with the ACP Registry browser open.
fn pose_onboarding(w: &mut Window, step: crate::onboarding::OnboardingStep, open_registry: bool) {
    attached(w, Platform::current());
    listed(w);
    fixtures::landing_in_repository(w);
    let _ = w.model.apply(fixtures::settings_event(|settings| {
        settings.provider.claude.enabled = true;
        settings.provider.codex.enabled = true;
        settings.workspace.roots = vec!["~/Projects".to_owned(), "~/Work".to_owned()];
    }));
    w.settings
        .providers
        .pose(fixtures::provider_inventory(), None);
    w.model
        .model_picker_mut()
        .adopt_catalog(Origin::Local, fixtures::sample_model_catalog());
    let current = w.model.settings().clone();
    w.onboarding
        .open_fresh(crate::onboarding::OnboardingOpening::Offered, &current);
    w.onboarding.step = step;
    if open_registry {
        w.settings.providers.subview = crate::settings::providers::ProvidersSubview::Registry;
        w.settings
            .providers
            .registry
            .pose(fixtures::registry_catalog(false), Some("opencode"));
    }
}

fn wsl_scene_distro(
    name: &str,
    wsl_version: u32,
    is_default: bool,
    state: shaman_protocol::wsl::WslDistroState,
) -> shaman_protocol::wsl::WslDistroSnapshot {
    shaman_protocol::wsl::WslDistroSnapshot {
        name: name.to_owned(),
        wsl_version,
        is_default,
        state,
        remote_name: None,
        vsock_port: None,
        linux_executable: None,
        paired_back: false,
        update: None,
        last_setup: None,
        last_update: None,
    }
}

fn wsl_scene_snapshot(
    distros: Vec<shaman_protocol::wsl::WslDistroSnapshot>,
) -> shaman_protocol::wsl::WslSnapshot {
    shaman_protocol::wsl::WslSnapshot {
        supported: true,
        channel: "release".to_owned(),
        windows_version: "0.10.0".to_owned(),
        release_build: true,
        host: shaman_protocol::wsl::WslHostState::Ready {
            wsl_version: Some("2.4.11".to_owned()),
        },
        distros,
    }
}

fn pose_wsl_base(w: &mut Window) {
    working(w, Platform::Windows);
    w.model.wsl_mut().open();
    let _ = w.model.wsl_mut().take_asks();
}

fn pose_wsl_settled(w: &mut Window, snapshot: shaman_protocol::wsl::WslSnapshot) {
    w.model
        .wsl_mut()
        .take_answer(shaman_client_model::wsl::WslAnswer::Snapshot {
            ask: shaman_client_model::wsl::WslAsk::Read { refresh: true },
            snapshot: Box::new(snapshot),
        });
}

fn pose_wsl_scope_menu(w: &mut Window, with_paired_wsl: bool) {
    working(w, Platform::Windows);
    let mut remotes = vec![fixtures::remote(
        "studio",
        "fp-studio",
        shaman_protocol::RemoteStatus::Available,
    )];
    let snap = if with_paired_wsl {
        remotes.push(fixtures::remote(
            "Ubuntu",
            "fp-ubuntu",
            shaman_protocol::RemoteStatus::Available,
        ));
        let mut ubuntu = wsl_scene_distro(
            "Ubuntu",
            2,
            true,
            shaman_protocol::wsl::WslDistroState::PairedRunning,
        );
        ubuntu.remote_name = Some("Ubuntu".to_owned());
        ubuntu.paired_back = true;
        wsl_scene_snapshot(vec![ubuntu])
    } else {
        wsl_scene_snapshot(vec![wsl_scene_distro(
            "Ubuntu",
            2,
            true,
            shaman_protocol::wsl::WslDistroState::ReadyToSetup,
        )])
    };
    fixtures::remotes(w, remotes);
    w.model.wsl_mut().hear(snap);
    w.sidebar.choosing_scope = true;
}

fn pose_wsl_onboarding_escape(w: &mut Window) {
    pose_onboarding(w, crate::onboarding::OnboardingStep::Providers, false);
    w.platform = Platform::Windows;
    w.model
        .wsl_mut()
        .hear(wsl_scene_snapshot(vec![wsl_scene_distro(
            "Ubuntu",
            2,
            true,
            shaman_protocol::wsl::WslDistroState::ReadyToSetup,
        )]));
}

fn pose_wsl_sheet_distros(w: &mut Window) {
    use shaman_protocol::wsl::{WslBrokenReason, WslDistroState, WslStoppedKind, WslUpdateInfo};

    pose_wsl_base(w);
    let ready = wsl_scene_distro("Ubuntu-24.04", 2, true, WslDistroState::ReadyToSetup);

    let mut paired = wsl_scene_distro("Ubuntu", 2, false, WslDistroState::PairedRunning);
    paired.remote_name = Some("Ubuntu".to_owned());
    paired.paired_back = false;
    paired.update = Some(WslUpdateInfo {
        update_available: true,
        installed_version: Some("0.9.0".to_owned()),
        target_version: Some("0.10.0".to_owned()),
        protocol_behind: false,
        manual_guidance: None,
    });

    let mut stopped = wsl_scene_distro(
        "Debian",
        2,
        false,
        WslDistroState::PairedStopped {
            reason: WslStoppedKind::Dormant,
        },
    );
    stopped.remote_name = Some("Debian".to_owned());
    stopped.paired_back = true;

    let mut broken = wsl_scene_distro(
        "Fedora",
        2,
        false,
        WslDistroState::Broken {
            reason: WslBrokenReason::KeyMismatch {
                detail: "fingerprint changed".to_owned(),
            },
        },
    );
    broken.remote_name = Some("Fedora".to_owned());

    let wsl1 = wsl_scene_distro("Legacy", 1, false, WslDistroState::UnsupportedWsl1);

    pose_wsl_settled(
        w,
        wsl_scene_snapshot(vec![ready, paired, stopped, broken, wsl1]),
    );
}

fn pose_wsl_sheet_setup_progress(w: &mut Window) {
    use shaman_protocol::wsl::{WslDistroState, WslSetupPhase};

    pose_wsl_base(w);
    pose_wsl_settled(
        w,
        wsl_scene_snapshot(vec![
            wsl_scene_distro(
                "Ubuntu",
                2,
                true,
                WslDistroState::SettingUp {
                    phase: WslSetupPhase::InstallingBinary {
                        bytes_downloaded: Some(62),
                        total_bytes: Some(100),
                        detail: Some(
                            "Downloading verified Linux shaman binary (x86_64)".to_owned(),
                        ),
                    },
                },
            ),
            wsl_scene_distro("Debian", 2, false, WslDistroState::ReadyToSetup),
        ]),
    );
}

fn pose_wsl_sheet_identity_consent(w: &mut Window) {
    use shaman_protocol::SoftwareFallbackTier;
    use shaman_protocol::wsl::{
        WslDistroState, WslIdentityConsentKind, WslIdentityConsentPrompt, WslIdentityConsentTarget,
        WslSetupPhase,
    };

    pose_wsl_base(w);
    w.model
        .wsl_mut()
        .hear(wsl_scene_snapshot(vec![wsl_scene_distro(
            "Ubuntu",
            2,
            true,
            WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent {
                    prompt: WslIdentityConsentPrompt {
                        target: WslIdentityConsentTarget::WslDistro,
                        kind: WslIdentityConsentKind::FallbackEligible,
                        distro: "Ubuntu".to_owned(),
                        tier: SoftwareFallbackTier::File,
                        hardware_backend: Some("Linux TPM (/dev/tpmrm0)".to_owned()),
                        cause: "WSL2 does not expose a TPM to Linux distros.".to_owned(),
                        remediation: None,
                    },
                },
            },
        )]));
}

fn pose_wsl_sheet_confirm(w: &mut Window) {
    use shaman_protocol::wsl::WslDistroState;

    pose_wsl_base(w);
    let mut paired = wsl_scene_distro("Ubuntu", 2, true, WslDistroState::PairedRunning);
    paired.remote_name = Some("Ubuntu".to_owned());
    paired.paired_back = true;
    w.model.wsl_mut().hear(wsl_scene_snapshot(vec![paired]));
    w.model.wsl_mut().request_remove("Ubuntu");
}

fn pose_wsl_sheet_handoff(w: &mut Window) {
    use shaman_protocol::wsl::{
        WslDistroState, WslPostSetupHandoff, WslSetupOutcome, WslSetupPhase,
    };

    pose_wsl_base(w);
    w.model
        .wsl_mut()
        .hear(wsl_scene_snapshot(vec![wsl_scene_distro(
            "Ubuntu",
            2,
            true,
            WslDistroState::SettingUp {
                phase: WslSetupPhase::PairingToWsl,
            },
        )]));
    let mut completed = wsl_scene_distro("Ubuntu", 2, true, WslDistroState::PairedRunning);
    completed.remote_name = Some("Ubuntu".to_owned());
    completed.paired_back = true;
    completed.last_setup = Some(WslSetupOutcome::Completed {
        handoff: WslPostSetupHandoff {
            distro: "Ubuntu".to_owned(),
            remote_name: "Ubuntu".to_owned(),
            paired_back: true,
            pair_back_error: None,
            linux_executable: "/home/dev/.local/bin/shaman".to_owned(),
            on_login_path: false,
            wsl_command: "wsl -d Ubuntu -- /home/dev/.local/bin/shaman".to_owned(),
            enabled_available_providers: Some(0),
            has_ready_provider: false,
            provider_probe_error: None,
        },
    });
    w.model.wsl_mut().hear(wsl_scene_snapshot(vec![completed]));
}

fn pose_network_map_scene(
    w: &mut Window,
    presentation: crate::network_map::model::MapPresentation,
) {
    use shaman_protocol::{
        Peer, PeerActivePath, PeerGrant, PeerGrantPreset, PostureCeiling, Remote, RemoteStatus,
        ServingPathKind, StatedGrant, Way,
    };

    attached(w, Platform::current());
    let mut studio = Remote {
        edit_revision: Default::default(),
        name: "Studio".to_owned(),
        fingerprint: "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000".to_owned(),
        ways: vec![
            Way::Direct("192.168.1.40:7443".parse().unwrap()),
            Way::Relay("relay.shaman.example".to_owned()),
        ],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    studio.hear_grant(Some(PeerGrantPreset::Operate.grant()));
    let pocket_peer = Peer {
        id: "peer-pocket".to_owned(),
        fingerprint: "1111222233334444555566667777888899990000aaaabbbbccccddddeeeeffff".to_owned(),
        name: "Pocket".to_owned(),
        behind: false,
        connected: true,
        saved_grant: None,
        grant_revision: 0,
        active_paths: vec![PeerActivePath::new(ServingPathKind::DirectQuic, 1)],
        paired_at: None,
        last_seen_at: None,
        grant: StatedGrant::from(PeerGrant::new([], PostureCeiling::Routine)),
        identity: None,
        network_sharing: Default::default(),
    };
    let studio_peer = Peer {
        id: "peer-studio".to_owned(),
        fingerprint: studio.fingerprint.clone(),
        name: "studio.local".to_owned(),
        behind: false,
        connected: false,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        paired_at: None,
        last_seen_at: None,
        grant: StatedGrant::from(PeerGrantPreset::Operate.grant()),
        identity: None,
        network_sharing: Default::default(),
    };
    let offline = Remote {
        edit_revision: Default::default(),
        name: "Archive".to_owned(),
        fingerprint: "9999888877776666555544443333222211110000ffffeeddccbbaa9988776655".to_owned(),
        ways: vec![Way::Hostname {
            host: "archive.local".to_owned(),
            port: 7443,
        }],
        status: RemoteStatus::Unavailable,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };

    w.model
        .know_own_fingerprint("0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff");
    fixtures::remotes(w, vec![studio.clone(), offline]);
    fixtures::peers(w, vec![studio_peer, pocket_peer]);
    w.panes.lend_aside_whatever_the_room();
    w.pose_network_map(
        crate::network_map::model::MapSelection::Outgoing {
            fingerprint: studio.fingerprint,
            alias: studio.name,
        },
        presentation,
    );
}

fn pose_network_map_empty(w: &mut Window) {
    attached(w, Platform::current());
    fixtures::remotes(w, Vec::new());
    fixtures::peers(w, Vec::new());
    w.panes.lend_aside_whatever_the_room();
    w.pose_network_map(
        crate::network_map::model::MapSelection::ThisMachine,
        crate::network_map::model::MapPresentation::Graph,
    );
}

fn pose_network_map_unavailable(w: &mut Window) {
    attached(w, Platform::current());
    w.panes.lend_aside_whatever_the_room();
    w.pose_network_map(
        crate::network_map::model::MapSelection::ThisMachine,
        crate::network_map::model::MapPresentation::Graph,
    );
}
fn pose_network_map_discovery(
    w: &mut Window,
    presentation: crate::network_map::model::MapPresentation,
) {
    use shaman_protocol::{
        ActiveConnectionDetail, LocalDiscoveryAssociation, LocalDiscoveryInterfaceGroup,
        LocalDiscoveryInterfaceKind, LocalDiscoveryPlatformSupport, LocalDiscoverySnapshot,
        LocalDiscoveryStanding, RemoteConnectivitySnapshot, ServingPathKind,
    };

    pose_network_map_scene(w, presentation);
    let studio_fp = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000".to_owned();
    let pocket_fp = "1111222233334444555566667777888899990000aaaabbbbccccddddeeeeffff".to_owned();
    let relay_obs = RemoteConnectivitySnapshot {
        remote: "Studio".to_owned(),
        selected_work_path: Some(ServingPathKind::RelayQuic),
        connections: vec![ActiveConnectionDetail {
            path: ServingPathKind::RelayQuic,
            connections: 1,
            carrying_selected_work: true,
            this_device_carrier: None,
            remote_carrier: None,
        }],
        ..Default::default()
    };
    let discovery = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 1,
        correlation_support: LocalDiscoveryPlatformSupport::PendingHardwareVerification,
        groups: vec![
            LocalDiscoveryInterfaceGroup {
                interface_index: 4,
                interface_name: "en0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                interface_description: Some("Ethernet".to_owned()),
                wifi_name: None,
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 4_000,
                associations: vec![
                    LocalDiscoveryAssociation {
                        fingerprint: studio_fp.clone(),
                        remote_name: "Studio".to_owned(),
                        age_ms: 4_000,
                        expires_in_ms: 56_000,
                    },
                    LocalDiscoveryAssociation {
                        fingerprint: pocket_fp,
                        remote_name: "Pocket".to_owned(),
                        age_ms: 9_000,
                        expires_in_ms: 51_000,
                    },
                ],
            },
            LocalDiscoveryInterfaceGroup {
                interface_index: 9,
                interface_name: "en1".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                interface_description: Some("Wi-Fi".to_owned()),
                wifi_name: Some("Studio Wi-Fi".to_owned()),
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 7_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: studio_fp,
                    remote_name: "Studio".to_owned(),
                    age_ms: 7_000,
                    expires_in_ms: 53_000,
                }],
            },
        ],
        inferred_groups: Vec::new(),
    };
    w.settings.serving.set_local_discovery_for_test(discovery);
    w.land_passive_serving_diagnostics(
        None,
        Some(1),
        crate::run::own::PassiveStandingUpdate::Unchanged,
        vec![relay_obs],
    );
    w.pose_network_map(
        crate::network_map::model::MapSelection::DiscoveryGroup {
            group_id: "lan:1:4".to_owned(),
        },
        presentation,
    );
}
fn pose_network_map_discovery_inferred(
    w: &mut Window,
    presentation: crate::network_map::model::MapPresentation,
) {
    use shaman_protocol::{
        ActiveConnectionDetail, LocalDiscoveryAssociation, LocalDiscoveryCorroborationKind,
        LocalDiscoveryInferredGroup, LocalDiscoveryInterfaceGroup, LocalDiscoveryInterfaceKind,
        LocalDiscoveryPlatformSupport, LocalDiscoverySnapshot, LocalDiscoveryStanding,
        RemoteConnectivitySnapshot, ServingPathKind,
    };

    pose_network_map_scene(w, presentation);
    let studio_fp = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000".to_owned();
    let pocket_fp = "1111222233334444555566667777888899990000aaaabbbbccccddddeeeeffff".to_owned();
    let relay_obs = RemoteConnectivitySnapshot {
        remote: "Studio".to_owned(),
        selected_work_path: Some(ServingPathKind::RelayQuic),
        connections: vec![ActiveConnectionDetail {
            path: ServingPathKind::RelayQuic,
            connections: 1,
            carrying_selected_work: true,
            this_device_carrier: None,
            remote_carrier: None,
        }],
        ..Default::default()
    };
    let discovery = LocalDiscoverySnapshot {
        standing: LocalDiscoveryStanding::Active,
        browse_generation: 1,
        correlation_support: LocalDiscoveryPlatformSupport::Enabled,
        groups: vec![
            LocalDiscoveryInterfaceGroup {
                interface_index: 4,
                interface_name: "en0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                interface_description: Some("Ethernet".to_owned()),
                wifi_name: None,
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 4_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: studio_fp.clone(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 4_000,
                    expires_in_ms: 56_000,
                }],
            },
            LocalDiscoveryInterfaceGroup {
                interface_index: 9,
                interface_name: "en1".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                interface_description: Some("Wi-Fi".to_owned()),
                wifi_name: Some("Studio Wi-Fi".to_owned()),
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 5_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: studio_fp,
                    remote_name: "Studio".to_owned(),
                    age_ms: 5_000,
                    expires_in_ms: 55_000,
                }],
            },
            LocalDiscoveryInterfaceGroup {
                interface_index: 14,
                interface_name: "eth0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::Wsl,
                interface_description: Some("WSL".to_owned()),
                wifi_name: None,
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 8_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: pocket_fp,
                    remote_name: "Pocket".to_owned(),
                    age_ms: 8_000,
                    expires_in_ms: 52_000,
                }],
            },
        ],
        inferred_groups: vec![LocalDiscoveryInferredGroup {
            interface_indices: vec![4, 9],
            corroboration: LocalDiscoveryCorroborationKind::GatewayLinkLayer,
            corroboration_age_ms: 6_000,
            corroboration_expires_in_ms: 54_000,
            shared_announcement_count: 1,
            continuity_generation: 1,
        }],
    };
    w.settings.serving.set_local_discovery_for_test(discovery);
    w.land_passive_serving_diagnostics(
        None,
        Some(1),
        crate::run::own::PassiveStandingUpdate::Unchanged,
        vec![relay_obs],
    );
    w.pose_network_map(
        crate::network_map::model::MapSelection::DiscoveryGroup {
            group_id: "lan-inferred:1:4:9".to_owned(),
        },
        presentation,
    );
}

fn pose_network_map_connections(
    w: &mut Window,
    presentation: crate::network_map::model::MapPresentation,
    select_connection: bool,
) {
    use shaman_protocol::{
        BackupEvidence, BackupPathObservation, BackupPathState, BoundSubscription,
        ConnectionDirection, ConnectionWorkState, LiveConnectionRecord, LocalConnectivitySnapshot,
        MissingConnectionEvidence, PathInstance, Peer, PeerActivePath, PeerGrantPreset,
        RelayLegCarrier, Remote, RemoteStatus, ServingPathKind, StatedGrant, SubscriptionKind, Way,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    attached(w, Platform::current());
    w.settings.serving.reset_passive_connectivity();
    w.network_map.clear_selected_connection_continuity();
    let mut studio_out = Remote {
        edit_revision: Default::default(),
        name: "Studio".to_owned(),
        fingerprint: STUDIO_FP.to_owned(),
        ways: vec![
            Way::Direct("192.168.1.40:7443".parse().unwrap()),
            Way::Relay("relay.shaman.example".to_owned()),
        ],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    studio_out.hear_grant(Some(PeerGrantPreset::Operate.grant()));
    let studio_in = Peer {
        id: STUDIO_FP.to_owned(),
        fingerprint: STUDIO_FP.to_owned(),
        name: "Studio".to_owned(),
        behind: false,
        connected: true,
        saved_grant: None,
        grant_revision: 0,
        active_paths: vec![PeerActivePath::new(ServingPathKind::RelayQuic, 1)],
        paired_at: None,
        last_seen_at: None,
        grant: StatedGrant::from(PeerGrantPreset::Operate.grant()),
        identity: None,
        network_sharing: Default::default(),
    };

    w.model
        .know_own_fingerprint("0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff");
    fixtures::remotes(w, vec![studio_out]);
    fixtures::peers(w, vec![studio_in]);
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 10,
        connections: vec![
            LiveConnectionRecord {
                connection_id: "conn-out-1".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance {
                    path_id: "path-out-1".to_owned(),
                    kind: ServingPathKind::DirectQuic,
                    this_device_carrier: None,
                    remote_carrier: None,
                    last_response_age_ms: Some(8_000),
                    latency: shaman_protocol::PathLatencyReading::Measured {
                        smoothed_ms: 18,
                        sample_age_ms: 4_000,
                    },
                    loss: shaman_protocol::PathLossReading::from_quic_window(125, 1),
                    traffic_counters: Some(shaman_protocol::TransportByteCounters {
                        bytes_sent: 100_000,
                        bytes_received: 250_000,
                        sampled_at_ms: 1_000,
                    }),
                    tailscale_match: None,
                }),
                backups: vec![
                    BackupPathObservation {
                        path_id: "path-out-1-b1".to_owned(),
                        kind: ServingPathKind::RelayQuic,
                        this_device_carrier: Some(RelayLegCarrier::Udp),
                        remote_carrier: None,
                        state: BackupPathState::Ready,
                        last_validation_age_ms: Some(14_000),
                        latency: shaman_protocol::PathLatencyReading::Measured {
                            smoothed_ms: 46,
                            sample_age_ms: 42_000,
                        },
                    },
                    BackupPathObservation {
                        path_id: "path-out-1-b2".to_owned(),
                        kind: ServingPathKind::DirectQuic,
                        this_device_carrier: None,
                        remote_carrier: None,
                        state: BackupPathState::AwaitingValidation,
                        last_validation_age_ms: None,
                        latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                    },
                ],
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: vec![
                    BoundSubscription {
                        subscription_id: "sub-out-1".to_owned(),
                        kind: SubscriptionKind::SessionEvents,
                        session_id: Some("sess-quiet".to_owned()),
                    },
                    BoundSubscription {
                        subscription_id: "sub-out-2".to_owned(),
                        kind: SubscriptionKind::BrokeredSubagentEvents,
                        session_id: Some("subagent-9".to_owned()),
                    },
                ],
                missing_evidence: Vec::new(),
            },
            LiveConnectionRecord {
                connection_id: "conn-out-2".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new("path-out-2", ServingPathKind::DirectQuic)),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::Idle,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            },
            LiveConnectionRecord {
                connection_id: "conn-out-3".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new("path-out-3", ServingPathKind::DirectTcp)),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::Draining,
                subscriptions: vec![BoundSubscription {
                    subscription_id: "sub-out-3".to_owned(),
                    kind: SubscriptionKind::SessionEvents,
                    session_id: Some("sess-draining".to_owned()),
                }],
                missing_evidence: Vec::new(),
            },
            LiveConnectionRecord {
                connection_id: "conn-out-4".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: None,
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Incomplete,
                work_state: ConnectionWorkState::Unknown,
                subscriptions: Vec::new(),
                missing_evidence: vec![
                    MissingConnectionEvidence::PrimaryPath,
                    MissingConnectionEvidence::Backups,
                    MissingConnectionEvidence::WorkState,
                ],
            },
            LiveConnectionRecord {
                connection_id: "conn-in-1".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Incoming,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: None,
                peer_id: Some(STUDIO_FP.to_owned()),
                primary: Some(PathInstance {
                    path_id: "path-in-1".to_owned(),
                    kind: ServingPathKind::RelayQuic,
                    this_device_carrier: Some(RelayLegCarrier::Udp),
                    remote_carrier: None,
                    last_response_age_ms: Some(3_000),
                    latency: shaman_protocol::PathLatencyReading::Measured {
                        smoothed_ms: 31,
                        sample_age_ms: 3_000,
                    },
                    loss: shaman_protocol::PathLossReading::InsufficientTraffic {
                        eligible_sent_packets: 42,
                    },
                    traffic_counters: Some(shaman_protocol::TransportByteCounters {
                        bytes_sent: 10_000,
                        bytes_received: 12_000,
                        sampled_at_ms: 1_000,
                    }),
                    tailscale_match: None,
                }),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::Idle,
                subscriptions: Vec::new(),
                missing_evidence: vec![
                    MissingConnectionEvidence::RemoteRelayCarrier,
                    MissingConnectionEvidence::Backups,
                ],
            },
        ],
        remotes: Vec::new(),
        incoming_history: Vec::new(),
        ..Default::default()
    });
    w.panes.lend_aside_whatever_the_room();
    let selection = if select_connection {
        crate::network_map::model::MapSelection::Connection {
            fingerprint: STUDIO_FP.to_owned(),
            direction: ConnectionDirection::Outgoing,
            pairing_key: "Studio".to_owned(),
            connection_id: "conn-out-1".to_owned(),
        }
    } else {
        crate::network_map::model::MapSelection::Outgoing {
            fingerprint: STUDIO_FP.to_owned(),
            alias: "Studio".to_owned(),
        }
    };
    w.pose_network_map(selection, presentation);
}

fn pose_network_map_handoff(w: &mut Window) {
    use shaman_protocol::{
        BackupEvidence, BoundSubscription, ConnectionDirection, ConnectionWorkState,
        LiveConnectionRecord, LocalConnectivitySnapshot, MissingConnectionEvidence, PathInstance,
        Peer, PeerGrantPreset, RelayLegCarrier, Remote, RemoteStatus, ServingPathKind, StatedGrant,
        SubscriptionKind, Way,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    attached(w, Platform::current());
    w.settings.serving.reset_passive_connectivity();
    w.network_map.clear_selected_connection_continuity();
    let mut studio_out = Remote {
        edit_revision: Default::default(),
        name: "Studio".to_owned(),
        fingerprint: STUDIO_FP.to_owned(),
        ways: vec![
            Way::Direct("192.168.1.40:7443".parse().unwrap()),
            Way::Relay("relay.shaman.example".to_owned()),
        ],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    studio_out.hear_grant(Some(PeerGrantPreset::Operate.grant()));
    let studio_in = Peer {
        id: STUDIO_FP.to_owned(),
        fingerprint: STUDIO_FP.to_owned(),
        name: "Studio".to_owned(),
        behind: false,
        connected: false,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        paired_at: None,
        last_seen_at: None,
        grant: StatedGrant::from(PeerGrantPreset::Operate.grant()),
        identity: None,
        network_sharing: Default::default(),
    };

    w.model
        .know_own_fingerprint("0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff");
    fixtures::remotes(w, vec![studio_out]);
    fixtures::peers(w, vec![studio_in]);
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 20,
        connections: vec![
            LiveConnectionRecord {
                connection_id: "conn-out-A".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance {
                    path_id: "path-out-A-r2".to_owned(),
                    kind: ServingPathKind::RelayQuic,
                    this_device_carrier: Some(RelayLegCarrier::Udp),
                    remote_carrier: None,
                    last_response_age_ms: None,
                    latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                    loss: shaman_protocol::PathLossReading::InsufficientTraffic {
                        eligible_sent_packets: 0,
                    },
                    traffic_counters: None,
                    tailscale_match: None,
                }),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: vec![BoundSubscription {
                    subscription_id: "sub-out-A".to_owned(),
                    kind: SubscriptionKind::SessionEvents,
                    session_id: Some("sess-handoff".to_owned()),
                }],
                missing_evidence: vec![MissingConnectionEvidence::RemoteRelayCarrier],
            },
            LiveConnectionRecord {
                connection_id: "conn-out-B".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(
                    "path-out-B-r1",
                    ServingPathKind::DirectQuic,
                )),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: vec![BoundSubscription {
                    subscription_id: "sub-out-B".to_owned(),
                    kind: SubscriptionKind::SessionEvents,
                    session_id: Some("sess-direct".to_owned()),
                }],
                missing_evidence: Vec::new(),
            },
        ],
        remotes: Vec::new(),
        incoming_history: Vec::new(),
        ..Default::default()
    });
    w.panes.lend_aside_whatever_the_room();
    w.pose_network_map(
        crate::network_map::model::MapSelection::Connection {
            fingerprint: STUDIO_FP.to_owned(),
            direction: ConnectionDirection::Outgoing,
            pairing_key: "Studio".to_owned(),
            connection_id: "conn-out-A".to_owned(),
        },
        crate::network_map::model::MapPresentation::Graph,
    );
}

fn pose_network_map_connection_ended(w: &mut Window) {
    use shaman_protocol::{
        BackupEvidence, BoundSubscription, ConnectionDirection, ConnectionWorkState,
        LiveConnectionRecord, LocalConnectivitySnapshot, PathInstance, ServingPathKind,
        SubscriptionKind,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    pose_network_map_handoff(w);
    // A ends while fresh HTTP/2 replacement C and direct B remain live.
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 21,
        connections: vec![
            LiveConnectionRecord {
                connection_id: "conn-out-B".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(
                    "path-out-B-r1",
                    ServingPathKind::DirectQuic,
                )),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: vec![BoundSubscription {
                    subscription_id: "sub-out-B".to_owned(),
                    kind: SubscriptionKind::SessionEvents,
                    session_id: Some("sess-direct".to_owned()),
                }],
                missing_evidence: Vec::new(),
            },
            LiveConnectionRecord {
                connection_id: "conn-out-C".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(
                    "path-out-C-h2",
                    ServingPathKind::DirectTcp,
                )),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: vec![BoundSubscription {
                    subscription_id: "sub-out-C".to_owned(),
                    kind: SubscriptionKind::SessionEvents,
                    session_id: Some("sess-handoff".to_owned()),
                }],
                missing_evidence: Vec::new(),
            },
        ],
        remotes: Vec::new(),
        incoming_history: Vec::new(),
        ..Default::default()
    });
}

fn pose_network_map_aggregate_backup(w: &mut Window) {
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, LiveConnectionRecord,
        LocalConnectivitySnapshot, MissingConnectionEvidence, PathInstance, PeerGrantPreset,
        Remote, RemoteConnectivitySnapshot, RemoteStatus, ServingPathKind, Way,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    attached(w, Platform::current());
    w.settings.serving.reset_passive_connectivity();
    w.network_map.clear_selected_connection_continuity();
    let mut studio_out = Remote {
        edit_revision: Default::default(),
        name: "Studio".to_owned(),
        fingerprint: STUDIO_FP.to_owned(),
        ways: vec![
            Way::Direct("192.168.1.40:7443".parse().unwrap()),
            Way::Relay("relay.shaman.example".to_owned()),
        ],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    studio_out.hear_grant(Some(PeerGrantPreset::Operate.grant()));

    w.model
        .know_own_fingerprint("0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff");
    fixtures::remotes(w, vec![studio_out]);
    fixtures::peers(w, Vec::new());
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 30,
        connections: vec![
            LiveConnectionRecord {
                connection_id: "conn-out-A".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(
                    "path-out-A-r1",
                    ServingPathKind::DirectQuic,
                )),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Incomplete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: vec![MissingConnectionEvidence::Backups],
            },
            LiveConnectionRecord {
                connection_id: "conn-out-B".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(
                    "path-out-B-r1",
                    ServingPathKind::DirectQuic,
                )),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Incomplete,
                work_state: ConnectionWorkState::Idle,
                subscriptions: Vec::new(),
                missing_evidence: vec![MissingConnectionEvidence::Backups],
            },
        ],
        remotes: vec![RemoteConnectivitySnapshot {
            remote: "Studio".to_owned(),
            validated_backup: Some(ServingPathKind::RelayQuic),
            ..RemoteConnectivitySnapshot::default()
        }],
        incoming_history: Vec::new(),
        ..Default::default()
    });
    w.panes.lend_aside_whatever_the_room();
    w.pose_network_map(
        crate::network_map::model::MapSelection::Outgoing {
            fingerprint: STUDIO_FP.to_owned(),
            alias: "Studio".to_owned(),
        },
        crate::network_map::model::MapPresentation::List,
    );
}

fn pose_network_map_remote_topology(
    w: &mut Window,
    presentation: crate::network_map::model::MapPresentation,
    select_discovered: bool,
) {
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, DisclosedConnectivity,
        DisclosedDirection, DisclosedRelationship, LiveConnectionRecord, LocalConnectivitySnapshot,
        PathInstance, PeerGrantPreset, Remote, RemoteNetworkTopologySnapshot, RemoteStatus,
        RemoteTopologyReport, ReporterCoverage, ReporterCoverageState, ServingPathKind, Way,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";
    const MINI_FP: &str = "bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000aaaa1111";
    const LAB_FP: &str = "cccc3333dddd4444eeee5555ffff66667777888899990000aaaa1111bbbb2222";
    const NAS_FP: &str = "dddd4444eeee5555ffff66667777888899990000aaaa1111bbbb2222cccc3333";
    const IPHONE_FP: &str = "eeee5555ffff66667777888899990000aaaa1111bbbb2222cccc3333dddd4444";

    attached(w, Platform::current());
    let mut studio = Remote {
        edit_revision: Default::default(),
        name: "Studio".to_owned(),
        fingerprint: STUDIO_FP.to_owned(),
        ways: vec![Way::Direct("192.168.1.40:7443".parse().unwrap())],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    studio.hear_grant(Some(PeerGrantPreset::Operate.grant()));
    let mut mini = Remote {
        edit_revision: Default::default(),
        name: "Mini".to_owned(),
        fingerprint: MINI_FP.to_owned(),
        ways: vec![Way::Direct("192.168.1.41:7443".parse().unwrap())],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    mini.hear_grant(Some(PeerGrantPreset::Operate.grant()));
    let mut lab = Remote {
        edit_revision: Default::default(),
        name: "Lab".to_owned(),
        fingerprint: LAB_FP.to_owned(),
        ways: vec![Way::Relay("relay.shaman.example".to_owned())],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    lab.hear_grant(Some(PeerGrantPreset::Observe.grant()));

    w.model
        .know_own_fingerprint("0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff");
    fixtures::remotes(w, vec![studio, mini, lab]);
    fixtures::peers(w, Vec::new());
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 12,
        connections: vec![LiveConnectionRecord {
            connection_id: "conn-studio-1".to_owned(),
            correlation_id: None,
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: STUDIO_FP.to_owned(),
            remote_alias: Some("Studio".to_owned()),
            peer_id: None,
            primary: Some(PathInstance::new(
                "path-studio-1",
                ServingPathKind::DirectQuic,
            )),
            backups: Vec::new(),
            backup_evidence: BackupEvidence::Complete,
            work_state: ConnectionWorkState::Idle,
            subscriptions: Vec::new(),
            missing_evidence: Vec::new(),
        }],
        remotes: Vec::new(),
        incoming_history: Vec::new(),
        ..Default::default()
    });
    w.panes.lend_aside_whatever_the_room();
    w.pose_network_map(
        crate::network_map::model::MapSelection::ThisMachine,
        presentation,
    );
    w.land_remote_topology_snapshot(RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 1,
        coverage: vec![
            ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 2,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(120),
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: MINI_FP.to_owned(),
                reporter_name: "Mini".to_owned(),
                state: ReporterCoverageState::NoExistingConnection,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: LAB_FP.to_owned(),
                reporter_name: "Lab".to_owned(),
                state: ReporterCoverageState::AccessRestricted,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
        ],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(120),
            relationships: vec![
                DisclosedRelationship {
                    direction: DisclosedDirection::Outgoing,
                    peer_fingerprint: NAS_FP.to_owned(),
                    peer_name: "NAS".to_owned(),
                    connectivity: DisclosedConnectivity::Idle,
                    connections: Vec::new(),
                    recent_changes: Vec::new(),
                    history_truncated: false,
                },
                DisclosedRelationship {
                    direction: DisclosedDirection::Incoming,
                    peer_fingerprint: IPHONE_FP.to_owned(),
                    peer_name: "iPhone".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: Vec::new(),
                    recent_changes: Vec::new(),
                    history_truncated: false,
                },
            ],
            history_gap: false,
        }],
    });
    if select_discovered {
        let snap = w.network_map.snapshot().clone();
        if let Some(map) = w
            .network_map
            .window_mut(&crate::network_map::MapTarget::InPlace)
        {
            map.select(
                crate::network_map::model::MapSelection::DiscoveredMachine {
                    fingerprint: NAS_FP.to_owned(),
                },
                &snap,
            );
        }
    }
}

fn pose_network_map_recent_changes(w: &mut Window) {
    use shaman_protocol::{
        BackupEvidence, BoundSubscription, ConnectionDirection, ConnectionWorkState,
        ConnectivityTransitionKind, LiveConnectionRecord, LocalConnectivitySnapshot,
        MissingConnectionEvidence, PathInstance, RedactedHistoryEntry, RelayLegCarrier,
        RemoteConnectivitySnapshot, RemoteDiagnosticReason, ServingPathKind, SubscriptionKind,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    pose_network_map_handoff(w);
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 25,
        connections: vec![
            LiveConnectionRecord {
                connection_id: "conn-out-A".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance {
                    path_id: "path-out-A-r2".to_owned(),
                    kind: ServingPathKind::RelayQuic,
                    this_device_carrier: Some(RelayLegCarrier::WebSocket),
                    remote_carrier: None,
                    last_response_age_ms: None,
                    latency: shaman_protocol::PathLatencyReading::AwaitingMeasurement,
                    loss: shaman_protocol::PathLossReading::Unavailable,
                    traffic_counters: None,
                    tailscale_match: None,
                }),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: vec![BoundSubscription {
                    subscription_id: "sub-out-A".to_owned(),
                    kind: SubscriptionKind::SessionEvents,
                    session_id: Some("sess-handoff".to_owned()),
                }],
                missing_evidence: vec![MissingConnectionEvidence::RemoteRelayCarrier],
            },
            LiveConnectionRecord {
                connection_id: "conn-out-B".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(PathInstance::new(
                    "path-out-B-r1",
                    ServingPathKind::DirectQuic,
                )),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: vec![BoundSubscription {
                    subscription_id: "sub-out-B".to_owned(),
                    kind: SubscriptionKind::SessionEvents,
                    session_id: Some("sess-direct".to_owned()),
                }],
                missing_evidence: Vec::new(),
            },
        ],
        remotes: vec![RemoteConnectivitySnapshot {
            remote: "Studio".to_owned(),
            history: vec![
                RedactedHistoryEntry {
                    sequence: 5,
                    remote_slot: 1,
                    connection_id: Some("conn-out-A".to_owned()),
                    connection_slot: Some(1),
                    direction: Some(ConnectionDirection::Outgoing),
                    transition: ConnectivityTransitionKind::CarrierChanged,
                    path: Some(ServingPathKind::RelayQuic),
                    carrier: Some(RelayLegCarrier::WebSocket),
                    reason: RemoteDiagnosticReason::StalePath,
                    repeat_count: 2,
                    elapsed_ms: 8_000,
                    ..Default::default()
                },
                RedactedHistoryEntry {
                    sequence: 4,
                    remote_slot: 1,
                    connection_id: None,
                    direction: Some(ConnectionDirection::Outgoing),
                    transition: ConnectivityTransitionKind::CheckCompleted,
                    repeat_count: 1,
                    elapsed_ms: 18_000,
                    ..Default::default()
                },
                RedactedHistoryEntry {
                    sequence: 3,
                    remote_slot: 1,
                    connection_id: Some("conn-out-A".to_owned()),
                    connection_slot: Some(1),
                    direction: Some(ConnectionDirection::Outgoing),
                    transition: ConnectivityTransitionKind::PathChanged,
                    previous_path: Some(ServingPathKind::DirectQuic),
                    path: Some(ServingPathKind::RelayQuic),
                    carrier: Some(RelayLegCarrier::Udp),
                    reason: RemoteDiagnosticReason::StalePath,
                    repeat_count: 1,
                    elapsed_ms: 42_000,
                    ..Default::default()
                },
                RedactedHistoryEntry {
                    sequence: 2,
                    remote_slot: 1,
                    connection_id: Some("conn-out-A".to_owned()),
                    connection_slot: Some(1),
                    direction: Some(ConnectionDirection::Outgoing),
                    transition: ConnectivityTransitionKind::BackupReady,
                    path: Some(ServingPathKind::RelayQuic),
                    carrier: Some(RelayLegCarrier::Udp),
                    repeat_count: 1,
                    elapsed_ms: 120_000,
                    ..Default::default()
                },
                RedactedHistoryEntry {
                    sequence: 1,
                    remote_slot: 1,
                    connection_id: Some("conn-out-A".to_owned()),
                    connection_slot: Some(1),
                    direction: Some(ConnectionDirection::Outgoing),
                    transition: ConnectivityTransitionKind::Connected,
                    path: Some(ServingPathKind::DirectQuic),
                    repeat_count: 1,
                    elapsed_ms: 300_000,
                    ..Default::default()
                },
            ],
            ..RemoteConnectivitySnapshot::default()
        }],
        incoming_history: Vec::new(),
        ..Default::default()
    });
    w.network_map.pose_recent_changes(true, Some(5));
}

fn pose_network_map_remote_handoff(w: &mut Window) {
    use shaman_protocol::{
        DisclosedBackupEvidence, DisclosedBackupPath, DisclosedBackupState, DisclosedConnection,
        DisclosedConnectionState, DisclosedConnectivity, DisclosedDirection, DisclosedPath,
        DisclosedPathKind, DisclosedRelationship, DisclosedRelayLegCarrier,
        RemoteNetworkTopologySnapshot, RemoteTopologyReport, ReporterCoverage,
        ReporterCoverageState,
    };

    const STUDIO_FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const MINI_FP: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const IPHONE_FP: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    pose_network_map_remote_topology(w, crate::network_map::model::MapPresentation::Graph, false);
    w.land_remote_topology_snapshot(RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 2,
        coverage: vec![
            ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: true,
                last_progress_age_ms: Some(200),
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: MINI_FP.to_owned(),
                reporter_name: "Mini".to_owned(),
                state: ReporterCoverageState::Stale,
                disclosed_relationship_count: 0,
                stale: true,
                delayed: false,
                last_progress_age_ms: Some(32_000),
                expires_in_ms: Some(28_000),
            },
        ],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            stale: false,
            delayed: true,
            last_progress_age_ms: Some(200),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                peer_name: "iPhone".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: vec![DisclosedConnection {
                    connection_id: "remote-conn-1".to_owned(),
                    correlation_id: None,
                    state: DisclosedConnectionState::Active,
                    primary: Some(DisclosedPath {
                        path_id: "relay-1".to_owned(),
                        kind: DisclosedPathKind::RelayQuic,
                        reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                        peer_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                        latency: None,
                    }),
                    backups: vec![DisclosedBackupPath {
                        path_id: "direct-1".to_owned(),
                        kind: DisclosedPathKind::DirectQuic,
                        reporter_leg_carrier: None,
                        peer_leg_carrier: None,
                        state: DisclosedBackupState::AwaitingValidation,
                        latency: None,
                    }],
                    backup_evidence: DisclosedBackupEvidence::Complete,
                    detail_ref: None,
                }],
                recent_changes: Vec::new(),
                history_truncated: false,
            }],
            history_gap: false,
        }],
    });
    let snap = w.network_map.snapshot().clone();
    if let Some(map) = w
        .network_map
        .window_mut(&crate::network_map::MapTarget::InPlace)
    {
        map.select(
            crate::network_map::model::MapSelection::ReportedConnection {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                connection_id: "remote-conn-1".to_owned(),
            },
            &snap,
        );
    }
}

fn pose_network_map_remote_latency_history(w: &mut Window) {
    use shaman_protocol::{
        DisclosedBackupEvidence, DisclosedBackupPath, DisclosedBackupState, DisclosedConnection,
        DisclosedConnectionState, DisclosedConnectivity, DisclosedDiagnosticReason,
        DisclosedDirection, DisclosedHistoryEvent, DisclosedLatencyReading, DisclosedPath,
        DisclosedPathKind, DisclosedRelationship, DisclosedRelayLegCarrier,
        DisclosedTransitionKind, RemoteNetworkTopologySnapshot, RemoteTopologyReport,
        ReporterCoverage, ReporterCoverageState,
    };

    const STUDIO_FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const IPHONE_FP: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    pose_network_map_remote_topology(w, crate::network_map::model::MapPresentation::Graph, false);
    w.land_remote_topology_snapshot(RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 3,
        coverage: vec![ReporterCoverage {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::Reporting,
            disclosed_relationship_count: 1,
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(1_200),
            expires_in_ms: None,
        }],
        reports: vec![RemoteTopologyReport {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: "Studio".to_owned(),
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(1_200),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                peer_name: "iPhone".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: vec![DisclosedConnection {
                    connection_id: "c1".to_owned(),
                    correlation_id: None,
                    state: DisclosedConnectionState::Active,
                    primary: Some(DisclosedPath {
                        path_id: "p2".to_owned(),
                        kind: DisclosedPathKind::RelayQuic,
                        reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                        peer_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                        latency: Some(DisclosedLatencyReading::measured(24, 42_000)),
                    }),
                    backups: vec![DisclosedBackupPath {
                        path_id: "p1".to_owned(),
                        kind: DisclosedPathKind::DirectQuic,
                        reporter_leg_carrier: None,
                        peer_leg_carrier: None,
                        state: DisclosedBackupState::Ready,
                        latency: Some(DisclosedLatencyReading::measured(11, 3_000)),
                    }],
                    backup_evidence: DisclosedBackupEvidence::Complete,
                    detail_ref: None,
                }],
                recent_changes: vec![
                    DisclosedHistoryEvent {
                        event_id: "evt-handoff".to_owned(),
                        connection_id: Some("c1".to_owned()),
                        transition: DisclosedTransitionKind::PathChanged,
                        previous_path: Some(DisclosedPathKind::DirectQuic),
                        path: Some(DisclosedPathKind::RelayQuic),
                        carrier: Some(DisclosedRelayLegCarrier::Udp),
                        reason: DisclosedDiagnosticReason::StalePath,
                        replacement_connection_id: None,
                        repeat_count: 1,
                        elapsed_ms: 180_000,
                    },
                    DisclosedHistoryEvent {
                        event_id: "evt-backup".to_owned(),
                        connection_id: Some("c1".to_owned()),
                        transition: DisclosedTransitionKind::BackupReady,
                        previous_path: None,
                        path: Some(DisclosedPathKind::RelayQuic),
                        carrier: Some(DisclosedRelayLegCarrier::Udp),
                        reason: DisclosedDiagnosticReason::None,
                        replacement_connection_id: None,
                        repeat_count: 1,
                        elapsed_ms: 300_000,
                    },
                ],
                history_truncated: false,
            }],
            history_gap: true,
        }],
    });
    let snap = w.network_map.snapshot().clone();
    if let Some(map) = w
        .network_map
        .window_mut(&crate::network_map::MapTarget::InPlace)
    {
        map.select(
            crate::network_map::model::MapSelection::ReportedConnection {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: IPHONE_FP.to_owned(),
                connection_id: "c1".to_owned(),
            },
            &snap,
        );
        map.select_remote_history_event("evt-handoff".to_owned());
    }
}

fn pose_network_map_remote_details_revealed(w: &mut Window) {
    use shaman_protocol::{
        DisclosedAddress, DisclosedAddressKind, DisclosedAddressSource, DisclosedBackupEvidence,
        DisclosedBackupPathDetail, DisclosedBackupState, DisclosedConnectionDetail,
        DisclosedConnectionState, DisclosedDirection, DisclosedInterface, DisclosedInterfaceKind,
        DisclosedLatencyState, DisclosedObservationKind, DisclosedOptionalObservation,
        DisclosedPathDetail, DisclosedPathKind, DisclosedRelayLegCarrier,
    };

    const STUDIO_FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const IPHONE_FP: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    pose_network_map_remote_handoff(w);
    w.network_map
        .pose_remote_connection_detail(DisclosedConnectionDetail {
            reporter_fingerprint: STUDIO_FP.to_owned(),
            reporter_name: Some("Studio".to_owned()),
            direction: DisclosedDirection::Incoming,
            peer_fingerprint: IPHONE_FP.to_owned(),
            peer_name: "iPhone".to_owned(),
            connection_id: "remote-conn-1".to_owned(),
            state: DisclosedConnectionState::Active,
            primary: Some(DisclosedPathDetail {
                path_id: "relay-1".to_owned(),
                kind: DisclosedPathKind::RelayQuic,
                reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                peer_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                last_response_age_ms: Some(1_800),
                latency_state: DisclosedLatencyState::Measured,
                latency_ms: Some(28),
            }),
            backups: vec![DisclosedBackupPathDetail {
                path_id: "direct-1".to_owned(),
                kind: DisclosedPathKind::DirectQuic,
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
                state: DisclosedBackupState::AwaitingValidation,
                last_validation_age_ms: None,
                latency_state: DisclosedLatencyState::AwaitingMeasurement,
                latency_ms: None,
            }],
            backup_evidence: DisclosedBackupEvidence::Complete,
            addresses: vec![DisclosedAddress {
                kind: DisclosedAddressKind::Relay,
                value: "https://relay.shaman.example".to_owned(),
                source: DisclosedAddressSource::OfferedWay,
            }],
            interfaces: vec![DisclosedInterface {
                interface_name: Some("en0".to_owned()),
                interface_index: Some(4),
                kind: DisclosedInterfaceKind::Wifi,
                detail: Some("802.11 wireless".to_owned()),
            }],
            observations: vec![DisclosedOptionalObservation {
                kind: DisclosedObservationKind::LocalDiscovery,
                attribution: "Reported by Studio · Local discovery".to_owned(),
                value: "Observed passively on 1 local interface".to_owned(),
            }],
            next_detail_ref: None,
        });
}

fn pose_network_map_evidence_inspector(w: &mut Window, revealed: bool) {
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, ConnectivityTransitionKind,
        LiveConnectionRecord, LocalConnectivitySnapshot, LocalDiscoveryAssociation,
        LocalDiscoveryInterfaceGroup, LocalDiscoveryInterfaceKind, LocalDiscoverySnapshot,
        LocalDiscoveryStanding, MissingConnectionEvidence, PathInstance, PathLatencyReading,
        PathLossReading, RedactedHistoryEntry, RelayLegCarrier, RemoteAttemptDetail,
        RemoteConnectivitySnapshot, RemoteDiagnosticReason, ServingPathKind,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    pose_network_map_connections(w, crate::network_map::model::MapPresentation::Graph, true);

    let mut primary = PathInstance::new("path-out-evidence-1", ServingPathKind::RelayQuic);
    primary.this_device_carrier = Some(RelayLegCarrier::Udp);
    primary.remote_carrier = Some(RelayLegCarrier::WebSocket);
    primary.last_response_age_ms = Some(4_000);
    primary.latency = PathLatencyReading::Measured {
        smoothed_ms: 26,
        sample_age_ms: 3_000,
    };
    primary.loss = PathLossReading::Measured {
        lost_packets: 1,
        eligible_sent_packets: 200,
    };

    w.settings
        .serving
        .set_local_discovery_for_test(LocalDiscoverySnapshot {
            standing: LocalDiscoveryStanding::Active,
            browse_generation: 1,
            groups: vec![LocalDiscoveryInterfaceGroup {
                interface_index: 4,
                interface_name: "en0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                interface_description: Some("Ethernet".to_owned()),
                wifi_name: None,
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 5_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: STUDIO_FP.to_owned(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 5_000,
                    expires_in_ms: 55_000,
                }],
            }],
            ..LocalDiscoverySnapshot::default()
        });
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 12,
        connections: vec![LiveConnectionRecord {
            connection_id: "conn-out-1".to_owned(),
            correlation_id: None,
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: STUDIO_FP.to_owned(),
            remote_alias: Some("Studio".to_owned()),
            peer_id: None,
            primary: Some(primary),
            backups: Vec::new(),
            backup_evidence: BackupEvidence::Incomplete,
            work_state: ConnectionWorkState::CarryingWork,
            subscriptions: Vec::new(),
            missing_evidence: vec![MissingConnectionEvidence::RemoteRelayCarrier],
        }],
        remotes: vec![RemoteConnectivitySnapshot {
            remote: "Studio".to_owned(),
            attempts: vec![RemoteAttemptDetail {
                label: "Direct QUIC attempt".to_owned(),
            }],
            way_checks: Vec::new(),
            last_check_age_ms: Some(45_000),
            udp_suppressed: true,
            diagnostic_reason: Some(RemoteDiagnosticReason::UdpDidNotAnswer),
            history: vec![RedactedHistoryEntry {
                sequence: 1,
                remote_slot: 1,
                connection_id: Some("conn-out-1".to_owned()),
                connection_slot: Some(1),
                direction: Some(ConnectionDirection::Outgoing),
                transition: ConnectivityTransitionKind::Fallback,
                previous_path: Some(ServingPathKind::DirectQuic),
                path: Some(ServingPathKind::RelayQuic),
                reason: RemoteDiagnosticReason::UdpDidNotAnswer,
                repeat_count: 1,
                elapsed_ms: 14_000,
                ..Default::default()
            }],
            ..RemoteConnectivitySnapshot::default()
        }],
        incoming_history: Vec::new(),
        ..Default::default()
    });

    w.network_map.pose_network_details_revealed(revealed);
}

fn pose_network_map_tailscale_match(w: &mut Window) {
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, LiveConnectionRecord,
        LocalConnectivitySnapshot, MissingConnectionEvidence, PathInstance, RelayLegCarrier,
        ServingPathKind, TailscaleAddressMatch, TailscaleStatusStanding,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    pose_network_map_connections(w, crate::network_map::model::MapPresentation::Graph, true);
    let mut direct_primary = PathInstance::new("path-out-ts-1", ServingPathKind::DirectQuic);
    direct_primary.last_response_age_ms = Some(1_200);
    direct_primary.tailscale_match = Some(TailscaleAddressMatch {
        sample_age_ms: 3_000,
        relay_local_leg_only: false,
        ..Default::default()
    });
    let mut relay_primary = PathInstance::new("path-out-ts-2", ServingPathKind::RelayQuic);
    relay_primary.this_device_carrier = Some(RelayLegCarrier::Udp);
    relay_primary.last_response_age_ms = Some(2_400);
    relay_primary.tailscale_match = Some(TailscaleAddressMatch {
        sample_age_ms: 3_000,
        relay_local_leg_only: true,
        ..Default::default()
    });
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 30,
        connections: vec![
            LiveConnectionRecord {
                connection_id: "conn-out-ts-direct".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(direct_primary),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            },
            LiveConnectionRecord {
                connection_id: "conn-out-ts-relay".to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: STUDIO_FP.to_owned(),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(relay_primary),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::Idle,
                subscriptions: Vec::new(),
                missing_evidence: vec![MissingConnectionEvidence::RemoteRelayCarrier],
            },
        ],
        tailscale_status: TailscaleStatusStanding::Available,
        tailscale_sample_age_ms: Some(3_000),
        ..Default::default()
    });
    let snap = w.network_map.snapshot().clone();
    if let Some(map) = w
        .network_map
        .window_mut(&crate::network_map::MapTarget::InPlace)
    {
        map.select(
            crate::network_map::model::MapSelection::Connection {
                fingerprint: STUDIO_FP.to_owned(),
                direction: ConnectionDirection::Outgoing,
                pairing_key: "Studio".to_owned(),
                connection_id: "conn-out-ts-direct".to_owned(),
            },
            &snap,
        );
    }
}

fn pose_network_map_tailscale_denied(w: &mut Window) {
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, LiveConnectionRecord,
        LocalConnectivitySnapshot, PathInstance, ServingPathKind, TailscaleStatusStanding,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    pose_network_map_connections(w, crate::network_map::model::MapPresentation::Graph, true);
    let mut direct_primary = PathInstance::new("path-out-denied-1", ServingPathKind::DirectQuic);
    direct_primary.last_response_age_ms = Some(900);
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 31,
        connections: vec![LiveConnectionRecord {
            connection_id: "conn-out-denied".to_owned(),
            correlation_id: None,
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: STUDIO_FP.to_owned(),
            remote_alias: Some("Studio".to_owned()),
            peer_id: None,
            primary: Some(direct_primary),
            backups: Vec::new(),
            backup_evidence: BackupEvidence::Complete,
            work_state: ConnectionWorkState::CarryingWork,
            subscriptions: Vec::new(),
            missing_evidence: Vec::new(),
        }],
        tailscale_status: TailscaleStatusStanding::Denied,
        tailscale_sample_age_ms: None,
        ..Default::default()
    });
    let snap = w.network_map.snapshot().clone();
    if let Some(map) = w
        .network_map
        .window_mut(&crate::network_map::MapTarget::InPlace)
    {
        map.select(
            crate::network_map::model::MapSelection::Connection {
                fingerprint: STUDIO_FP.to_owned(),
                direction: ConnectionDirection::Outgoing,
                pairing_key: "Studio".to_owned(),
                connection_id: "conn-out-denied".to_owned(),
            },
            &snap,
        );
    }
}

fn pose_network_map_reconciled(w: &mut Window) {
    use shaman_protocol::{
        DisclosedBackupEvidence, DisclosedBackupPath, DisclosedBackupState, DisclosedConnection,
        DisclosedConnectionState, DisclosedConnectivity, DisclosedDirection, DisclosedPath,
        DisclosedPathKind, DisclosedRelationship, DisclosedRelayLegCarrier,
        RemoteNetworkTopologySnapshot, RemoteTopologyReport, ReporterCoverage,
        ReporterCoverageState,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";
    const MINI_FP: &str = "bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000aaaa1111";
    const LAB_FP: &str = "cccc3333dddd4444eeee5555ffff66667777888899990000aaaa1111bbbb2222";
    const LEGACY_FP: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const NEWER_FP: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    const IDLE_FP: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    const STALE_FP: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const CORR_ID: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";

    pose_network_map_remote_topology(w, crate::network_map::model::MapPresentation::Graph, false);
    w.land_remote_topology_snapshot(RemoteNetworkTopologySnapshot {
        server_epoch: 1,
        revision: 3,
        coverage: vec![
            ReporterCoverage {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: true,
                last_progress_age_ms: Some(2_000),
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: MINI_FP.to_owned(),
                reporter_name: "Mini".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(6_000),
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: LAB_FP.to_owned(),
                reporter_name: "Lab".to_owned(),
                state: ReporterCoverageState::AccessRestricted,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: LEGACY_FP.to_owned(),
                reporter_name: "Legacy".to_owned(),
                state: ReporterCoverageState::ReporterNeedsUpdate,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: NEWER_FP.to_owned(),
                reporter_name: "Newer".to_owned(),
                state: ReporterCoverageState::LocalNeedsUpdate,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: IDLE_FP.to_owned(),
                reporter_name: "IdleBox".to_owned(),
                state: ReporterCoverageState::NoExistingConnection,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: STALE_FP.to_owned(),
                reporter_name: "StaleBox".to_owned(),
                state: ReporterCoverageState::Stale,
                disclosed_relationship_count: 0,
                stale: true,
                delayed: false,
                last_progress_age_ms: Some(35_000),
                expires_in_ms: Some(25_000),
            },
        ],
        reports: vec![
            RemoteTopologyReport {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                reporter_name: "Studio".to_owned(),
                stale: false,
                delayed: true,
                last_progress_age_ms: Some(2_000),
                history_gap: false,
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Outgoing,
                    peer_fingerprint: MINI_FP.to_owned(),
                    peer_name: "Mini".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: vec![DisclosedConnection {
                        connection_id: "c1".to_owned(),
                        correlation_id: Some(CORR_ID.to_owned()),
                        state: DisclosedConnectionState::Active,
                        primary: Some(DisclosedPath {
                            path_id: "p1".to_owned(),
                            kind: DisclosedPathKind::DirectQuic,
                            reporter_leg_carrier: None,
                            peer_leg_carrier: None,
                            latency: None,
                        }),
                        backups: vec![DisclosedBackupPath {
                            path_id: "p2".to_owned(),
                            kind: DisclosedPathKind::RelayQuic,
                            reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                            peer_leg_carrier: None,
                            state: DisclosedBackupState::Ready,
                            latency: None,
                        }],
                        backup_evidence: DisclosedBackupEvidence::Complete,
                        detail_ref: None,
                    }],
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
            },
            RemoteTopologyReport {
                reporter_fingerprint: MINI_FP.to_owned(),
                reporter_name: "Mini".to_owned(),
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(6_000),
                history_gap: false,
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Incoming,
                    peer_fingerprint: STUDIO_FP.to_owned(),
                    peer_name: "Studio".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: vec![DisclosedConnection {
                        connection_id: "c9".to_owned(),
                        correlation_id: Some(CORR_ID.to_owned()),
                        state: DisclosedConnectionState::Active,
                        primary: Some(DisclosedPath {
                            path_id: "p9".to_owned(),
                            kind: DisclosedPathKind::RelayQuic,
                            reporter_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                            peer_leg_carrier: None,
                            latency: None,
                        }),
                        backups: Vec::new(),
                        backup_evidence: DisclosedBackupEvidence::Complete,
                        detail_ref: None,
                    }],
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
            },
        ],
    });
    let snap = w.network_map.snapshot().clone();
    if let Some(map) = w
        .network_map
        .window_mut(&crate::network_map::MapTarget::InPlace)
    {
        map.select(
            crate::network_map::model::MapSelection::ReportedConnection {
                reporter_fingerprint: STUDIO_FP.to_owned(),
                direction: DisclosedDirection::Outgoing,
                peer_fingerprint: MINI_FP.to_owned(),
                connection_id: "c1".to_owned(),
            },
            &snap,
        );
    }
}

fn pose_network_map_tailscale_route_scene(
    w: &mut Window,
    revision: u64,
    connection_id: &str,
    path_id: &str,
    ts_match: shaman_protocol::TailscaleAddressMatch,
) {
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, LiveConnectionRecord,
        LocalConnectivitySnapshot, PathInstance, ServingPathKind, TailscaleStatusStanding,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    pose_network_map_connections(w, crate::network_map::model::MapPresentation::Graph, true);
    let mut direct_primary = PathInstance::new(path_id, ServingPathKind::DirectQuic);
    direct_primary.last_response_age_ms = Some(1_100);
    let sample_age_ms = ts_match.sample_age_ms;
    direct_primary.tailscale_match = Some(ts_match);
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision,
        connections: vec![LiveConnectionRecord {
            connection_id: connection_id.to_owned(),
            correlation_id: None,
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: STUDIO_FP.to_owned(),
            remote_alias: Some("Studio".to_owned()),
            peer_id: None,
            primary: Some(direct_primary),
            backups: Vec::new(),
            backup_evidence: BackupEvidence::Complete,
            work_state: ConnectionWorkState::CarryingWork,
            subscriptions: Vec::new(),
            missing_evidence: Vec::new(),
        }],
        tailscale_status: TailscaleStatusStanding::Available,
        tailscale_sample_age_ms: Some(sample_age_ms),
        ..Default::default()
    });
    let snap = w.network_map.snapshot().clone();
    if let Some(map) = w
        .network_map
        .window_mut(&crate::network_map::MapTarget::InPlace)
    {
        map.select(
            crate::network_map::model::MapSelection::Connection {
                fingerprint: STUDIO_FP.to_owned(),
                direction: ConnectionDirection::Outgoing,
                pairing_key: "Studio".to_owned(),
                connection_id: connection_id.to_owned(),
            },
            &snap,
        );
    }
}

fn pose_network_map_tailscale_likely(w: &mut Window) {
    use shaman_protocol::{
        TailscaleAddressMatch, TailscaleAttribution, TailscalePeerCarrier, TailscaleRouteKind,
    };

    pose_network_map_tailscale_route_scene(
        w,
        32,
        "conn-out-ts-likely",
        "path-out-ts-likely-1",
        TailscaleAddressMatch {
            sample_age_ms: 3_000,
            relay_local_leg_only: false,
            attribution: TailscaleAttribution::LikelyViaTailscale,
            route_kind: TailscaleRouteKind::DirectPeer,
            peer_carrier: TailscalePeerCarrier::Derp,
        },
    );
}

fn pose_network_map_tailscale_subnet_router(w: &mut Window) {
    use shaman_protocol::{
        TailscaleAddressMatch, TailscaleAttribution, TailscalePeerCarrier, TailscaleRouteKind,
    };

    pose_network_map_tailscale_route_scene(
        w,
        33,
        "conn-out-ts-subnet",
        "path-out-ts-subnet-1",
        TailscaleAddressMatch {
            sample_age_ms: 4_000,
            relay_local_leg_only: false,
            attribution: TailscaleAttribution::LikelyViaTailscale,
            route_kind: TailscaleRouteKind::SubnetRouter,
            peer_carrier: TailscalePeerCarrier::Direct,
        },
    );
}

fn pose_network_map_tailscale_exit_node(w: &mut Window) {
    use shaman_protocol::{
        TailscaleAddressMatch, TailscaleAttribution, TailscalePeerCarrier, TailscaleRouteKind,
    };

    pose_network_map_tailscale_route_scene(
        w,
        34,
        "conn-out-ts-exit",
        "path-out-ts-exit-1",
        TailscaleAddressMatch {
            sample_age_ms: 5_000,
            relay_local_leg_only: false,
            attribution: TailscaleAttribution::LikelyViaTailscale,
            route_kind: TailscaleRouteKind::ExitNode,
            peer_carrier: TailscalePeerCarrier::PeerRelay,
        },
    );
}

pub(crate) fn pose_network_map_crowded(
    w: &mut Window,
    machine_count: usize,
    presentation: crate::network_map::model::MapPresentation,
) {
    use shaman_protocol::{
        BackupEvidence, BackupPathObservation, BackupPathState, ConnectionDirection,
        ConnectionWorkState, LiveConnectionRecord, LocalConnectivitySnapshot, PathInstance,
        PathLatencyReading, PathLossReading, Peer, PeerGrantPreset, RelayLegCarrier, Remote,
        RemoteStatus, ServingPathKind, StatedGrant, Way,
    };

    const STUDIO_FP: &str = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66667777888899990000";

    attached(w, Platform::current());
    w.settings.serving.reset_passive_connectivity();
    w.network_map.clear_selected_connection_continuity();
    w.model
        .know_own_fingerprint("0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff");

    let mut remotes = Vec::with_capacity(machine_count);
    let mut peers = Vec::new();
    let mut connections = Vec::new();

    // Machine 0 is always Studio with outgoing connections A (direct + validated relay backup)
    // and B (direct) plus an idle reverse pairing so crowded tests and scenes can locate Studio
    // and follow A through promotion while B stays direct and the reverse pairing stays idle (#1284).
    let mut studio = Remote {
        edit_revision: Default::default(),
        name: "Studio".to_owned(),
        fingerprint: STUDIO_FP.to_owned(),
        ways: vec![
            Way::Direct("192.168.1.40:7443".parse().unwrap()),
            Way::Relay("relay.shaman.example".to_owned()),
        ],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    studio.hear_grant(Some(PeerGrantPreset::Operate.grant()));
    remotes.push(studio);
    peers.push(Peer {
        id: "peer-studio-idle".to_owned(),
        fingerprint: STUDIO_FP.to_owned(),
        name: "Studio".to_owned(),
        behind: false,
        connected: false,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        paired_at: None,
        last_seen_at: None,
        grant: StatedGrant::from(PeerGrantPreset::Operate.grant()),
        identity: None,
        network_sharing: Default::default(),
    });

    connections.push(LiveConnectionRecord {
        connection_id: "A".to_owned(),
        correlation_id: None,
        direction: ConnectionDirection::Outgoing,
        peer_fingerprint: STUDIO_FP.to_owned(),
        remote_alias: Some("Studio".to_owned()),
        peer_id: None,
        primary: Some(PathInstance {
            path_id: "studio-a-direct".to_owned(),
            kind: ServingPathKind::DirectQuic,
            this_device_carrier: None,
            remote_carrier: None,
            last_response_age_ms: Some(2_000),
            latency: PathLatencyReading::Measured {
                smoothed_ms: 14,
                sample_age_ms: 2_000,
            },
            loss: PathLossReading::Unavailable,
            traffic_counters: None,
            tailscale_match: None,
        }),
        backups: vec![BackupPathObservation {
            path_id: "studio-a-relay-backup".to_owned(),
            kind: ServingPathKind::RelayQuic,
            this_device_carrier: Some(RelayLegCarrier::Udp),
            remote_carrier: Some(RelayLegCarrier::Udp),
            state: BackupPathState::Ready,
            last_validation_age_ms: Some(5_000),
            latency: PathLatencyReading::Measured {
                smoothed_ms: 52,
                sample_age_ms: 5_000,
            },
        }],
        backup_evidence: BackupEvidence::Complete,
        work_state: ConnectionWorkState::CarryingWork,
        subscriptions: Vec::new(),
        missing_evidence: Vec::new(),
    });
    connections.push(LiveConnectionRecord {
        connection_id: "B".to_owned(),
        correlation_id: None,
        direction: ConnectionDirection::Outgoing,
        peer_fingerprint: STUDIO_FP.to_owned(),
        remote_alias: Some("Studio".to_owned()),
        peer_id: None,
        primary: Some(PathInstance {
            path_id: "studio-b-direct".to_owned(),
            kind: ServingPathKind::DirectQuic,
            this_device_carrier: None,
            remote_carrier: None,
            last_response_age_ms: Some(3_000),
            latency: PathLatencyReading::Measured {
                smoothed_ms: 16,
                sample_age_ms: 3_000,
            },
            loss: PathLossReading::Unavailable,
            traffic_counters: None,
            tailscale_match: None,
        }),
        backups: Vec::new(),
        backup_evidence: BackupEvidence::Complete,
        work_state: ConnectionWorkState::CarryingWork,
        subscriptions: Vec::new(),
        missing_evidence: Vec::new(),
    });

    for idx in 1..machine_count {
        let fp = format!("{idx:064x}");
        let name = match idx {
            1 => "Forge".to_owned(),
            2 => "Mini".to_owned(),
            3 => "Lab".to_owned(),
            4 => "Workstation".to_owned(),
            _ => format!("Node-{idx:03}"),
        };
        let mut remote = Remote {
            edit_revision: Default::default(),
            name: name.clone(),
            fingerprint: fp.clone(),
            ways: vec![Way::Direct(
                format!("192.168.1.{}:7443", (idx % 200) + 20)
                    .parse()
                    .unwrap(),
            )],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        };
        if idx % 7 == 0 {
            remote.hear_grant(Some(shaman_protocol::PeerGrant::new(
                [],
                shaman_protocol::PostureCeiling::Unrestricted,
            )));
        } else {
            remote.hear_grant(Some(PeerGrantPreset::Operate.grant()));
        }
        remotes.push(remote);

        if idx % 4 == 0 {
            // Idle pairing (no live connections).
            continue;
        }

        // Give selected machines multiple parallel connections + backups so
        // per-direction aggregation is exercised at 26 and 100 machines.
        let parallel = if idx % 3 == 1 { 3 } else { 1 };
        for c_idx in 0..parallel {
            let is_relay = idx % 5 == 0 && c_idx == 0;
            let has_backup = idx % 3 == 1 && c_idx < 2;
            connections.push(LiveConnectionRecord {
                connection_id: format!("c-{idx}-{c_idx}"),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: fp.clone(),
                remote_alias: Some(name.clone()),
                peer_id: None,
                primary: Some(PathInstance {
                    path_id: format!("p-{idx}-{c_idx}"),
                    kind: if is_relay {
                        ServingPathKind::RelayQuic
                    } else {
                        ServingPathKind::DirectQuic
                    },
                    this_device_carrier: is_relay.then_some(RelayLegCarrier::Udp),
                    remote_carrier: is_relay.then_some(RelayLegCarrier::Udp),
                    last_response_age_ms: Some(3_000),
                    latency: PathLatencyReading::Measured {
                        smoothed_ms: if is_relay { 48 } else { 12 + (idx as u64 % 15) },
                        sample_age_ms: 3_000,
                    },
                    loss: PathLossReading::Unavailable,
                    traffic_counters: None,
                    tailscale_match: None,
                }),
                backups: if has_backup {
                    vec![BackupPathObservation {
                        path_id: format!("b-{idx}-{c_idx}"),
                        kind: ServingPathKind::RelayQuic,
                        this_device_carrier: Some(RelayLegCarrier::Udp),
                        remote_carrier: Some(RelayLegCarrier::Udp),
                        state: BackupPathState::Ready,
                        last_validation_age_ms: Some(9_000),
                        latency: PathLatencyReading::Measured {
                            smoothed_ms: 54,
                            sample_age_ms: 9_000,
                        },
                    }]
                } else {
                    Vec::new()
                },
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            });
        }
    }

    fixtures::remotes(w, remotes);
    fixtures::peers(w, peers);
    w.land_local_connectivity_snapshot(LocalConnectivitySnapshot {
        server_epoch: 1,
        revision: 1,
        connections,
        ..Default::default()
    });
    w.pose_network_map(
        crate::network_map::model::MapSelection::Connection {
            fingerprint: STUDIO_FP.to_owned(),
            direction: ConnectionDirection::Outgoing,
            pairing_key: "Studio".to_owned(),
            connection_id: "A".to_owned(),
        },
        presentation,
    );
}

fn pose_serving(w: &mut Window, listener: Option<shaman_protocol::ListenerState>, starting: bool) {
    use shaman_client_model::{events::ManagedEvent, identity_step::RequestingOverlay};
    access::pose_relays(w, false, false);
    let running = listener.is_some();
    let _ = w.model.apply(fixtures::settings_snapshot_event(|snapshot| {
        snapshot.settings.server.description = "Desk".into();
        snapshot.settings.serving.enabled = running;
        snapshot.settings.serving.bind_address = "192.168.1.5".parse().unwrap();
        snapshot.settings.serving.port = 8443;
    }));
    for event in [
        ManagedEvent::ServingListener(listener.unwrap_or_default(), running),
        ManagedEvent::Peers(vec![]),
        ManagedEvent::Remotes(vec![]),
        fixtures::identity_standing(),
    ] {
        let _ = w.model.apply(ClientEvent::Lifecycle {
            event: Box::new(event),
            moment: std::time::Instant::now(),
        });
    }
    if !running {
        w.model.review_serving(RequestingOverlay::Settings);
        if starting {
            let _ = w.model.confirm_identity_step();
        }
    }
}

fn pose_offer(w: &mut Window, scene: &str) {
    use shaman_client_model::events::ManagedEvent;
    use shaman_protocol::{InviteSources, ListenerState};
    fixtures::peers(w, vec![]);
    invite_verification(
        w,
        if scene == "no-way" {
            InvitePose::Wsl
        } else if scene == "existing" {
            InvitePose::Replacement
        } else {
            InvitePose::Verified
        },
    );
    let address = "192.0.2.1:8443".parse().unwrap();
    let mut deliver = |event| {
        let _ = w.model.apply(ClientEvent::Lifecycle {
            event: Box::new(event),
            moment: std::time::Instant::now(),
        });
    };
    deliver(ManagedEvent::ServingListener(
        ListenerState::Open { address },
        true,
    ));
    deliver(ManagedEvent::ServingDirectAddresses(InviteSources {
        addresses: if matches!(scene, "no-way" | "overflow") {
            vec![]
        } else {
            vec![address]
        },
        scan_overflow: scene == "overflow",
        ..Default::default()
    }));
    if scene == "existing" {
        let mut peer = access::paired_peers(shaman_protocol::SessionTimestamp::now()).remove(0);
        peer.fingerprint = "42".repeat(32);
        peer.grant =
            shaman_protocol::PeerGrant::new([], shaman_protocol::PostureCeiling::Ask).into();
        deliver(ManagedEvent::Peers(vec![peer]));
    }
    if matches!(scene, "changed" | "waiting") {
        w.model.toggle_offer();
    }
    if scene == "changed" {
        let _ = w.model.apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::ServingListener(ListenerState::Off, false)),
            moment: std::time::Instant::now(),
        });
    }
    if scene == "waiting" {
        let id = w.model.pair_draft().unwrap().reference();
        w.model.show_pairing_progress();
        let saved = shaman_protocol::InviteCompletion::Saved(fixtures::granting(
            "studio",
            shaman_protocol::PeerGrantPreset::Operate.grant(),
        ));
        w.model.finish_pairing(id, Ok(&saved));
    }
}

fn invite_completion(w: &mut Window, confirmed: bool) {
    invite_verification(w, InvitePose::Verified);
    let id = w.model.pair_draft().unwrap().reference();
    w.model.show_pairing_progress();
    let unsaved = shaman_protocol::InviteCompletion::RetrySaving(fixtures::granting(
        "studio",
        shaman_protocol::PeerGrantPreset::Operate.grant(),
    ));
    let uncertain = shaman_protocol::SessionError::new(
        shaman_protocol::SessionErrorCode::PairingOutcomeUnknown,
        shaman_client_model::invite::UNCERTAIN,
    );
    w.model.finish_pairing(
        id,
        if confirmed {
            Ok(&unsaved)
        } else {
            Err(&uncertain)
        },
    );
}

enum InvitePose {
    Wsl,
    Checking,
    Verified,
    Replacement,
    Refused,
}
fn invite_verification(w: &mut Window, result: InvitePose) {
    use shaman_client_model::invite::{ReviewLease, VerificationAnswer, Verified};
    struct Scene;
    impl ReviewLease for Scene {}
    working(w, w.platform);
    fixtures::remotes(w, vec![]);
    if matches!(result, InvitePose::Wsl) {
        w.model.review_raw(&crate::invite::example_with_ways(vec![
            shaman_protocol::Way::Wsl { port: 0x5348_0042 },
        ]));
    } else {
        w.model.review_raw(&crate::invite::example());
    }
    w.present_invite();
    if matches!(result, InvitePose::Checking) {
        w.model.verify_draft().unwrap();
    } else {
        let replacement = matches!(result, InvitePose::Replacement);
        let mut previous = vec![];
        let mut grant = shaman_protocol::PeerGrantPreset::Operate.grant();
        if replacement {
            let mut old = fixtures::granting("studio", grant);
            old.fingerprint = "42".repeat(32);
            previous.push(old);
            grant = shaman_protocol::PeerGrant::new([], shaman_protocol::PostureCeiling::Ask);
        }
        if replacement {
            fixtures::remotes(w, previous.clone());
        }
        let ask = w.model.verify_draft().unwrap();
        let answer = if !matches!(result, InvitePose::Refused) {
            Ok(Verified {
                review: shaman_protocol::InviteVerification {
                    reference: uuid::Uuid::nil(),
                    previous,
                    replaces_offer: replacement,
                    terms: shaman_protocol::PreparedInvite {
                        hostname: "studio".into(),
                        fingerprint: "42".repeat(32),
                        grant: grant.into(),
                        serving_share: Some(false),
                        supports_network_sharing_review: true,
                        retained_identity: replacement,
                        existing_local_share: replacement.then_some(false),
                        initial_local_share: !replacement,
                    },
                },
                lease: std::sync::Arc::new(Scene),
            })
        } else {
            Err("The machine does not match this invite.".into())
        };
        w.model
            .receive_verification(VerificationAnswer::Prepared(ask.id, Box::new(answer)));
    }
}

fn pose_invite_addresses(w: &mut Window, editing: bool) {
    use shaman_client_model::events::ManagedEvent;
    pose_invite_ways(w, "ways");
    let name = "edge.example:443 (udp 444)";
    let extras = w.model.invite_extras_mut().unwrap();
    for entry in [name, "198.51.100.10:8443", "[2001:db8::1]:443 (udp 443)"] {
        extras.save_endpoint(None, entry).unwrap();
    }
    if editing {
        let _ = w.model.apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::ServingListener(
                shaman_protocol::ListenerState::Open {
                    address: "192.168.1.5:9443".parse().unwrap(),
                },
                true,
            )),
            moment: std::time::Instant::now(),
        });
        w.settings.serving.editing_address = Some(name.into());
        *w.settings.list_input_mut("invite-address") = rune::TextEdit::new("host:0");
        w.settings.serving.address_error = w
            .model
            .invite_extras_mut()
            .unwrap()
            .save_endpoint(Some(name), "host:0")
            .err();
    }
}
fn pose_handoff(w: &mut Window, phone: Option<String>) {
    pose_invite_ways(w, "ways");
    if phone.is_some() {
        w.model.invite_way_command(
            shaman_client_model::commands::SemanticCommandId::ServeInvitePhone,
            None,
        );
    }
    let review = w.model.invite_ways().unwrap().request.unwrap();
    let (id, request) = w.model.start_issuance(&review, w.invite_now()).unwrap();
    let expires_at = w.invite_now() + std::time::Duration::from_secs(600);
    w.model.finish_issuance(
        id,
        Ok(shaman_protocol::IssuedInvite {
            direct: vec![],
            serial: 1,
            invite: phone.unwrap_or_else(|| "example-invite".into()).into(),
            ways: request.ways,
            expires_at,
        }),
    );
}

fn pose_interactive_sender(w: &mut Window, active: bool) {
    use shaman_client_model::interactive::{Attempt, Start};
    pose_invite_ways(w, "ways");
    let mut settings = w.model.settings().clone();
    settings.interactive_pairing = true;
    let _ = w.model.apply(fixtures::settings_event(|s| *s = settings));
    let request = w.model.invite_ways().unwrap().request.unwrap();
    let now = w.invite_now();
    let id = uuid::Uuid::new_v4();
    assert!(w.model.track_issuance(id, &request));
    assert!(w.model.finish_issuance(
        id,
        Ok(shaman_protocol::IssuedInvite {
            direct: vec![],
            serial: 1,
            invite: "example-invite".into(),
            ways: request.ways,
            expires_at: now + std::time::Duration::from_secs(600),
        })
    ));
    if active {
        let request = w.model.send_interactively(1, now).unwrap();
        w.interactive = Some(Attempt::opening(&Start::Send(request), Some(1)));
    }
}

fn pose_interactive_receiver(w: &mut Window, active: bool) {
    use shaman_client_model::interactive::{Attempt, Start};
    use shaman_protocol::{RelayMachine, RelayMachines, RelayMachinesAnswer};
    working(w, w.platform);
    let _ = w
        .model
        .apply(fixtures::settings_event(|s| s.interactive_pairing = true));
    fixtures::peers(w, vec![]);
    fixtures::remotes(w, vec![]);
    let _ = w.model.apply(ClientEvent::Lifecycle {
        event: Box::new(fixtures::identity_standing()),
        moment: std::time::Instant::now(),
    });
    crate::invite::pose_discovery(w, false);
    let pin = "42".repeat(32);
    let address = "https://office.example";
    w.model.discovery.answered(
        w.model.discovery.request().unwrap(),
        RelayMachines {
            address: address.into(),
            answer: RelayMachinesAnswer::Listed {
                machines: vec![RelayMachine {
                    fingerprint: pin.clone(),
                    hostname: "Studio".into(),
                    waiting: true,
                    remote: None,
                }],
                cut_short: false,
            },
        },
    );
    if active {
        let request = w.model.receive_interactively(&pin, address).unwrap();
        w.interactive = Some(Attempt::opening(&Start::Receive(request), None));
    }
}

fn pose_invite_ways(w: &mut Window, scene: &str) {
    use shaman_client_model::{
        commands::SemanticCommandId, events::ManagedEvent, invite_ways::Source,
    };
    use shaman_protocol::{InviteSources, ListenerState, RelayState};
    let address = "192.168.1.5:8443".parse().unwrap();
    pose_serving(w, Some(ListenerState::Open { address }), false);
    w.settings.preview_scroll_bottom = false;
    w.settings.preview_serving = true;
    let mut listing = w.model.access_reading().relays.clone().unwrap();
    listing.revision += 1;
    match scene {
        "empty" | "wsl" => listing.relays.clear(),
        "unreachable" => {
            listing.relays.truncate(1);
            listing.relays[0].state = RelayState::Unreachable;
        }
        _ => {}
    }
    fixtures::relay_listing(w, listing.clone());
    let network = matches!(scene, "ways" | "expanded" | "lapsed");
    let sources = InviteSources {
        addresses: if network { vec![address] } else { vec![] },
        wsl_port: (network || scene == "wsl").then_some(50100),
        ..Default::default()
    };
    let _ = w.model.apply(ClientEvent::Lifecycle {
        event: Box::new(ManagedEvent::ServingDirectAddresses(sources)),
        moment: std::time::Instant::now(),
    });
    w.model.begin_invite_ways();
    if scene == "lapsed" {
        listing.revision += 1;
        listing.relays[0].state = RelayState::LoginNeeded;
        fixtures::relay_listing(w, listing);
    }
    if scene == "expanded" {
        w.model
            .invite_way_command(SemanticCommandId::SettingsRowOpen, Some(Source::Network));
    }
}

fn pose_exchange(w: &mut Window, name: &str) {
    use shaman_client_model::interactive::{Side, Update};
    use shaman_protocol::interactive_pairing::*;
    let receiving = name.starts_with("interactive-recipient");
    if receiving {
        pose_interactive_receiver(w, true)
    } else {
        pose_interactive_sender(w, true)
    }
    let now = w.exchange_now();
    let a = w.interactive.as_mut().unwrap();
    let selected_relay = "https://office.example".to_owned();
    let remaining_ms = 90_000;
    let update = if receiving {
        let role = InteractivePairingRole::LaptopClient;
        Update::Receiving(if name.ends_with("second") {
            InteractiveLaptopState::ShowingSecondCode {
                role,
                selected_relay,
                remaining_ms,
                l_to_d_code: RedactedInteractiveCode::new("WXYZ-2345"),
            }
        } else {
            InteractiveLaptopState::AwaitingFirstCode {
                role,
                selected_relay,
                remaining_ms,
            }
        })
    } else if matches!(
        name,
        "interactive-uncertain"
            | "interactive-wrong-code"
            | "interactive-sent"
            | "interactive-timed-out"
    ) {
        Update::Sending(InteractiveDesktopState::Closed {
            reason: match name {
                "interactive-wrong-code" => InteractiveDesktopCloseReason::WrongCode,
                "interactive-sent" => InteractiveDesktopCloseReason::Delivered,
                "interactive-timed-out" => InteractiveDesktopCloseReason::TimedOut,
                _ => InteractiveDesktopCloseReason::UncertainDelivery,
            },
        })
    } else {
        Update::Sending(InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay,
            remaining_ms,
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
        })
    };
    a.apply(a.id, update, now);
    if let Side::Receiver(x) = &mut a.side
        && name.ends_with("submitted")
    {
        x.insert_text("K7QF2MXP");
        x.submit_code();
        a.status = "Checking the first code…".into();
    }
    if let Side::Sender(x) = &mut a.side {
        match name {
            "interactive-sender-second" => x.insert_text("WXYZ"),
            "interactive-invalid" => {
                x.insert_text("01");
                x.submit_code();
            }
            "interactive-submitted" => {
                a.status = "Checking the second code before sending the invite…".into();
                x.insert_text("WXYZ2345");
                x.submit_code();
            }
            _ => {}
        }
    }
}
