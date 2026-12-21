//! Driving a Client's Application from its keys and reading what it draws, for
//! a suite that follows something through to the screen.

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Frame, Terminal, backend::TestBackend};
use shaman::tui::{Application, ApplicationTransition};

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
    use shaman::{managed_client::ManagedEvent, tui::ApplicationEvent};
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
