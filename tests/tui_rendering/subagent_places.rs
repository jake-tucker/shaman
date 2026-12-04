//! Where a Subagent works, as the TUI presents it: in the Subagents Section,
//! an entry names its Workspace — preceded by its Remote where it lives on
//! one — only where that differs from its immediate parent's, and an entry
//! on a Remote that does not answer, or on one this Client holds no Pairing
//! with, says so and opens nothing.

use crate::tui_rendering::support::{
    PANDA, buffer_rows, click_mouse, connected_application, deliver_settings,
    failed_session_snapshot, rendered_application_buffer, rendered_application_rows_at,
    text_position, workspace_dir,
};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use shaman::{
    managed_client::{ManagedEvent, SubagentTreeEvent},
    protocol::{
        Activity, ActivityStatus, EffectiveSettings, ModelId, Outlook, PromptId, ProviderId,
        Remote, RemoteStatus, SessionId, SessionReference, SessionSnapshot, SessionStatus,
        SidebarVisibility, SubagentTreeEntry, SubagentTreeRevision, SubagentTreeSnapshot,
        SubagentTreeTopLevel, TurnStatus,
    },
    tui::{Application, ApplicationEvent, ApplicationTransition},
};
use shaman_icons::{FOLDER, MONITOR};
use std::path::{Path, PathBuf};

const WIDTH: u16 = 120;
const HEIGHT: u16 = 30;
/// The launch width of the Aside, rule included.
const ASIDE_WIDTH: u16 = 40;

/// The name the tree's Server gives the Remote its remote Subagents live on.
const TREE_NAME: &str = "workstation";
/// That Remote's key, by which this Client knows it as [`OUR_NAME`].
const KEY: &str = "workstation-key";
/// The name this Client knows that Remote by.
const OUR_NAME: &str = "studio";

fn entry(
    session_id: SessionId,
    parent_session_id: SessionId,
    spawn_order: u32,
    (name, title): (&str, &str),
    workspace_path: &Path,
) -> SubagentTreeEntry {
    SubagentTreeEntry {
        unanswered: false,
        origin: None,
        origin_fingerprint: None,
        session_id,
        parent_session_id,
        spawn_order,
        name: name.to_owned(),
        title: title.to_owned(),
        model: None,
        status: ActivityStatus::Completed,
        worked_ms: Some(12_000),
        working_since: None,
        monitoring_since: None,
        needs_intervention: false,
        waiting: Default::default(),
        brokered: true,
        parent_origin: None,
        provider: None,
        queued_delegations: 0,
        workspace_icon: None,
        workspace_path: workspace_path.to_owned(),
    }
}

/// `entry` living on the Remote the tree's Server names [`TREE_NAME`], with
/// its spawner there too where `parent_there`.
fn on_remote(mut entry: SubagentTreeEntry, parent_there: bool) -> SubagentTreeEntry {
    entry.origin = Some(TREE_NAME.to_owned());
    entry.origin_fingerprint = Some(KEY.to_owned());
    entry.parent_origin = parent_there.then(|| TREE_NAME.to_owned());
    entry
}

/// A remote Workspace's path, spelled as that Remote's own Server spells it.
fn remote_workspace(name: &str) -> PathBuf {
    PathBuf::from("/srv").join(name)
}

fn top_level(session_id: SessionId, workspace: &Path) -> SubagentTreeTopLevel {
    SubagentTreeTopLevel {
        own_working_since: None,
        status: Some(ActivityStatus::Completed),
        worked_ms: Some(65_000),
        session_id,
        title: "Map every seam".to_owned(),
        title_pending: false,
        working_since: None,
        monitoring_since: None,
        needs_intervention: false,
        waiting: Default::default(),
        workspace_path: workspace.to_owned(),
        workspace_icon: None,
        provider: Some(ProviderId::new("claude")),
        model: Some(ModelId::new("opus")),
        remote_parent: None,
    }
}

/// A client with the Sidebar off the frame, Icons drawn where `show_icons`,
/// paired with the tree's Remote under [`OUR_NAME`] wearing `icon` where
/// `paired`.
fn client(workspace: &Path, show_icons: bool, paired: Option<Option<&str>>) -> Application {
    let mut application = connected_application(workspace);
    let mut settings = EffectiveSettings::default();
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings.appearance.show_icons = show_icons;
    deliver_settings(&mut application, settings);
    if let Some(icon) = paired {
        application
            .handle_event(ApplicationEvent::Managed(ManagedEvent::Remotes(vec![
                Remote {
                    name: OUR_NAME.to_owned(),
                    fingerprint: KEY.to_owned(),
                    ways: Vec::new(),
                    status: RemoteStatus::Available,
                    icon: icon.map(ToOwned::to_owned),
                },
            ])))
            .expect("hear the paired remotes");
    }
    application
}

/// `application` with the top-level Session `top` open in `workspace` and
/// `tree` in hand for it.
fn open_tree(
    application: &mut Application,
    workspace: &Path,
    top: SessionId,
    tree: SubagentTreeSnapshot,
) {
    let snapshot = failed_session_snapshot(top, PromptId::new(), "Open work", workspace);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("open the top-level session");
    application
        .handle_event(ApplicationEvent::SubagentTree {
            through: SessionReference::new(Outlook::Local, top),
            event: SubagentTreeEvent::Snapshot(tree),
        })
        .expect("take the tree");
}

fn tree(top: SubagentTreeTopLevel, subagents: Vec<SubagentTreeEntry>) -> SubagentTreeSnapshot {
    SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: top,
        subagents,
    }
}

/// The Aside's own content columns of each rendered row, past its rule and
/// the column of padding inside it.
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

fn click_aside_row(application: &mut Application, needle: &str) -> ApplicationTransition {
    let rows = aside_rows(application);
    let row = rows
        .iter()
        .position(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("the aside draws {needle:?}: {rows:#?}"));
    click_mouse(
        application,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: WIDTH - ASIDE_WIDTH + 4,
            row: u16::try_from(row).expect("row fits"),
            modifiers: KeyModifiers::NONE,
        },
    )
    .expect("click the aside")
}

#[test]
fn an_entry_where_its_parent_works_takes_two_lines_and_one_elsewhere_three_naming_its_workspace() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let api = here.join("api");
    let (top, explore, bind, check) = (
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
    );
    let mut application = client(here, false, None);
    open_tree(
        &mut application,
        here,
        top,
        tree(
            top_level(top, here),
            vec![
                entry(explore, top, 0, ("Explore", "Map the provider seams"), here),
                entry(bind, top, 1, ("Bind", "Bind the api"), &api),
                entry(check, bind, 0, ("Check", "Check the binding"), &api),
            ],
        ),
    );

    let rows = aside_rows(&application);
    let workspace_name = here
        .file_name()
        .expect("the workspace has a name")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        rows[..11],
        [
            "Subagents 3".to_owned(),
            "✓ Map every seam".to_owned(),
            format!("│ {workspace_name}"),
            "│ Claude · opus                 1m 5s".to_owned(),
            "├ ✓ Bind the api".to_owned(),
            "│ │ api".to_owned(),
            "│ │ Bind                          12s".to_owned(),
            "│ └ ✓ Check the binding".to_owned(),
            "│     Check                       12s".to_owned(),
            "└ ✓ Map the provider seams".to_owned(),
            "    Explore                       12s".to_owned(),
        ],
        "a subagent working in another workspace than its spawner names it on a middle line, \
         and the top-level entry then names its own; one working where its spawner works — \
         in the top-level session's workspace, or in another workspace beside its own \
         spawner — keeps to two lines: {rows:#?}"
    );
}

#[test]
fn a_remote_subagent_is_named_by_this_clients_name_for_its_remote_beside_the_icon_chosen_for_it() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let (top, ledger, audit) = (SessionId::new(), SessionId::new(), SessionId::new());
    let snapshot = tree(
        top_level(top, here),
        vec![
            on_remote(
                entry(
                    ledger,
                    top,
                    0,
                    ("Ledger", "Bind the ledger"),
                    &remote_workspace("ledger"),
                ),
                false,
            ),
            on_remote(
                entry(
                    audit,
                    ledger,
                    0,
                    ("Audit", "Audit the ledger"),
                    &remote_workspace("ledger"),
                ),
                true,
            ),
        ],
    );

    let mut plain = client(here, false, Some(None));
    open_tree(&mut plain, here, top, snapshot.clone());
    let rows = aside_rows(&plain);
    assert_eq!(
        rows[4..9],
        [
            "└ ✓ Bind the ledger",
            "  │ studio · ledger",
            "  │ Ledger                        12s",
            "  └ ✓ Audit the ledger",
            "      Audit                       12s",
        ],
        "the remote is named as this client knows it, ahead of the workspace, and a \
         subagent it spawned there in the same workspace keeps to two lines: {rows:#?}"
    );

    let mut unchosen = client(here, true, Some(None));
    open_tree(&mut unchosen, here, top, snapshot.clone());
    assert_eq!(
        aside_rows(&unchosen)[5],
        format!("  │ {MONITOR} studio · {FOLDER} ledger"),
        "a remote with no icon chosen stands beside the plain monitor"
    );

    let mut chosen = client(here, true, Some(Some("md-bug")));
    open_tree(&mut chosen, here, top, snapshot);
    assert_eq!(
        aside_rows(&chosen)[5],
        format!(
            "  │ {} studio · {FOLDER} ledger",
            shaman_icons::glyph("md-bug").expect("the catalog carries md-bug")
        ),
        "and one with an icon chosen beside that icon"
    );
}

/// The middle line of the entry of a remote Subagent working in the
/// Workspace named `workspace`, alone beneath the top-level Session.
fn remote_location_line(workspace: &str, show_icons: bool) -> String {
    let directory = workspace_dir();
    let here = directory.path();
    let (top, ledger) = (SessionId::new(), SessionId::new());
    let mut application = client(here, show_icons, Some(None));
    open_tree(
        &mut application,
        here,
        top,
        tree(
            top_level(top, here),
            vec![on_remote(
                entry(
                    ledger,
                    top,
                    0,
                    ("Ledger", "Bind the ledger"),
                    &remote_workspace(workspace),
                ),
                false,
            )],
        ),
    );
    aside_rows(&application)[5].clone()
}

#[test]
fn where_the_location_line_runs_short_the_remote_gives_way_before_the_workspace() {
    assert_eq!(
        remote_location_line("ledger-of-every-account", true),
        format!("    {MONITOR} st… · {FOLDER} ledger-of-every-account"),
        "where the line runs short the remote's name is cut, its glyph kept"
    );
    assert_eq!(
        remote_location_line("ledger-of-every-last-accounts", true),
        format!("    {FOLDER} ledger-of-every-last-accounts"),
        "and its glyph is left out with it"
    );
    assert_eq!(
        remote_location_line("ledger-of-the-old-accounts", false),
        "    stu… · ledger-of-the-old-accounts",
        "where the line runs short the remote's name is cut first"
    );
    assert_eq!(
        remote_location_line("ledger-of-every-older-account", false),
        "    ledger-of-every-older-account",
        "then left out, with what parts it from the workspace"
    );
    assert_eq!(
        remote_location_line("documentation-of-every-service-we-run", false),
        "    documentation-of-every-service-w…",
        "and only then is the workspace's name cut"
    );
}

#[test]
fn a_subagent_whose_remote_does_not_answer_is_dimmed_says_so_and_opens_nothing() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let (top, ledger) = (SessionId::new(), SessionId::new());
    let mut silent = on_remote(
        entry(
            ledger,
            top,
            0,
            ("Ledger", "Bind the ledger"),
            &remote_workspace("ledger"),
        ),
        false,
    );
    silent.unanswered = true;
    let mut application = client(here, false, Some(None));
    open_tree(
        &mut application,
        here,
        top,
        tree(top_level(top, here), vec![silent]),
    );

    let rows = aside_rows(&application);
    assert_eq!(
        rows[4..7],
        [
            "└ Bind the ledger",
            "    studio · ledger",
            "    Ledger · not answering",
        ],
        "no marker, its last-known location kept, and no time: {rows:#?}"
    );
    assert_eq!(
        click_aside_row(&mut application, "Bind the ledger"),
        ApplicationTransition::Continue,
        "an entry whose remote does not answer opens nothing"
    );
    assert_eq!(
        click_aside_row(&mut application, "not answering"),
        ApplicationTransition::Continue,
        "on any of its lines"
    );
}

#[test]
fn a_subagent_on_a_remote_this_client_is_not_paired_with_says_so_and_opens_nothing() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let (top, ledger) = (SessionId::new(), SessionId::new());
    let mut application = client(here, false, None);
    open_tree(
        &mut application,
        here,
        top,
        tree(
            top_level(top, here),
            vec![on_remote(
                entry(
                    ledger,
                    top,
                    0,
                    ("Ledger", "Bind the ledger"),
                    &remote_workspace("ledger"),
                ),
                false,
            )],
        ),
    );

    let rows = aside_rows(&application);
    assert_eq!(
        rows[4..7],
        [
            "└ ✓ Bind the ledger",
            "    workstation · ledger",
            "    Not paired with workstation   12s",
        ],
        "a remote this client holds no pairing with is named as the tree's server names it, \
         and the entry says this client is not paired with it in the model's place: {rows:#?}"
    );
    assert_eq!(
        click_aside_row(&mut application, "Bind the ledger"),
        ApplicationTransition::Continue,
        "an entry on a remote this client is not paired with opens nothing"
    );
}

/// Where a delegation's Subagent was spawned, as its Transcript row records
/// it: on the Remote the open Session's Server names, by that Remote's key,
/// and in the Workspace there, where either differs from the delegating
/// Session's.
struct Spawned<'a> {
    origin: Option<&'a str>,
    workspace_path: Option<PathBuf>,
}

/// A working Session whose one Activity is a delegation to `spawned`, the
/// Subagent's Session being `child`.
fn delegating_session(
    workspace: &Path,
    status: ActivityStatus,
    child: SessionId,
    spawned: Spawned<'_>,
) -> SessionSnapshot {
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Delegate the mapping",
        workspace,
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let turn_id = snapshot.turns[0].id;
    let id = snapshot.activities[0].id();
    snapshot.activities[0] = Activity::Subagent {
        id,
        turn_id,
        status,
        name: "Explore".to_owned(),
        description: "Map the provider seams".to_owned(),
        model: None,
        session_id: child,
        brokered: true,
        duration_ms: (status != ActivityStatus::Active).then_some(12_000),
        delegated_at: None,
        origin: spawned.origin.map(ToOwned::to_owned),
        origin_fingerprint: spawned.origin.map(|_| KEY.to_owned()),
        workspace_path: spawned.workspace_path,
    };
    snapshot
}

fn attached(mut application: Application, snapshot: SessionSnapshot) -> Application {
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach the delegating session");
    application
}

fn press_text(application: &mut Application, needle: &str) -> ApplicationTransition {
    let buffer = rendered_application_buffer(application, WIDTH, HEIGHT);
    let (column, row) = text_position(&buffer, needle);
    click_mouse(
        application,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
    )
    .expect("press the row")
}

#[test]
fn a_delegation_row_names_inline_and_subdued_the_workspace_its_subagent_was_spawned_in() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let child = SessionId::new();
    let application = attached(
        client(here, false, None),
        delegating_session(
            here,
            ActivityStatus::Active,
            child,
            Spawned {
                origin: None,
                workspace_path: Some(here.join("api")),
            },
        ),
    );

    let buffer = rendered_application_buffer(&application, WIDTH, HEIGHT);
    let text = buffer_rows(&buffer).join("\n");
    assert!(
        text.contains("⠋ Subagent: Explore · api: Map the provider seams"),
        "the workspace stands between the name and what it was asked: {text}"
    );
    let cell = buffer
        .cell(text_position(&buffer, "api:"))
        .expect("the location is drawn");
    assert_eq!(
        cell.fg, PANDA.muted,
        "and the location is subdued beside the working row"
    );
    assert_eq!(
        buffer
            .cell(text_position(&buffer, "Explore"))
            .expect("the name is drawn")
            .fg,
        PANDA.primary,
        "while the rest of the row keeps the working colour"
    );
}

#[test]
fn a_delegation_to_a_remote_names_it_by_this_clients_name_and_opens_nothing_where_unpaired() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let child = SessionId::new();
    let remote = || {
        delegating_session(
            here,
            ActivityStatus::Completed,
            child,
            Spawned {
                origin: Some(TREE_NAME),
                workspace_path: Some(remote_workspace("ledger")),
            },
        )
    };

    let paired = attached(client(here, false, Some(None)), remote());
    let text = rendered_application_rows_at(&paired, WIDTH, HEIGHT).join("\n");
    assert!(
        text.contains("✓ Subagent: Explore · studio › ledger: Map the provider seams · 12s"),
        "a remote this client is paired with is named as this client knows it: {text}"
    );

    let mut unpaired = attached(client(here, false, None), remote());
    let text = rendered_application_rows_at(&unpaired, WIDTH, HEIGHT).join("\n");
    assert!(
        text.contains("✓ Subagent: Explore · workstation › ledger: Map the provider seams · 12s"),
        "one it holds no pairing with is named as the session's server names it: {text}"
    );
    assert_eq!(
        press_text(&mut unpaired, "Subagent: Explore"),
        ApplicationTransition::Continue,
        "and its row opens nothing"
    );
}
