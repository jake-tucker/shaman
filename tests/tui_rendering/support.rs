//! Fixtures and rendering helpers shared by more than one area of the TUI tests.

use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame, Terminal,
    backend::TestBackend,
    buffer::{Buffer, Cell},
    layout::Position,
    style::Color,
};
use shaman::{
    managed_client::{ManagedClient, ManagedEvent, SessionEvent},
    protocol::{
        Activity, ActivityId, AgentSelection, Approval, ApprovalId, ApprovalOutcome,
        ApprovalSubject, Decision, EffectiveSettings, ExecutionDirectory, Health, LifecycleState,
        Message, MessageId, MessageRole, MessageStatus, ModelAvailability, ModelDescriptor,
        ModelId, Origin, Prompt, PromptDelivery, PromptId, PromptOrder, PromptStatus, ProviderId,
        Question, Questionnaire, QuestionnaireId, QuestionnaireOutcome, ResolveWorkspaceRequest,
        ServerIdentity, Session, SessionChange, SessionId, SessionListItem, SessionRevision,
        SessionSnapshot, SessionStatus, SessionSummary, SessionTimestamp, SettingMutation,
        SettingsSnapshot, TranscriptItem, Turn, TurnId, TurnStatus, Workspace,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId,
        TerminalFacts, WorkspaceResolutionSurface,
    },
};
use uuid::Uuid;

use crate::support::deadlines::PROGRESS_DEADLINE;
pub use crate::support::drawn::{
    rendered_application_rows_at, rendered_rows_at, type_terminal_text,
};

/// The Session as the Server holds it once its failed first Turn has settled.
pub async fn settled(client: &ManagedClient, session_id: SessionId) -> SessionSnapshot {
    tokio::time::timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = client
                .read_session(session_id)
                .await
                .expect("read the session");
            if snapshot.session.working_since.is_none() {
                return snapshot;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the session settles")
}

/// A Workspace directory whose [`path`](Self::path) is the canonical reading
/// — the one a launching client holds and the server roots Sessions at — so
/// an assertion comparing it against either means the same on every platform.
/// A raw tempdir path is canonical on Linux only by luck: macOS spells
/// `/var/folders/…` for `/private/var/folders/…`, and Windows resolves the
/// short 8.3 names a temporary directory is often reached through. It reads
/// through [`shaman::paths::canonical`] so the fixture cannot answer a spelling
/// the Server would never store.
pub struct WorkspaceDir {
    /// Held only to keep the directory on disk for the fixture's lifetime.
    _directory: tempfile::TempDir,
    canonical: std::path::PathBuf,
}

impl WorkspaceDir {
    pub fn path(&self) -> &std::path::Path {
        &self.canonical
    }
}

/// `workspaces` as a Server lists them, at a revision any other listing
/// the test gives of the same run replaces.
pub fn workspace_listing(
    workspaces: Vec<shaman::protocol::Workspace>,
) -> shaman::protocol::WorkspaceListing {
    shaman::protocol::WorkspaceListing {
        revision: shaman::protocol::WorkspaceListingRevision {
            run: uuid::Uuid::nil(),
            changes: 0,
        },
        workspace_paths: shaman::protocol::WorkspacePaths::default(),
        workspaces,
    }
}

/// A Workspace directory for a rendering test, held canonical per
/// [`WorkspaceDir`]. It lives as long as the binding, the way a tempdir does.
pub fn workspace_dir() -> WorkspaceDir {
    let directory = tempfile::tempdir().expect("create workspace");
    let canonical =
        shaman::paths::canonical(directory.path()).expect("canonicalize the workspace fixture");
    WorkspaceDir {
        _directory: directory,
        canonical,
    }
}

/// A spelling of `workspace` that is not its canonical reading on any
/// platform — `..` survives `Path` comparison where `.` does not — the way a
/// path reached through a symlink, or Windows's own `current_dir`, never
/// matches what [`shaman::paths::canonical`] answers.
pub fn noncanonical_spelling(workspace: &WorkspaceDir) -> std::path::PathBuf {
    std::fs::create_dir_all(workspace.path().join("sub")).expect("create the spelling's waypoint");
    workspace.path().join("sub").join("..")
}

/// An absolute path for a Workspace a rendering test only ever *names* — one
/// that stands in for another machine's working copy inside a `SessionSummary`
/// and is never touched on disk, so it need only be absolute and survive
/// `WorkspacePaths` spelling unchanged.
///
/// It is rooted per platform because both halves of "absolute path" are
/// platform-defined. `Path::is_absolute` answers false for `/ws-two` on
/// Windows, and the Windows path style rewrites `/` to `\`, so a POSIX literal
/// baked into a fixture draws as `\ws-two` and an assertion naming the literal
/// never matches. Rooting it here keeps the rendering — and the assertion that
/// reads it — the same on all three platforms.
pub fn named_workspace_path(name: &str) -> std::path::PathBuf {
    #[cfg(windows)]
    let root = std::path::Path::new(r"C:\");
    #[cfg(not(windows))]
    let root = std::path::Path::new("/");
    root.join(name)
}

pub fn rendered_rows(render: impl FnOnce(&mut Frame<'_>)) -> Vec<String> {
    rendered_rows_at(80, 15, render)
}

pub fn rendered_application_rows(application: &Application) -> Vec<String> {
    rendered_rows(|frame| application.render(frame))
}

pub fn rendered_application_buffer(application: &Application, width: u16, height: u16) -> Buffer {
    let mut terminal =
        Terminal::new(TestBackend::new(width, height)).expect("create test terminal");
    terminal
        .draw(|frame| application.render(frame))
        .expect("render headless TUI application");
    terminal.backend().buffer().clone()
}

/// The frame an Application draws, as it stood before ratatui diffed it for
/// the terminal: a cell an image is drawn over still says it is skipped,
/// which the terminal's own buffer never learns.
pub fn rendered_application_frame(application: &Application, width: u16, height: u16) -> Buffer {
    let mut terminal =
        Terminal::new(TestBackend::new(width, height)).expect("create test terminal");
    terminal
        .draw(|frame| application.render(frame))
        .expect("render headless TUI application")
        .buffer
        .clone()
}

pub fn rendered_application_cursor_at(
    application: &Application,
    width: u16,
    height: u16,
) -> Position {
    let mut terminal =
        Terminal::new(TestBackend::new(width, height)).expect("create test terminal");
    terminal
        .draw(|frame| application.render(frame))
        .expect("render headless TUI application");
    terminal
        .get_cursor_position()
        .expect("read rendered cursor position")
}

/// The text this frame draws on `background`, within `columns` of each row. A
/// surface draws the row the reader is on highlighted while it holds the keys
/// and dimly once they have gone elsewhere, so the two backgrounds tell where
/// the selection is from where the keys are, and each is read by naming one.
pub fn text_on(
    application: &Application,
    background: Color,
    (width, height): (u16, u16),
    columns: std::ops::Range<u16>,
) -> String {
    let buffer = rendered_application_buffer(application, width, height);
    (0..height)
        .map(|row| {
            columns
                .clone()
                .filter_map(|column| buffer.cell((column, row)))
                .filter(|cell| cell.bg == background)
                .map(Cell::symbol)
                .collect::<String>()
        })
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn buffer_rows(buffer: &Buffer) -> Vec<String> {
    buffer
        .content()
        .chunks(buffer.area.width as usize)
        .map(|row| row.iter().map(Cell::symbol).collect::<String>())
        .collect()
}

pub fn text_position(buffer: &Buffer, needle: &str) -> (u16, u16) {
    for (y, row) in buffer_rows(buffer).into_iter().enumerate() {
        if let Some(byte_offset) = row.find(needle) {
            return (
                row[..byte_offset].chars().count() as u16,
                y.try_into().expect("row fits terminal coordinates"),
            );
        }
    }
    panic!("rendered frame did not contain {needle:?}");
}

pub fn rendered_row(rows: &[String], needle: &str) -> usize {
    rows.iter()
        .position(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("rendered frame did not contain {needle:?}"))
}

/// A ready Server's health. Its Server has already been onboarded, so no
/// test opens on Onboarding; a test of Onboarding itself says otherwise with
/// [`Health::with_onboarded`].
pub fn ready_health(instance_id: Uuid, pid: u32) -> Health {
    Health::new(
        ServerIdentity {
            instance_id,
            pid,
            protocol_version: 1,
            build_identity: "shaman@test".to_owned(),
        },
        LifecycleState::Ready,
    )
    .with_onboarded(true)
}

pub fn fixture_instance_id() -> Uuid {
    Uuid::parse_str("c2f03bd2-b177-4e73-b33a-1fb4f3a8d002").expect("parse fixture instance ID")
}

/// Panda's roles on the unprobed indexed terminal used by most rendering fixtures.
pub struct IndexedPanda {
    pub primary: Color,
    pub secondary: Color,
    pub open_title: Color,
    pub text: Color,
    pub muted: Color,
    pub panel: Color,
    pub element: Color,
    pub border: Color,
    pub error: Color,
    pub warning: Color,
    pub success: Color,
    pub info: Color,
}

pub const PANDA: IndexedPanda = IndexedPanda {
    primary: Color::Indexed(39),
    secondary: Color::Indexed(211),
    open_title: Color::Indexed(50),
    text: Color::Indexed(254),
    muted: Color::Indexed(243),
    panel: Color::Indexed(236),
    element: Color::Indexed(237),
    border: Color::Indexed(238),
    error: Color::Indexed(197),
    warning: Color::Indexed(215),
    success: Color::Indexed(50),
    info: Color::Indexed(111),
};

/// What a Serving Server keeps of the Peer named `peer_name` that spawned a
/// peer-owned remote Subagent from its Session `parent`.
pub fn remote_parent(
    peer_name: &str,
    parent: shaman::protocol::SessionId,
) -> shaman::protocol::RemoteParent {
    shaman::protocol::RemoteParent {
        peer_fingerprint: format!("{peer_name}-key"),
        peer_name: peer_name.to_owned(),
        parent_session_id: parent,
        root_session_id: parent,
        delegator_name: None,
        subagent_name: None,
        ancestor_depth: 1,
        origin_max_depth: 3,
        origin_max_concurrent: 4,
        forge: Default::default(),
    }
}

pub fn connected_application(workspace: &std::path::Path) -> Application {
    connected_application_with_terminal_facts(workspace, TerminalFacts::default())
}

pub fn connected_application_with_terminal_facts(
    workspace: &std::path::Path,
    terminal_facts: TerminalFacts,
) -> Application {
    let instance_id = fixture_instance_id();
    let mut application = Application::new(workspace, terminal_facts);
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(instance_id, 42_424),
        )))
        .expect("connect application");
    application
}

/// A connected client whose Server reports `workspace` as the home it
/// resolved, which is the isolated-home case `WorkspacePaths::from_home`
/// already exists to serve.
///
/// Any rendering test that draws a Workspace path on a fixed-width surface
/// wants this. `tempfile::tempdir` answers `/tmp/.tmpXXXXXX` on Linux —
/// fifteen columns — but `C:\Users\you\AppData\Local\Temp\.tmpXXXXXX` on
/// Windows, roughly forty. The Session picker's popup is a fixed width however
/// wide the terminal is drawn, so it cannot be rescued by rendering wider: a
/// long Workspace path simply spends the columns the Title needs, and the
/// Title the assertion looks for truncates away. Declaring the fixture root as
/// the Server's home abbreviates every path beneath it to `~`, `~/studio`, and
/// so on — short, deterministic, and the same shape on all three platforms.
pub fn connected_application_homed(workspace: &std::path::Path) -> Application {
    let mut application = Application::new(workspace, TerminalFacts::default());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(fixture_instance_id(), 42_424)
                .with_workspace_paths(shaman::paths::workspace_paths_from_home(Some(workspace))),
        )))
        .expect("connect application");
    application
}

/// What a transition asking for one Setting mutation is compared with: the
/// mutation alone, whatever request the Application sent it under.
#[derive(Debug)]
pub struct MutatesSetting(pub SettingMutation);

impl PartialEq<MutatesSetting> for ApplicationTransition {
    fn eq(&self, expected: &MutatesSetting) -> bool {
        matches!(
            self,
            ApplicationTransition::MutateSetting { mutation, .. } if *mutation == expected.0
        )
    }
}

/// Hands the client the effective-settings snapshot the server answers with,
/// which is how every Setting a rendering test leans on comes into force.
pub fn deliver_settings(
    application: &mut Application,
    settings: EffectiveSettings,
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings,
                pinned: Default::default(),
                diagnostics: Vec::new(),
            },
        )))
        .expect("receive the effective-settings snapshot")
}

/// The Server tells the Client its Serving listener stands as `state`, as it
/// does after every connect and as that changes.
pub fn deliver_listener(application: &mut Application, state: shaman::protocol::ListenerState) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ServingListener(
            state, true,
        )))
        .expect("receive how the serving listener stands");
}

/// Opens `/serve` and begins an Invite there, answering the preparation the
/// Server is asked for: the view it opens on asks for nothing.
pub fn begin_invite(application: &mut Application) -> shaman::tui::ServeRequest {
    begin_delivery(application, 'i')
}

pub fn begin_delivery(application: &mut Application, key: char) -> shaman::tui::ServeRequest {
    type_terminal_text(application, "/serve");
    let mut press = |code| {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
            .expect("handle a key in /serve")
    };
    assert_eq!(
        press(KeyCode::Enter),
        ApplicationTransition::Continue,
        "/serve opens on what stands, asking nothing of the server"
    );
    let mut transition = press(KeyCode::Char(key));
    if transition == ApplicationTransition::Continue {
        transition = press(KeyCode::Enter);
    }
    let ApplicationTransition::BeginServing { request, .. } = transition else {
        panic!("i has the server prepare serving for an invite");
    };
    request
}

/// The Invite asked for where `ways` are chosen, and nothing is changed of what
/// whoever redeems it may do.
pub fn offering(ways: Vec<shaman::protocol::Way>) -> shaman::protocol::IssueInviteRequest {
    let network = ways.iter().find_map(|w| match w {
        shaman::protocol::Way::Direct(a) => Some(shaman::protocol::ReviewedNetwork {
            listener: std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, a.port())),
            udp: None,
            automatic: true,
        }),
        _ => None,
    });
    let mut request = shaman::protocol::IssueInviteRequest::offering(ways);
    request.reviewed_invite = Some(0);
    request.reviewed_network = network;
    request
        .granting(shaman::protocol::PeerGrantPreset::Operate.grant())
        .with_reviewed_sharing(true, false, false)
}

/// Sizes a surface is read at: roomy, ordinary, and narrow.
pub const SIZES: [(u16, u16); 3] = [(140, 40), (90, 24), (48, 24)];

/// What the rightmost pane of the frame at `size` says, the innermost box of it
/// or what stands beside no box, as one run of prose however narrow it wrapped.
pub fn said(application: &Application, size: (u16, u16)) -> String {
    rendered_application_rows_at(application, size.0, size.1)
        .iter()
        .filter_map(|row| row.rsplit('│').find(|part| !part.trim().is_empty()))
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Checks that the frame says `wanted` at each of [`SIZES`].
#[track_caller]
pub fn assert_says(application: &Application, wanted: &str) {
    for size in SIZES {
        let said = said(application, size);
        assert!(said.contains(wanted), "{wanted:?} at {size:?}: {said}");
    }
}

/// Checks that it says `unwanted` at none of them.
#[track_caller]
pub fn assert_says_nothing_of(application: &Application, unwanted: &str) {
    for size in SIZES {
        let said = said(application, size);
        assert!(!said.contains(unwanted), "{unwanted:?} at {size:?}: {said}");
    }
}

/// The Server tells the Client the Peers it has enrolled, as it does after
/// every connect and as that changes.
pub fn deliver_peers(application: &mut Application, peers: Vec<shaman::protocol::Peer>) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Peers(peers)))
        .expect("receive the peers enrolled");
}

/// The Server tells the Client how each Remote it is paired with stands, and
/// what each lets this side do there.
pub fn deliver_remotes(
    application: &mut Application,
    remotes: Vec<shaman::protocol::Remote>,
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Remotes(remotes)))
        .expect("receive the remotes paired")
}

/// The Client has nothing remembered from its last run, and the Landing's
/// Server says it gives a Session naming no Agent `selection`.
#[track_caller]
pub fn begins_with(application: &mut Application, selection: shaman::protocol::AgentSelection) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::LandingMemory(
            Box::default(),
        )))
        .expect("hear that nothing is remembered");
    let request = application
        .client_model()
        .new_session_agent_wanted()
        .expect("the Client wants to know");
    application
        .handle_event(ApplicationEvent::NewSessionAgentRead {
            request,
            said: Some(shaman::protocol::NewSessionAgent::Agent(selection)),
        })
        .expect("hear what the Server gives");
}

/// Reveals a Sidebar the reader has closed, `origin` answering what it is
/// asked for with `sessions` and every other Server with none.
#[track_caller]
pub fn reveal_sidebar_listing(
    application: &mut Application,
    origin: &shaman::protocol::Origin,
    mut sessions: Vec<shaman::protocol::SessionListItem>,
) {
    let requests = match application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SidebarToggle,
        )))
        .expect("reveal the sidebar")
    {
        ApplicationTransition::ListSessions(request) => vec![request],
        ApplicationTransition::ReconcileCatalogOrigins { requests, .. } => requests,
        other => panic!("revealing the sidebar asks for its sessions, not {other:?}"),
    };
    assert!(requests.iter().any(|request| request.origin() == origin));
    for request in requests {
        let sessions = if request.origin() == origin {
            std::mem::take(&mut sessions)
        } else {
            Vec::new()
        };
        application
            .handle_event(ApplicationEvent::SessionsListed { request, sessions })
            .expect("hydrate the sidebar");
    }
}

/// A Remote called `name` that answers and lets this side do what `grant`
/// says; one older than Grants says nothing of it.
pub fn remote_granting(
    name: &str,
    grant: Option<shaman::protocol::PeerGrant>,
) -> shaman::protocol::Remote {
    let shaman::protocol::StatedGrant {
        capabilities,
        posture_ceiling,
    } = grant.map(Into::into).unwrap_or_default();
    shaman::protocol::Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: format!("{name}-fingerprint"),
        ways: Vec::new(),
        status: shaman::protocol::RemoteStatus::Available,
        icon: None,
        capabilities,
        posture_ceiling,
        identity: None,
        network_sharing: Default::default(),
    }
}

/// A Serving listener listening at `port` of every address.
pub fn open_at(port: u16) -> shaman::protocol::ListenerState {
    shaman::protocol::ListenerState::Open {
        address: std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)),
    }
}

// The Sidebar as a rendering test reads it: the column's own geometry, what its
// selector says, and the new-Session affordance beside it. Every test that
// reads a Sidebar shares these, because the geometry is the frame's rather
// than any one area's.

/// Wide enough for the Sidebar and a main view both.
pub const SIDEBAR_WIDE: u16 = 100;

/// Tall enough that the rows a press lands on are drawn.
pub const SIDEBAR_PRESS_HEIGHT: u16 = 20;

/// The screen row the selector and its new-Session affordance share, which is
/// the line under the Sidebar's search box.
pub const SELECTOR_ROW: u16 = 1;

/// What the new-Session affordance is drawn as, beside the selector on its own
/// line.
pub const NEW_SESSION: char = '+';

/// The Sidebar's own columns of one rendered row, trimmed of the padding that
/// holds them apart from the main view beside them.
pub fn sidebar_column(row: &str) -> String {
    row.chars()
        .take_while(|character| *character != '\u{2502}')
        .collect::<String>()
        .trim()
        .to_owned()
}

pub fn drawn_in_sidebar(rows: &[String], needle: &str) -> bool {
    rows.iter().any(|row| sidebar_column(row).contains(needle))
}

/// What the selector says, read off the label region of the line it shares
/// with the new-Session affordance.
pub fn selector_label(rows: &[String]) -> String {
    sidebar_column(&rows[usize::from(SELECTOR_ROW)])
        .trim_end_matches(NEW_SESSION)
        .trim_end()
        .to_owned()
}

/// Presses the new-Session affordance the way a pointer does: at the right of
/// the selector's own line, read off the frame so it lands where the reader
/// would point.
pub fn press_new_session(application: &mut Application) -> ApplicationTransition {
    let rows = rendered_application_rows_at(application, SIDEBAR_WIDE, SIDEBAR_PRESS_HEIGHT);
    let column = rows[usize::from(SELECTOR_ROW)]
        .chars()
        .position(|character| character == NEW_SESSION)
        .expect("the affordance is drawn beside the selector");
    click_mouse(
        application,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: column.try_into().expect("the column fits a screen column"),
            row: SELECTOR_ROW,
            modifiers: KeyModifiers::NONE,
        },
    )
    .expect("press the new-session affordance")
}

/// The Workspace resolution `transition` asks of a Server, if it asks one: the Origin
/// asked, the surface its answer is delivered to, the request's id, and
/// the request. A Workspace chosen in the picker, which lets go of the open
/// Session, is answered as the picker's.
pub fn workspace_resolution(
    transition: &ApplicationTransition,
) -> Option<(
    Origin,
    WorkspaceResolutionSurface,
    u64,
    ResolveWorkspaceRequest,
)> {
    match transition {
        ApplicationTransition::ResolveWorkspace {
            origin,
            surface,
            request_id,
            request,
        } => Some((origin.clone(), *surface, *request_id, request.clone())),
        ApplicationTransition::DetachSessionAndResolveWorkspace {
            origin,
            request_id,
            request,
        } => Some((
            origin.clone(),
            WorkspaceResolutionSurface::WorkspacePicker,
            *request_id,
            request.clone(),
        )),
        _ => None,
    }
}

/// Answers a Workspace resolution transition the way the local Server would.
/// Rendering tests stay at the Application seam: they deliver the server's
/// visible answer rather than reaching into picker or Sidebar state.
pub fn answer_workspace_resolution(
    application: &mut Application,
    transition: ApplicationTransition,
) -> ApplicationTransition {
    let Some((origin, surface, request_id, request)) = workspace_resolution(&transition) else {
        return transition;
    };
    let base = request
        .base
        .unwrap_or_else(|| std::env::current_dir().expect("read test current directory"));
    let named = base.join(request.path);
    let result = shaman::paths::canonical(named)
        .map_err(|_| "No directory there".to_owned())
        .and_then(|path| {
            path.is_dir()
                .then_some(shaman::protocol::ResolvedWorkspace::directory(path))
                .ok_or_else(|| "Not a directory".to_owned())
        });
    application
        .handle_event(ApplicationEvent::WorkspaceResolved {
            origin,
            surface,
            request_id,
            result,
        })
        .expect("deliver the server's workspace resolution")
}

/// Has the Landing, moved to a machine it has yet to find where to stand on,
/// find `directory` there: no Prompt begins a Session there until then.
pub fn landing_is_resolved(application: &mut Application, directory: &std::path::Path) {
    landing_is_found(
        application,
        shaman::protocol::ResolvedWorkspace::directory(directory.to_path_buf()),
    );
}

/// As [`landing_is_resolved`], its Server answering that it stands in `place`:
/// the Workspace last chosen on that machine, as the Client is told it is.
pub fn landing_is_found(application: &mut Application, place: shaman::protocol::ResolvedWorkspace) {
    let origin = application.client_model().landing_origin().clone();
    last_chosen(application, &[(origin, &place.workspace)]);
    landing_server_answers(application, place);
}

/// Tells the Client as it opens which Workspace was last chosen on each
/// machine, those paired with listed already.
pub fn last_chosen(application: &mut Application, chosen: &[(Origin, &Workspace)]) {
    use shaman::protocol::{LandingChoice, LandingMachine, LandingMemory, LandingWorkspace};
    let mut memory = LandingMemory::default();
    for (origin, workspace) in chosen {
        let machine = match origin.remote_name() {
            Some(name) => LandingMachine::Remote {
                fingerprint: application
                    .client_model()
                    .remotes()
                    .named(name)
                    .expect("the remote is listed")
                    .fingerprint
                    .clone(),
            },
            None => LandingMachine::ThisMachine,
        };
        memory.remember(LandingChoice::Workspace(LandingWorkspace {
            machine,
            workspace_id: workspace.id.clone(),
            path: workspace.path.clone(),
        }));
    }
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::LandingMemory(
            Box::new(memory),
        )))
        .expect("tell what was chosen");
}

/// The Landing's Server answers that it stands in `place`, having been asked
/// since anything was last taken of what the Application asks again.
pub fn landing_server_answers(
    application: &mut Application,
    place: shaman::protocol::ResolvedWorkspace,
) {
    let landing = application.client_model().landing_origin().clone();
    let asked = application.take_asked_again();
    let request_id = asked
        .iter()
        .find_map(|asked| match asked {
            ApplicationTransition::ResolveWorkspace {
                origin,
                surface: shaman::tui::WorkspaceResolutionSurface::Landing,
                request_id,
                ..
            } if *origin == landing => Some(*request_id),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the landing's server is asked: {asked:?}"));
    application
        .handle_event(ApplicationEvent::WorkspaceResolved {
            origin: landing,
            surface: shaman::tui::WorkspaceResolutionSurface::Landing,
            request_id,
            result: Ok(place),
        })
        .expect("resolve where the landing stands");
}

/// The reader chooses `workspace` in the Workspace Picker, on the machine the
/// Landing stands on, and its Server answers.
pub fn workspace_is_chosen(application: &mut Application, workspace: &Workspace) {
    let ApplicationTransition::ListWorkspaces(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            shaman::tui::SemanticCommandId::WorkspaceList,
        )))
        .expect("open the workspace picker")
    else {
        panic!("opening the picker lists the workspaces");
    };
    application
        .handle_event(ApplicationEvent::WorkspacesListed {
            request,
            listing: workspace_listing(vec![workspace.clone()]),
        })
        .expect("list the one workspace");
    type_terminal_text(
        application,
        &workspace
            .path
            .file_name()
            .expect("it is named")
            .to_string_lossy(),
    );
    let ApplicationTransition::DetachSessionAndResolveWorkspace {
        origin, request_id, ..
    } = key(application, KeyCode::Enter)
    else {
        panic!("choosing a workspace asks its server to resolve it");
    };
    application
        .handle_event(ApplicationEvent::WorkspaceResolved {
            origin,
            surface: shaman::tui::WorkspaceResolutionSurface::WorkspacePicker,
            request_id,
            result: Ok(shaman::protocol::ResolvedWorkspace {
                workspace: workspace.clone(),
                ..shaman::protocol::ResolvedWorkspace::directory(workspace.path.clone())
            }),
        })
        .expect("resolve the workspace");
}

/// The Landing's machine lists no Workspace, and no Session worked in any.
pub fn nothing_is_there(application: &mut Application) {
    let landing = application.client_model().landing_origin().clone();
    let mut asked = Vec::new();
    for event in [
        ManagedEvent::WorkspaceListing(workspace_listing(Vec::new())),
        // Has the Sessions there listed anew.
        ManagedEvent::SessionCreated(shaman::protocol::SessionCreated {
            session_id: SessionId::new(),
        }),
    ] {
        asked.push(
            application
                .handle_event(ApplicationEvent::OriginCatalog {
                    origin: landing.clone(),
                    event,
                })
                .expect("tell what is there"),
        );
        asked.extend(application.take_asked_again());
    }
    let request = asked
        .into_iter()
        .filter_map(|asked| match asked {
            ApplicationTransition::ListSessions(request) if *request.origin() == landing => {
                Some(request)
            }
            _ => None,
        })
        .next_back()
        .expect("the sessions there are asked for");
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: Vec::new(),
        })
        .expect("list no session");
}

pub fn enter_session(
    application: &mut Application,
    workspace: &std::path::Path,
) -> (SessionId, SessionSnapshot) {
    if application.client_model().landing_is_being_found() {
        landing_is_resolved(application, workspace);
    }
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Initial prompt".to_owned(),
        )))
        .expect("type initial prompt");
    let ApplicationTransition::CreateSession(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit initial prompt")
    else {
        panic!("landing submission should create a session");
    };
    let session_id = SessionId::new();
    let snapshot = failed_session_snapshot(
        session_id,
        request.prompt.id,
        &request.prompt.text,
        workspace,
    );
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            snapshot.clone(),
        )))
        .expect("enter created session");
    (session_id, snapshot)
}

pub fn enter_active_session(
    application: &mut Application,
    workspace: &std::path::Path,
) -> (SessionId, SessionSnapshot, TurnId) {
    let (session_id, mut snapshot) = enter_session(application, workspace);
    let prompt_id = PromptId::new();
    let turn_id = TurnId::new();
    let message_id = MessageId::new();
    snapshot.revision = SessionRevision(2);
    snapshot.session.status = SessionStatus::Active;
    let started_at = SessionTimestamp::now();
    snapshot.session.working_since = Some(started_at);
    snapshot.prompts.push(Prompt {
        id: prompt_id,
        text: "Long-running work".to_owned(),
        delivery: PromptDelivery::Steer,
        admission_order: PromptOrder(2),
        status: PromptStatus::Delivered,
        withdrawal: None,
        taken: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        author: None,
        refused_in: None,
    });
    snapshot.turns.push(Turn {
        id: turn_id,
        prompt_id: Some(prompt_id),
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Active,
        started_at: Some(started_at),
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    });
    snapshot.messages.push(Message {
        id: message_id,
        turn_id,
        role: MessageRole::User,
        status: MessageStatus::Completed,
        content: "Long-running work".to_owned(),
        pictures: Vec::new(),
        truncated: false,
        model: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        author: None,
    });
    snapshot
        .transcript
        .push(TranscriptItem::Message { message_id });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach active session");
    (session_id, snapshot, turn_id)
}

pub fn failed_session_snapshot(
    session_id: SessionId,
    prompt_id: PromptId,
    text: &str,
    workspace: &std::path::Path,
) -> SessionSnapshot {
    let delivered = FailedTurnFixture::new(prompt_id, text, PromptOrder::INITIAL);
    let transcript = delivered.transcript();
    SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: String::new(),
        title_pending: false,
        icon: None,
        session: Session {
            pending_move: None,
            checkout: None,
            context_fill: None,
            prompt_cache: None,
            id: session_id,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.to_owned(),
            },
            workspace: Workspace::directory(workspace.to_owned()),
            agent_selection: None,
            agent_selection_availability: ModelAvailability::Available,
            approval_posture: None,
            status: SessionStatus::Idle,
            working_since: None,
            monitoring_since: None,
            parent: None,
            remote_parent: None,
        },
        revision: SessionRevision::INITIAL,
        prompts: vec![delivered.prompt],
        turns: vec![delivered.turn],
        messages: vec![delivered.message],
        activities: vec![delivered.activity],
        transcript,
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: shaman::protocol::SessionRevision(0),
        watches: Vec::new(),
        waiting_on_subagents: None,
        current_model: None,
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        attachments: Vec::new(),
        queued_delegations: 0,
    }
}

pub fn model_descriptor(
    provider: &str,
    id: &str,
    display_name: &str,
    is_default: bool,
    availability: ModelAvailability,
) -> ModelDescriptor {
    ModelDescriptor {
        provider: ProviderId::new(provider),
        id: ModelId::new(id),
        display_name: display_name.to_owned(),
        description: format!("{display_name} description"),
        is_default,
        availability,
        options: Vec::new(),
        details: Default::default(),
    }
}

pub fn selected_session_snapshot(
    session_id: SessionId,
    workspace: &std::path::Path,
    selection: AgentSelection,
) -> SessionSnapshot {
    SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: String::new(),
        title_pending: false,
        icon: None,
        session: Session {
            pending_move: None,
            checkout: None,
            context_fill: None,
            prompt_cache: None,
            id: session_id,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.to_owned(),
            },
            workspace: Workspace::directory(workspace.to_owned()),
            agent_selection: Some(selection),
            agent_selection_availability: ModelAvailability::Available,
            approval_posture: None,
            status: SessionStatus::Idle,
            working_since: None,
            monitoring_since: None,
            parent: None,
            remote_parent: None,
        },
        revision: SessionRevision::INITIAL,
        prompts: Vec::new(),
        turns: Vec::new(),
        messages: Vec::new(),
        activities: Vec::new(),
        transcript: Vec::new(),
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: shaman::protocol::SessionRevision(0),
        watches: Vec::new(),
        waiting_on_subagents: None,
        current_model: None,
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        attachments: Vec::new(),
        queued_delegations: 0,
    }
}

pub fn navigable_session_snapshot(
    session_id: SessionId,
    workspace: &std::path::Path,
    section_count: usize,
) -> SessionSnapshot {
    let mut snapshot = SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: String::new(),
        title_pending: false,
        icon: None,
        session: Session {
            pending_move: None,
            checkout: None,
            context_fill: None,
            prompt_cache: None,
            id: session_id,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.to_owned(),
            },
            workspace: Workspace::directory(workspace.to_owned()),
            agent_selection: None,
            agent_selection_availability: ModelAvailability::Available,
            approval_posture: None,
            status: SessionStatus::Idle,
            working_since: None,
            monitoring_since: None,
            parent: None,
            remote_parent: None,
        },
        revision: SessionRevision::INITIAL,
        prompts: Vec::new(),
        turns: Vec::new(),
        messages: Vec::new(),
        activities: Vec::new(),
        transcript: Vec::new(),
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: shaman::protocol::SessionRevision(0),
        watches: Vec::new(),
        waiting_on_subagents: None,
        current_model: None,
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        attachments: Vec::new(),
        queued_delegations: 0,
    };
    for section in 1..=section_count {
        let prompt_id = PromptId::new();
        let turn_id = TurnId::new();
        let user_message_id = MessageId::new();
        let agent_message_id = MessageId::new();
        snapshot.prompts.push(Prompt {
            id: prompt_id,
            text: format!("Prompt section {section}"),
            delivery: PromptDelivery::Steer,
            admission_order: PromptOrder(section as u64),
            status: PromptStatus::Delivered,
            withdrawal: None,
            taken: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            author: None,
            refused_in: None,
        });
        snapshot.turns.push(Turn {
            id: turn_id,
            prompt_id: Some(prompt_id),
            compaction_requested: None,
            agent: None,
            status: TurnStatus::Completed,
            started_at: None,
            settled_at: None,
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        });
        snapshot.messages.extend([
            Message {
                id: user_message_id,
                turn_id,
                role: MessageRole::User,
                status: MessageStatus::Completed,
                content: format!("Prompt section {section}"),
                pictures: Vec::new(),
                truncated: false,
                model: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                author: None,
            },
            Message {
                id: agent_message_id,
                turn_id,
                role: MessageRole::Agent,
                status: MessageStatus::Completed,
                content: format!(
                    "## Agent section {section}\n\nA multiline Markdown response for section {section}."
                ),
                pictures: Vec::new(),
                truncated: false,
                model: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                author: None,
            },
        ]);
        snapshot.transcript.extend([
            TranscriptItem::Message {
                message_id: user_message_id,
            },
            TranscriptItem::Message {
                message_id: agent_message_id,
            },
        ]);
    }
    snapshot
}

pub struct FailedTurnFixture {
    pub prompt: Prompt,
    turn: Turn,
    message: Message,
    activity: Activity,
}

impl FailedTurnFixture {
    pub fn new(prompt_id: PromptId, text: &str, admission_order: PromptOrder) -> Self {
        let turn_id = TurnId::new();
        Self {
            prompt: Prompt {
                id: prompt_id,
                text: text.to_owned(),
                delivery: PromptDelivery::Steer,
                admission_order,
                status: PromptStatus::Delivered,
                withdrawal: None,
                taken: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                author: None,
                refused_in: None,
            },
            turn: Turn {
                id: turn_id,
                prompt_id: Some(prompt_id),
                compaction_requested: None,
                agent: None,
                status: TurnStatus::Failed,
                started_at: None,
                settled_at: None,
                last_output_at: None,
                usage: None,
                cost: None,
                cost_basis: None,
                cost_details: None,
                model_shares: Vec::new(),
            },
            message: Message {
                id: MessageId::new(),
                turn_id,
                role: MessageRole::User,
                status: MessageStatus::Completed,
                content: text.to_owned(),
                pictures: Vec::new(),
                truncated: false,
                model: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                author: None,
            },
            activity: Activity::Error {
                id: ActivityId::new(),
                turn_id,
                text: "No agent is selected".to_owned(),
            },
        }
    }

    fn transcript(&self) -> Vec<TranscriptItem> {
        vec![
            TranscriptItem::Message {
                message_id: self.message.id,
            },
            TranscriptItem::Activity {
                activity_id: self.activity.id(),
            },
        ]
    }

    pub fn into_changes(self) -> Vec<SessionChange> {
        vec![
            SessionChange::PromptAdded {
                prompt: self.prompt,
            },
            SessionChange::TurnAdded { turn: self.turn },
            SessionChange::MessageAdded {
                message: self.message,
            },
            SessionChange::ActivityAdded {
                activity: self.activity,
            },
        ]
    }
}

/// Sends a complete click, retaining right-button actions on Down.
pub fn click_mouse(
    application: &mut Application,
    mut mouse: MouseEvent,
) -> anyhow::Result<ApplicationTransition> {
    let transition = application.handle_terminal_event(InputEvent::Mouse(mouse))?;
    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
        mouse.kind = MouseEventKind::Up(MouseButton::Left);
        application.handle_terminal_event(InputEvent::Mouse(mouse))
    } else {
        Ok(transition)
    }
}

/// Invokes a semantic command the way a keybinding, a slash command, or a
/// future plugin does — through the command itself rather than a key table.
pub fn invoke(app: &mut Application, command: SemanticCommandId) -> ApplicationTransition {
    app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
        command,
    )))
    .expect("invoke a semantic command")
}

/// Presses one unmodified key through the production input routing.
pub fn key(app: &mut Application, code: KeyCode) -> ApplicationTransition {
    app.handle_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
        .expect("deliver a key press")
}

/// One Approval Activity, in whatever state of its life a test needs it.
pub fn approval_activity(
    turn_id: TurnId,
    subject: ApprovalSubject,
    reason: Option<&str>,
    outcome: ApprovalOutcome,
    decision: Option<Decision>,
) -> Activity {
    Activity::Approval {
        id: ActivityId::new(),
        turn_id,
        approval: Approval {
            id: ApprovalId::new(),
            subject,
            reason: reason.map(str::to_owned),
        },
        tool_activity_id: None,
        detail_truncated: false,
        outcome,
        decision,
        follow_up_error: None,
        asked_at: None,
    }
}

/// Records an Activity in both the Activity list and the Transcript, which is
/// how a Session's own projection carries one.
pub fn add_activity(snapshot: &mut SessionSnapshot, activity: Activity) {
    let activity_id = activity.id();
    snapshot.activities.push(activity);
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id });
}

/// Records one pending Questionnaire asking a single freeform Question.
pub fn add_request(snapshot: &mut SessionSnapshot, turn_id: TurnId, text: &str) -> QuestionnaireId {
    let id = QuestionnaireId::new();
    let activity_id = ActivityId::new();
    snapshot.activities.push(Activity::Questionnaire {
        id: activity_id,
        turn_id,
        questionnaire: Questionnaire {
            id,
            questions: vec![Question {
                id: "question".into(),
                title: None,
                text: text.into(),
                choices: vec![],
                multiple: false,
                freeform: true,
                combine_freeform: false,
                secret: false,
                required: true,
            }],
        },
        outcome: QuestionnaireOutcome::Pending,
        answer: None,
        author: None,
        asked_at: None,
        settled_at: None,
    });
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    snapshot.revision.0 += 1;
    id
}

/// One readable Session as a listing surface receives it. The shape every
/// listing fixture in these tests needs, held in one place so a field added to
/// a Session Summary is answered once.
pub fn listed_session(
    session_id: SessionId,
    title: &str,
    workspace: &std::path::Path,
    created_at: u64,
    updated_at: u64,
) -> SessionListItem {
    SessionListItem::Readable(Box::new(SessionSummary {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        checkout_state: None,
        session: Session {
            pending_move: None,
            checkout: None,
            context_fill: None,
            prompt_cache: None,
            id: session_id,
            execution_directory: ExecutionDirectory {
                path: workspace.to_owned(),
            },
            workspace: Workspace::directory(workspace.to_owned()),
            agent_selection: None,
            agent_selection_availability: ModelAvailability::Available,
            approval_posture: None,
            status: SessionStatus::Idle,
            working_since: None,
            monitoring_since: None,
            parent: None,
            remote_parent: None,
        },
        title: title.to_owned(),
        title_pending: false,
        icon: None,
        settled_at: None,
        standing_inputs: Default::default(),
        total_usage: None,
        own_cost: None,
        created_at: SessionTimestamp(created_at),
        updated_at: SessionTimestamp(updated_at),
    }))
}

/// An Application whose Landing the reader has moved to the Remote named
/// `studio`, reached the way they reach it: through the Connect picker.
pub fn application_looking_at_studio() -> Application {
    let mut application = super::support::access_application();
    let studio = shaman::protocol::Remote {
        fingerprint: "studio-fingerprint".to_owned(),
        ways: vec![shaman::protocol::Way::Direct(
            "10.0.0.8:7777".parse().expect("parse the remote address"),
        )],
        ..remote_granting("studio", None)
    };
    deliver_remotes(&mut application, vec![studio.clone()]);
    type_terminal_text(&mut application, "/connect");
    key(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio]))
        .expect("list the paired remotes");
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "studio".to_owned(),
            result: Ok(shaman::protocol::RemoteHealth {
                protocol_version: Some(shaman::protocol::PROTOCOL_VERSION),
                status: shaman::protocol::RemoteStatus::Available,
                unreachable: None,
                wrong_pin: false,
                host: None,
            }),
        })
        .expect("probe the remote");
    key(&mut application, KeyCode::Down);
    key(&mut application, KeyCode::Enter);
    // What choosing it asks beside the move is no part of what a test begins
    // with.
    application.take_asked_again();
    application
}

/// The Remote `studio` has stopped answering, on its own catalog stream.
pub fn studio_stops_answering(
    application: &mut Application,
    attempt: u32,
    retry_in: std::time::Duration,
) {
    studio_stops_answering_because(application, attempt, retry_in, None);
}

/// The Remote `studio` has stopped answering, on its own catalog stream, for
/// `unreachable` where it is a reason its user can act on.
pub fn studio_stops_answering_because(
    application: &mut Application,
    attempt: u32,
    retry_in: std::time::Duration,
    unreachable: Option<shaman::protocol::UnreachableReason>,
) {
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: shaman::protocol::Origin::Remote("studio".to_owned()),
            event: ManagedEvent::Recovering(shaman::managed_client::RecoveryStatus {
                attempt,
                retry_in,
                unreachable,
            }),
        })
        .expect("take the remote's recovery");
}

/// This machine's own Server stops answering, as the managed client tells it
/// whether it crashed or is being replaced.
pub fn own_server_stops_answering(application: &mut Application) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::ZERO,
                unreachable: None,
            },
        )))
        .expect("lose this machine's server");
}

/// This machine's own Server answers as `instance`, after it stopped
/// answering: answers what the Application asks for it.
pub fn own_server_answers_as(
    application: &mut Application,
    instance: Uuid,
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(instance, 2),
        )))
        .expect("this machine's server answers")
}

/// This machine's own Server replaced, as the managed client tells it: it
/// stops answering, and an instance not heard before answers. Answers what
/// the Application asks for that answer.
pub fn own_server_replaced(application: &mut Application) -> ApplicationTransition {
    own_server_stops_answering(application);
    own_server_answers_as(application, Uuid::new_v4())
}

/// The grace period for one Origin's loss runs out, which is what lets the
/// loss be drawn at all.
pub fn grace_elapses(application: &mut Application, origin: shaman::protocol::Origin) {
    application
        .handle_event(ApplicationEvent::ReconnectGraceElapsed(origin))
        .expect("elapse the reconnect grace period");
}

/// Moves the pointer onto one cell with no button held, as a terminal that
/// reports any motion does, answering whether anything on screen changed.
pub fn point_at(application: &mut Application, (column, row): (u16, u16)) -> bool {
    application
        .take_terminal_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }))
        .expect("deliver pointer motion")
        .changed
}

/// Presses and releases the left button on one cell, as a click does.
pub fn left_click_at(
    application: &mut Application,
    (column, row): (u16, u16),
) -> ApplicationTransition {
    click_mouse(
        application,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
    )
    .expect("deliver a click")
}

pub fn access_ready(mut application: Application) -> Application {
    crate::support::drawn::access_snapshot(&mut application);
    application
}

pub fn access_application() -> Application {
    access_ready(Application::default())
}
