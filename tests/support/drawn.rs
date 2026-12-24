//! Driving a Client's Application from its keys and reading what it draws, for
//! a suite that follows something through to the screen. The TUI's own suite in
//! `crates/shaman-tui/tests/tui_local` shares it, so it names nothing of the
//! root package.
#![allow(dead_code)]

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame, Terminal,
    backend::TestBackend,
    buffer::{Buffer, Cell},
    style::Color,
};
use shaman_managed_client::ManagedEvent;
use shaman_protocol::{Health, LifecycleState, ServerIdentity};
use shaman_tui::{Application, ApplicationEvent, ApplicationTransition};
use uuid::Uuid;

pub fn rendered_rows_at(
    width: u16,
    height: u16,
    render: impl FnOnce(&mut Frame<'_>),
) -> Vec<String> {
    let mut terminal =
        Terminal::new(TestBackend::new(width, height)).expect("create test terminal");
    terminal
        .draw(render)
        .expect("render headless TUI application");
    let buffer = terminal.backend().buffer();
    buffer
        .content()
        .chunks(buffer.area.width as usize)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect()
}

pub fn rendered_application_rows_at(
    application: &Application,
    width: u16,
    height: u16,
) -> Vec<String> {
    rendered_rows_at(width, height, |frame| application.render(frame))
}

pub fn type_terminal_text(application: &mut Application, text: &str) {
    for character in text.chars() {
        assert_eq!(
            application
                .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char(character),
                    KeyModifiers::NONE,
                )))
                .expect("type terminal text"),
            ApplicationTransition::Continue
        );
    }
}

/// The last records of a local attachment before access actions become available.
pub fn access_snapshot(application: &mut Application) {
    for event in [
        ManagedEvent::Peers(vec![]),
        ManagedEvent::Remotes(vec![]),
        ManagedEvent::IdentityStanding(shaman_protocol::IdentityStanding {
            review: Some([1; 32]),
            backing: shaman_protocol::IdentityBacking::None,
            allow_software: None,
            release_build: false,
            blast_radius: Default::default(),
            startup_serving_blocked: None,
            runtime_permanent_failure: None,
            record: None,
            upgrade_offer: None,
            software_consent: None,
        }),
    ] {
        application
            .handle_event(ApplicationEvent::Managed(event))
            .unwrap();
    }
}

/// A Workspace directory whose [`path`](Self::path) is the canonical reading
/// — the one a launching client holds and the server roots Sessions at — so
/// an assertion comparing it against either means the same on every platform.
/// A raw tempdir path is canonical on Linux only by luck: macOS spells
/// `/var/folders/…` for `/private/var/folders/…`, and Windows resolves the
/// short 8.3 names a temporary directory is often reached through. It reads
/// through [`dunce::canonicalize`] so the fixture cannot answer a spelling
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

/// A Workspace directory for a rendering test, held canonical per
/// [`WorkspaceDir`]. It lives as long as the binding, the way a tempdir does.
pub fn workspace_dir() -> WorkspaceDir {
    let directory = tempfile::tempdir().expect("create workspace");
    let canonical =
        dunce::canonicalize(directory.path()).expect("canonicalize the workspace fixture");
    WorkspaceDir {
        _directory: directory,
        canonical,
    }
}

pub fn rendered_application_buffer(application: &Application, width: u16, height: u16) -> Buffer {
    let mut terminal =
        Terminal::new(TestBackend::new(width, height)).expect("create test terminal");
    terminal
        .draw(|frame| application.render(frame))
        .expect("render headless TUI application");
    terminal.backend().buffer().clone()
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

pub fn text_cell<'a>(buffer: &'a Buffer, needle: &str) -> &'a Cell {
    buffer
        .cell(text_position(buffer, needle))
        .expect("rendered text position is inside the buffer")
}

/// The rows of the user Message block whose first row reads `first`: every
/// row down to the last that opens with the block's gutter.
pub fn message_block(buffer: &Buffer, first: &str) -> (u16, Vec<String>) {
    let rows = buffer_rows(buffer);
    let start = rows
        .iter()
        .position(|row| row.contains(&format!("┃ {first}")))
        .unwrap_or_else(|| panic!("the message is drawn: {rows:#?}"));
    let gutter = rows[start]
        .find('┃')
        .expect("the block opens with its gutter");
    let block = rows[start..]
        .iter()
        .take_while(|row| row.get(gutter..).is_some_and(|rest| rest.starts_with('┃')))
        .map(|row| row.trim_end().to_owned())
        .collect();
    (u16::try_from(start).expect("row fits the terminal"), block)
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

/// This machine's own Server stops answering, as the managed client tells it
/// whether it crashed or is being replaced.
pub fn own_server_stops_answering(application: &mut Application) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            shaman_managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::ZERO,
                unreachable: None,
            },
        )))
        .expect("lose this machine's server");
}

pub fn rendered_rows(render: impl FnOnce(&mut Frame<'_>)) -> Vec<String> {
    rendered_rows_at(80, 15, render)
}

pub fn rendered_application_rows(application: &Application) -> Vec<String> {
    rendered_rows(|frame| application.render(frame))
}
