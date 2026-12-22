//! Where a Subagent works, as the TUI presents it: in the Subagents Section,
//! an entry names its Workspace — preceded by its Remote where it lives on
//! one — only where that differs from its immediate parent's, and an entry
//! on a Remote that does not answer, or on one this Client holds no Pairing
//! with, says so and opens nothing.

use crate::tui_rendering::support::{
    PANDA, buffer_rows, click_mouse, connected_application, deliver_settings,
    failed_session_snapshot, model_descriptor, rendered_application_buffer,
    rendered_application_rows_at, text_position, workspace_dir,
};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use shaman::{
    managed_client::{ManagedEvent, SubagentTreeEvent},
    protocol::{
        Activity, ActivityStatus, AgentId, AgentIdentity, AgentSelection, EffectiveSettings,
        ModelAvailability, ModelCatalog, ModelId, Outlook, PromptId, ProviderCatalogStatus,
        ProviderId, ProviderModelCatalog, Remote, RemoteStatus, SessionId, SessionReference,
        SessionSnapshot, SessionStatus, SidebarVisibility, SubagentTreeEntry, SubagentTreeRevision,
        SubagentTreeSnapshot, SubagentTreeTopLevel, TurnStatus,
    },
    tui::{Application, ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId},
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
        application = super::support::access_ready(application);
        application
            .handle_event(ApplicationEvent::Managed(ManagedEvent::Remotes(vec![
                Remote {
                    edit_revision: Default::default(),
                    name: OUR_NAME.to_owned(),
                    fingerprint: KEY.to_owned(),
                    ways: Vec::new(),
                    status: RemoteStatus::Available,
                    icon: icon.map(ToOwned::to_owned),
                    capabilities: None,
                    posture_ceiling: None,
                    identity: None,
                    network_sharing: Default::default(),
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
    let buffer = rendered_application_buffer(&application, WIDTH, HEIGHT);
    for words in [
        "Bind the ledger",
        "studio · ledger",
        "Ledger · not answering",
    ] {
        assert_eq!(
            buffer
                .cell(text_position(&buffer, words))
                .expect("the entry is drawn")
                .fg,
            PANDA.muted,
            "every line of the entry, its title included, is dimmed: {words:?}"
        );
    }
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
                    // Spelled as a Server on another platform spells it,
                    // which this Client hears no spelling of.
                    Path::new(r"D:\work\ledger"),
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
            "    Ledger · not paired with wor… 12s",
        ],
        "a remote this client holds no pairing with is named as the tree's server names it, \
         its workspace by the last part of its path whatever platform spells it, and the entry \
         keeps its name and says this client is not paired with it, the words giving way \
         before the name: {rows:#?}"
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

/// Opens the Turn Folds, which a Subagent's row stands behind while its Turn
/// works as well as once it settles.
fn with_turn_folds_open(mut application: Application) -> Application {
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::TranscriptTurnsToggle,
        )))
        .expect("open the turn folds");
    application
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
    let application = with_turn_folds_open(attached(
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
    ));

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

    let paired = with_turn_folds_open(attached(client(here, false, Some(None)), remote()));
    let text = rendered_application_rows_at(&paired, WIDTH, HEIGHT).join("\n");
    assert!(
        text.contains("✓ Subagent: Explore · studio › ledger: Map the provider seams · 12s"),
        "a remote this client is paired with is named as this client knows it: {text}"
    );

    let mut unpaired = with_turn_folds_open(attached(client(here, false, None), remote()));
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

fn press_key(
    application: &mut Application,
    code: crossterm::event::KeyCode,
) -> ApplicationTransition {
    application
        .handle_terminal_event(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(code, KeyModifiers::NONE),
        ))
        .expect("press the key")
}

fn working(mut entry: SubagentTreeEntry) -> SubagentTreeEntry {
    entry.status = ActivityStatus::Active;
    entry.worked_ms = None;
    entry
}

#[test]
fn the_picker_browses_the_whole_working_tree_across_servers_and_stops_a_remote_subagent_there() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let api = here.join("api");
    let [top, explore, bind, ledger, audit, silent, lab] =
        std::array::from_fn(|_| SessionId::new());
    let mut quiet = on_remote(
        working(entry(
            silent,
            top,
            4,
            ("Quiet", "Wait quietly"),
            &remote_workspace("quiet"),
        )),
        false,
    );
    quiet.unanswered = true;
    let mut unpaired = working(entry(
        lab,
        top,
        5,
        ("Lab", "Run the lab"),
        &remote_workspace("bench"),
    ));
    unpaired.origin = Some("lab".to_owned());
    unpaired.origin_fingerprint = Some("lab-key".to_owned());
    let mut application = client(here, false, Some(None));
    let mut snapshot = failed_session_snapshot(top, PromptId::new(), "Open work", here);
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("open the top-level session");
    application
        .handle_event(ApplicationEvent::SubagentTree {
            through: SessionReference::new(Outlook::Local, top),
            event: SubagentTreeEvent::Snapshot(tree(
                top_level(top, here),
                vec![
                    working(entry(explore, top, 0, ("Explore", "Map the seams"), here)),
                    working(entry(bind, top, 1, ("Bind", "Bind the api"), &api)),
                    on_remote(
                        working(entry(
                            ledger,
                            top,
                            2,
                            ("Ledger", "Bind the ledger"),
                            &remote_workspace("ledger"),
                        )),
                        false,
                    ),
                    on_remote(
                        working(entry(
                            audit,
                            ledger,
                            0,
                            ("Audit", "Audit the ledger"),
                            &remote_workspace("ledger"),
                        )),
                        true,
                    ),
                    quiet,
                    unpaired,
                ],
            )),
        })
        .expect("take the tree");

    press_key(&mut application, crossterm::event::KeyCode::Down);
    // The main column alone, where the picker docks, apart from the Aside.
    let text = rendered_application_rows_at(&application, WIDTH, HEIGHT)
        .iter()
        .map(|row| {
            row.chars()
                .take(usize::from(WIDTH - ASIDE_WIDTH))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    for row in [
        "Explore: Map the seams",
        "Bind · api: Bind the api",
        "Ledger · studio · ledger: Bind the ledger",
        "Audit: Audit the ledger",
        "Lab · lab · bench · not paired with lab: Run the lab",
    ] {
        assert!(
            text.contains(row),
            "the picker lists {row:?}, naming a place only where it differs from its \
             spawner's: {text}"
        );
    }
    assert!(
        text.contains("│ └ ") && text.contains("Audit: Audit the ledger"),
        "a remote subagent's own working subagent stands beneath it: {text}"
    );
    assert!(
        !text.contains("Wait quietly"),
        "a subagent whose remote does not answer is left out of the picker: {text}"
    );

    // Walk to the remote subagent: the row on a remote this client is not
    // paired with stands in the picker but is never chosen.
    let choosable = [
        "Explore: Map the seams",
        "Bind · api: Bind the api",
        "Ledger · studio · ledger: Bind the ledger",
        "Audit: Audit the ledger",
    ];
    let mut order = choosable
        .iter()
        .map(|row| (text.find(row).expect("the row is drawn"), *row))
        .collect::<Vec<_>>();
    order.sort();
    let steps = order
        .iter()
        .position(|(_, row)| row.starts_with("Ledger"))
        .expect("the remote subagent is choosable");
    for _ in 0..steps {
        press_key(&mut application, crossterm::event::KeyCode::Down);
    }
    let stop = press_key(&mut application, crossterm::event::KeyCode::Char('x'));
    assert_eq!(
        stop,
        ApplicationTransition::InterruptSession {
            session: SessionReference::new(Outlook::Remote(OUR_NAME.to_owned()), ledger),
        },
        "a reachable working remote subagent is stopped on its own server"
    );
}

/// The Session of a peer-owned remote Subagent `session_id` as its Serving
/// Server answers for it: spawned by `parent` on the Peer it knows as
/// `peer_name`, and no Session of its own Server's beneath it.
fn peer_owned_subagent(
    session_id: SessionId,
    parent: SessionId,
    peer_name: &str,
) -> SessionSnapshot {
    let mut snapshot = failed_session_snapshot(
        session_id,
        PromptId::new(),
        "Bind the ledger",
        &remote_workspace("ledger"),
    );
    snapshot.session.parent = None;
    snapshot.session.remote_parent = Some(crate::tui_rendering::support::remote_parent(
        peer_name, parent,
    ));
    snapshot
}

fn main_rows(application: &Application) -> Vec<String> {
    rendered_application_rows_at(application, WIDTH, HEIGHT)
        .iter()
        .map(|row| {
            row.chars()
                .take(usize::from(WIDTH - ASIDE_WIDTH))
                .collect::<String>()
        })
        .collect()
}

#[test]
fn opening_a_remote_subagent_from_its_tree_keeps_the_outlook_and_esc_returns_across_servers() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let (top, ledger) = (SessionId::new(), SessionId::new());
    let studio = Outlook::Remote(OUR_NAME.to_owned());
    let mut application = client(here, false, Some(None));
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

    let remote = SessionReference::new(studio, ledger);
    assert_eq!(
        click_aside_row(&mut application, "Bind the ledger"),
        ApplicationTransition::AttachSession(remote.clone()),
        "the remote subagent is attached on its own server, the outlook left where it was"
    );
    application
        .handle_event(ApplicationEvent::OriginSessionAttached {
            reference: remote.clone(),
            snapshot: peer_owned_subagent(ledger, top, "laptop"),
        })
        .expect("attach the remote subagent");

    let rows = main_rows(&application);
    assert!(
        rows.iter().any(|row| row.contains("Bind the ledger")),
        "the main view shows the remote subagent's session: {rows:#?}"
    );
    assert!(
        rows[0].trim_start().starts_with("studio"),
        "the header names the remote the open subagent lives on: {rows:#?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("Subagent session · Esc returns to the parent")),
        "opened inside its parent's tree, the subagent returns to it: {rows:#?}"
    );
    assert!(
        aside_rows(&application)
            .iter()
            .any(|row| row.contains("Map every seam")),
        "the aside keeps the tree the subagent was opened from"
    );
    assert_eq!(
        press_key(&mut application, crossterm::event::KeyCode::Esc),
        ApplicationTransition::ViewAndAttachSession(SessionReference::new(Outlook::Local, top)),
        "Esc walks back across servers to the parent"
    );
}

#[test]
fn a_subagent_opened_directly_on_its_serving_server_says_whose_it_is_and_esc_goes_nowhere() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let mut application = attached(
        client(here, false, None),
        peer_owned_subagent(SessionId::new(), SessionId::new(), "laptop"),
    );

    let rows = main_rows(&application);
    assert!(
        rows.iter()
            .any(|row| row.trim() == "Subagent session from laptop"),
        "the footer names the peer whose subagent it is: {rows:#?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("Type a prompt")),
        "a subagent's session takes no prompt: {rows:#?}"
    );
    assert_eq!(
        press_key(&mut application, crossterm::event::KeyCode::Esc),
        ApplicationTransition::Continue,
        "with no parent this client reaches, Esc goes nowhere"
    );
}

#[test]
fn a_subagent_with_delegations_queued_behind_its_work_says_how_many() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let mut snapshot = peer_owned_subagent(SessionId::new(), SessionId::new(), "laptop");
    snapshot.queued_delegations = 2;
    let (session_id, revision) = (snapshot.session.id, snapshot.revision);
    let mut application = attached(client(here, false, None), snapshot);

    let footer = |application: &Application| {
        main_rows(application)
            .into_iter()
            .find(|row| row.contains("Subagent session"))
            .map(|row| row.trim().to_owned())
    };
    assert_eq!(
        footer(&application).as_deref(),
        Some("Subagent session from laptop · 2 queued")
    );

    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::Updated(shaman::protocol::SessionUpdate {
                session_id,
                revision: shaman::protocol::SessionRevision(revision.0 + 1),
                changes: vec![shaman::protocol::SessionChange::QueuedDelegationsChanged {
                    queued_delegations: 0,
                }],
            }),
        ))
        .expect("take the queue's change");
    assert_eq!(
        footer(&application).as_deref(),
        Some("Subagent session from laptop"),
        "with nothing queued the count is left out"
    );
}

#[test]
fn a_subagents_title_in_the_header_is_no_way_into_renaming_it() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let mut snapshot = peer_owned_subagent(SessionId::new(), SessionId::new(), "laptop");
    snapshot.title = "Bind the ledger".to_owned();
    let mut application = attached(client(here, false, None), snapshot);

    assert_eq!(
        press_text(&mut application, "Bind the ledger"),
        ApplicationTransition::Continue,
        "a subagent's title is not the user's to rename"
    );
}

#[test]
fn a_remote_subagent_open_beside_the_outlook_says_when_its_remote_stops_answering() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let (top, ledger) = (SessionId::new(), SessionId::new());
    let studio = Outlook::Remote(OUR_NAME.to_owned());
    let mut application = client(here, false, Some(None));
    let mut parent = failed_session_snapshot(top, PromptId::new(), "Open work", here);
    parent.session.status = SessionStatus::Active;
    parent.turns[0].status = TurnStatus::Active;
    open_tree(
        &mut application,
        here,
        top,
        tree(
            top_level(top, here),
            vec![on_remote(
                working(entry(
                    ledger,
                    top,
                    0,
                    ("Ledger", "Bind the ledger"),
                    &remote_workspace("ledger"),
                )),
                false,
            )],
        ),
    );
    let remote = SessionReference::new(studio.clone(), ledger);
    click_aside_row(&mut application, "Bind the ledger");
    let mut working_there = peer_owned_subagent(ledger, top, "laptop");
    working_there.session.status = SessionStatus::Active;
    working_there.session.working_since = Some(shaman::protocol::SessionTimestamp::now());
    working_there.turns[0].status = TurnStatus::Active;
    application
        .handle_event(ApplicationEvent::OriginSessionAttached {
            reference: remote,
            snapshot: working_there,
        })
        .expect("attach the remote subagent");

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio.clone(),
            event: ManagedEvent::Recovering(shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_secs(5),
                unreachable: None,
            }),
        })
        .expect("hear studio stop answering");
    crate::tui_rendering::support::grace_elapses(&mut application, studio.clone());

    let rows = main_rows(&application);
    assert!(
        rows[0].trim_start().starts_with("studio [unreachable]"),
        "the header marks the open subagent's remote unreachable: {rows:#?}"
    );
    let text = rows.join("\n");
    assert!(
        text.contains("studio is unreachable · retrying in"),
        "the banner names the remote the open subagent lives on, though the outlook \
         faces another server: {text}"
    );
    assert!(
        text.contains("Working when studio last answered")
            && !text.contains("Working when studio last answered ("),
        "the subagent's timer stands still: {text}"
    );
    let ApplicationTransition::RetryCatalogOrigin(retry) =
        press_text(&mut application, "Try again")
    else {
        panic!("the banner's affordance retries the remote");
    };
    assert_eq!(
        retry.outlook(),
        &studio,
        "the banner's retry asks the open subagent's remote"
    );

    // Back on the parent, which this machine answers for, the remote subagent
    // stays in its picker with no Stop until its remote answers.
    assert_eq!(
        press_key(&mut application, crossterm::event::KeyCode::Esc),
        ApplicationTransition::ViewAndAttachSession(SessionReference::new(Outlook::Local, top)),
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(parent))
        .expect("attach the parent again");
    press_key(&mut application, crossterm::event::KeyCode::Down);
    let picker = main_rows(&application).join("\n");
    assert!(
        picker.contains("Ledger · studio · ledger: Bind the ledger") && !picker.contains("x stop"),
        "the picker offers no stop for a subagent whose remote does not answer: {picker}"
    );
    assert_eq!(
        press_key(&mut application, crossterm::event::KeyCode::Char('x')),
        ApplicationTransition::Continue
    );
}

#[test]
fn the_aside_and_the_picker_read_one_tree_and_follow_a_remote_renamed_alike() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let (top, ledger) = (SessionId::new(), SessionId::new());
    let mut application = client(here, false, Some(None));
    let mut snapshot = failed_session_snapshot(top, PromptId::new(), "Open work", here);
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("open the top-level session");
    application
        .handle_event(ApplicationEvent::SubagentTree {
            through: SessionReference::new(Outlook::Local, top),
            event: SubagentTreeEvent::Snapshot(tree(
                top_level(top, here),
                vec![on_remote(
                    working(entry(
                        ledger,
                        top,
                        0,
                        ("Ledger", "Bind the ledger"),
                        &remote_workspace("ledger"),
                    )),
                    false,
                )],
            )),
        })
        .expect("take the tree");

    // This client renames the Remote: the same key under a name of its own.
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Remotes(vec![
            Remote {
                edit_revision: Default::default(),
                name: "atelier".to_owned(),
                fingerprint: KEY.to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
        ])))
        .expect("hear the remote renamed");

    assert!(
        aside_rows(&application)
            .iter()
            .any(|row| row.contains("atelier · ledger")),
        "the aside names the remote by its new name: {:#?}",
        aside_rows(&application)
    );
    press_key(&mut application, crossterm::event::KeyCode::Down);
    let picker = main_rows(&application).join("\n");
    assert!(
        picker.contains("Ledger · atelier · ledger: Bind the ledger"),
        "and so does the picker, reading the same tree: {picker}"
    );
    let renamed = SessionReference::new(Outlook::Remote("atelier".to_owned()), ledger);
    assert_eq!(
        press_key(&mut application, crossterm::event::KeyCode::Char('x')),
        ApplicationTransition::InterruptSession {
            session: renamed.clone()
        },
        "the picker stops it under the new name"
    );
    press_key(&mut application, crossterm::event::KeyCode::Esc);
    assert_eq!(
        click_aside_row(&mut application, "Bind the ledger"),
        ApplicationTransition::AttachSession(renamed),
        "and the aside opens the very session the picker names"
    );
}

#[test]
fn a_delegation_row_is_drawn_again_once_its_remote_says_how_it_spells_its_paths() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let mut application = with_turn_folds_open(attached(
        client(here, false, Some(None)),
        delegating_session(
            here,
            ActivityStatus::Completed,
            SessionId::new(),
            Spawned {
                origin: Some(TREE_NAME),
                workspace_path: Some(remote_workspace("assistant")),
            },
        ),
    ));
    let drawn = |application: &Application| {
        rendered_application_rows_at(application, WIDTH, HEIGHT).join("\n")
    };
    assert!(
        drawn(&application).contains("Subagent: Explore · studio › assistant:"),
        "{}",
        drawn(&application)
    );

    // studio answers how it spells its paths: that directory is its Sidekick
    // Workspace, which goes by Sidekick.
    let mut listing = crate::tui_rendering::support::workspace_listing(Vec::new());
    listing.workspace_paths = shaman::protocol::WorkspacePaths::default()
        .with_sidekick_workspace(&remote_workspace("assistant"));
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: Outlook::Remote(OUR_NAME.to_owned()),
            event: ManagedEvent::WorkspaceListing(listing),
        })
        .expect("hear studio's workspace listing");
    assert!(
        drawn(&application).contains("Subagent: Explore · studio › Sidekick:"),
        "the row already on screen is named in studio's own spelling: {}",
        drawn(&application)
    );
}

/// `application` with a tree headed here holding the remote Subagent
/// `ledger` on studio, which the reader opened from the Aside.
fn opened_remote_subagent(
    application: &mut Application,
    here: &Path,
    top: SessionId,
    ledger: SessionId,
    snapshot: SessionSnapshot,
) {
    open_tree(
        application,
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
    click_aside_row(application, "Bind the ledger");
    application
        .handle_event(ApplicationEvent::OriginSessionAttached {
            reference: SessionReference::new(Outlook::Remote(OUR_NAME.to_owned()), ledger),
            snapshot,
        })
        .expect("attach the remote subagent");
}

#[test]
fn the_headers_remote_icon_chooses_the_icon_of_the_remote_the_open_subagent_lives_on() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let (top, ledger) = (SessionId::new(), SessionId::new());
    let mut application = client(here, true, Some(None));
    opened_remote_subagent(
        &mut application,
        here,
        top,
        ledger,
        peer_owned_subagent(ledger, top, "laptop"),
    );

    let header = &main_rows(&application)[0];
    assert!(
        header.contains(&format!("{MONITOR} studio")),
        "the header names the open subagent's remote beside its glyph: {header:?}"
    );
    press_text(&mut application, &MONITOR.to_string());
    press_key(&mut application, crossterm::event::KeyCode::Enter);
    let name = application.take_remote_edit().expect("a remote edit").name;
    assert_eq!(
        name, OUR_NAME,
        "the icon chosen is the open subagent's remote's, not the outlook's server's"
    );
}

#[test]
fn a_remote_subagent_open_beside_the_outlook_is_named_by_its_own_servers_catalog() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let (top, ledger) = (SessionId::new(), SessionId::new());
    let mut application = client(here, false, Some(None));
    // A Provider only studio hosts, which this machine's catalog never names.
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: Outlook::Remote(OUR_NAME.to_owned()),
            event: ManagedEvent::ModelCatalog(ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: ProviderId::new("kiro"),
                    display_name: "Kiro".to_owned(),
                    models: vec![model_descriptor(
                        "kiro",
                        "kiro-sonnet",
                        "Kiro Sonnet",
                        true,
                        ModelAvailability::Available,
                    )],
                    status: ProviderCatalogStatus::Fresh,
                    approval_posture: None,
                    kind: None,
                    capabilities: None,
                }],
            }),
        })
        .expect("hear studio's catalog");
    let mut snapshot = peer_owned_subagent(ledger, top, "laptop");
    snapshot.turns[0].agent = Some(AgentIdentity {
        agent: AgentId::new("kiro-agent"),
        selection: AgentSelection {
            provider: ProviderId::new("kiro"),
            model: ModelId::new("kiro-sonnet"),
            options: Vec::new(),
        },
    });
    opened_remote_subagent(&mut application, here, top, ledger, snapshot);

    let text = main_rows(&application).join("\n");
    assert!(
        text.contains("Kiro · Kiro Sonnet"),
        "the open subagent's selection is named as its own server's catalog names it, \
         though the outlook faces this machine: {text}"
    );
    assert!(!text.contains("kiro-sonnet"), "{text}");
}

#[test]
fn a_change_an_open_remote_subagents_server_sends_unknown_says_that_server_is_newer() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let (top, ledger) = (SessionId::new(), SessionId::new());
    let mut application = client(here, false, Some(None));
    let snapshot = peer_owned_subagent(ledger, top, "laptop");
    let revision = snapshot.revision;
    opened_remote_subagent(&mut application, here, top, ledger, snapshot);

    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::Updated(shaman::protocol::SessionUpdate {
                session_id: ledger,
                revision,
                changes: vec![shaman::protocol::SessionChange::Unknown],
            }),
        ))
        .expect("pass over the change");

    let text = main_rows(&application).join("\n");
    assert!(
        text.contains("studio runs a newer Shaman"),
        "the open subagent's server is the newer one, though the outlook faces this machine: {text}"
    );
}

#[test]
fn a_subagents_icon_in_the_header_is_no_way_into_choosing_it() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let mut snapshot = peer_owned_subagent(SessionId::new(), SessionId::new(), "laptop");
    snapshot.title = "Bind the ledger".to_owned();
    snapshot.icon = Some("md-bug".to_owned());
    let mut application = attached(client(here, true, None), snapshot);
    let bug = shaman_icons::glyph("md-bug").expect("the catalog carries md-bug");

    assert!(
        main_rows(&application)[0].contains(&format!("{bug} Bind the ledger")),
        "the subagent's icon stands beside its title: {:?}",
        main_rows(&application)[0]
    );
    assert_eq!(
        press_text(&mut application, &bug.to_string()),
        ApplicationTransition::Continue,
        "a subagent's icon is not the user's to choose"
    );
    assert!(
        !main_rows(&application).join("\n").contains("Choose"),
        "and no icon picker opens: {:#?}",
        main_rows(&application)
    );
}

#[test]
fn an_attach_from_another_server_than_the_route_or_the_outlook_is_taken_nowhere() {
    let workspace = workspace_dir();
    let here = workspace.path();
    let open = SessionId::new();
    let mut application = attached(
        client(here, false, Some(None)),
        failed_session_snapshot(open, PromptId::new(), "Open work", here),
    );

    let stranger = SessionId::new();
    assert_eq!(
        application
            .handle_event(ApplicationEvent::OriginSessionAttached {
                reference: SessionReference::new(Outlook::Remote(OUR_NAME.to_owned()), stranger),
                snapshot: peer_owned_subagent(stranger, SessionId::new(), "laptop"),
            })
            .expect("take the stray attach"),
        ApplicationTransition::Continue
    );
    let rows = main_rows(&application).join("\n");
    assert!(
        rows.contains("Open work") && !rows.contains("Bind the ledger"),
        "a session neither the route nor the outlook names does not replace the open one: \
         {rows}"
    );
}
