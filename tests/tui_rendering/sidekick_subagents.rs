//! A Sidekick's Session presents its Subagents as every Session does: the
//! Aside's Section is headed **Subagents** and lists the Subagents the
//! Sidekick spawned, each in two lines, with no entry for the Sessions it
//! began or acted on — which a Server may still name beneath its tree — nor
//! for anything beneath them. Each of those Sessions heads a tree of its own.

use crate::tui_rendering::support::{
    connected_application, deliver_settings, failed_session_snapshot, rendered_application_rows_at,
    workspace_dir,
};
use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman::{
    managed_client::SubagentTreeEvent,
    protocol::{
        ActivityStatus, EffectiveSettings, ModelId, Outlook, PromptId, ProviderId, SessionId,
        SessionReference, SessionTimestamp, SidebarVisibility, SubagentTreeEntry,
        SubagentTreeRevision, SubagentTreeSession, SubagentTreeSnapshot, SubagentTreeTopLevel,
    },
    tui::{Application, ApplicationEvent},
};

/// Wide enough for the main view and the Aside at its launch width.
const WIDTH: u16 = 120;
const HEIGHT: u16 = 30;
/// The launch width of the Aside, rule included.
const ASIDE_WIDTH: u16 = 40;

/// The fixture: a Sidekick's Session with a settled Subagent of its own, and
/// a working Session it began which the Server still names beneath its tree,
/// with a working Subagent of that Session's beneath it.
struct Sidekick {
    top: SessionId,
    survey: SessionId,
    begun: SessionId,
    probe: SessionId,
    root: std::path::PathBuf,
}

impl Sidekick {
    fn new(workspace: &std::path::Path) -> Self {
        Self {
            top: SessionId::new(),
            survey: SessionId::new(),
            begun: SessionId::new(),
            probe: SessionId::new(),
            root: workspace.to_owned(),
        }
    }

    fn snapshot(&self) -> SubagentTreeSnapshot {
        SubagentTreeSnapshot {
            revision: SubagentTreeRevision::INITIAL,
            top_level: SubagentTreeTopLevel {
                own_working_since: None,
                status: Some(ActivityStatus::Completed),
                worked_ms: Some(65_000),
                session_id: self.top,
                title: "Plan the week".to_owned(),
                title_pending: false,
                working_since: None,
                monitoring_since: None,
                needs_intervention: false,
                waiting: Default::default(),
                sidekick: true,
                workspace_path: self.root.join("sidekick"),
                workspace_icon: None,
                provider: Some(ProviderId::new("claude")),
                model: Some(ModelId::new("opus")),
            },
            subagents: vec![
                subagent(
                    self.survey,
                    self.top,
                    ("Explore", "Survey the sessions"),
                    ActivityStatus::Completed,
                ),
                subagent(
                    self.probe,
                    self.begun,
                    ("Probe", "Probe the build"),
                    ActivityStatus::Active,
                ),
            ],
            sessions: vec![SubagentTreeSession {
                subagents_unshown: false,
                unconfirmed: false,
                session_id: self.begun,
                origin: None,
                origin_fingerprint: None,
                unanswered: false,
                title: "Untangle the build".to_owned(),
                subsession: true,
                workspace_path: self.root.join("build"),
                workspace_icon: None,
                provider: None,
                model: Some(ModelId::new("gpt-5.5")),
                status: Some(ActivityStatus::Active),
                worked_ms: None,
                working_since: None,
                monitoring_since: None,
                needs_intervention: false,
                waiting: Default::default(),
                acted_at: SessionTimestamp(1_000),
            }],
        }
    }
}

fn subagent(
    session_id: SessionId,
    parent_session_id: SessionId,
    (name, title): (&str, &str),
    status: ActivityStatus,
) -> SubagentTreeEntry {
    SubagentTreeEntry {
        unanswered: false,
        origin: None,
        origin_fingerprint: None,
        session_id,
        parent_session_id,
        spawn_order: 0,
        name: name.to_owned(),
        title: title.to_owned(),
        model: None,
        status,
        worked_ms: Some(12_000),
        working_since: None,
        monitoring_since: None,
        needs_intervention: false,
        waiting: Default::default(),
    }
}

fn local(session_id: SessionId) -> SessionReference {
    SessionReference::new(Outlook::Local, session_id)
}

/// A client with the Sidekick's Session open and its tree in hand, the Aside
/// shown and the Sidebar kept off the frame.
fn sidekick_open() -> (
    Application,
    Sidekick,
    crate::tui_rendering::support::WorkspaceDir,
) {
    let workspace = workspace_dir();
    let sidekick = Sidekick::new(workspace.path());
    let mut application = connected_application(workspace.path());
    let mut settings = EffectiveSettings::default();
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings.appearance.show_icons = false;
    deliver_settings(&mut application, settings);
    open(&mut application, workspace.path(), sidekick.top);
    application
        .handle_event(ApplicationEvent::SubagentTree {
            through: local(sidekick.top),
            event: SubagentTreeEvent::Snapshot(sidekick.snapshot()),
        })
        .expect("take the sidekick's tree");
    (application, sidekick, workspace)
}

/// Opens the top-level Session `session_id` as the ordinary attach route
/// lands it.
fn open(application: &mut Application, workspace: &std::path::Path, session_id: SessionId) {
    let snapshot = failed_session_snapshot(session_id, PromptId::new(), "Open work", workspace);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("open a session");
}

/// The Aside's own content columns of each rendered row.
fn aside_rows(application: &Application) -> Vec<String> {
    rendered_application_rows_at(application, WIDTH, HEIGHT)
        .iter()
        .map(|row| {
            row.chars()
                .skip(usize::from(WIDTH - ASIDE_WIDTH + 2))
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

#[test]
fn a_sidekicks_tree_is_headed_subagents_and_lists_only_the_subagents_it_spawned() {
    let (application, _, _workspace) = sidekick_open();

    let rows = aside_rows(&application);
    assert_eq!(
        rows[..6],
        [
            "Subagents 1",
            "✓ Plan the week",
            "│ Claude · opus                 1m 5s",
            "└ ✓ Survey the sessions",
            "    Explore                       12s",
            "",
        ],
        "headed and drawn as any session's tree is, two lines an entry, with nothing of \
         the session it began nor of what works beneath that: {rows:#?}"
    );
    let drawn = rows.join("\n");
    assert!(
        !drawn.contains("Untangle the build") && !drawn.contains("Probe the build"),
        "{drawn}"
    );
}

#[test]
fn the_picker_offers_nothing_of_a_session_the_sidekick_began() {
    let (mut application, _, _workspace) = sidekick_open();

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )))
        .expect("press down");

    let text = rendered_application_rows_at(&application, WIDTH, HEIGHT).join("\n");
    assert!(
        !text.contains(": Untangle the build") && !text.contains(": Probe the build"),
        "only the sidekick's own working subagents are the picker's to offer: {text}"
    );
}

#[test]
fn a_session_the_sidekick_began_is_answered_with_a_tree_of_its_own() {
    let (mut application, sidekick, workspace) = sidekick_open();

    open(&mut application, workspace.path(), sidekick.begun);

    assert_eq!(
        aside_rows(&application)[..2],
        ["Subagents", ""],
        "the sidekick's tree does not answer for it, so its own is asked for"
    );
}
