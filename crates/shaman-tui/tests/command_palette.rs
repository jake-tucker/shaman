//! The command palette through terminal events and the production renderer.
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use shaman_tui::{Application, ApplicationTransition};

fn key(app: &mut Application, code: KeyCode) -> ApplicationTransition {
    app.handle_terminal_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
        .unwrap()
}

fn type_terminal_text(app: &mut Application, text: &str) {
    for ch in text.chars() {
        key(app, KeyCode::Char(ch));
    }
}

fn rows(app: &Application, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(width as usize)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

fn screen(app: &Application) -> String {
    rows(app, 80, 20).join("\n")
}

fn shortcut(app: &mut Application, modifiers: KeyModifiers) {
    app.handle_terminal_event(Event::Key(KeyEvent::new(
        KeyCode::Char('p'),
        modifiers | KeyModifiers::SHIFT,
    )))
    .unwrap();
}

fn fallback(app: &mut Application) {
    app.handle_terminal_event(Event::Key(KeyEvent::new(
        KeyCode::Char('x'),
        KeyModifiers::CONTROL,
    )))
    .unwrap();
    key(app, KeyCode::Char('/'));
}

#[test]
fn shortcuts_toggle_the_palette_without_touching_the_draft() {
    let mut app = Application::default();
    type_terminal_text(&mut app, "keep this draft");
    for modifier in [KeyModifiers::CONTROL, KeyModifiers::SUPER] {
        shortcut(&mut app, modifier);
        let frame = screen(&app);
        assert!(
            frame.contains("Command palette") && frame.contains("New session"),
            "{frame}"
        );
        shortcut(&mut app, modifier);
        assert!(!screen(&app).contains("Command palette"));
    }
    fallback(&mut app);
    assert!(screen(&app).contains("Search commands"));
    key(&mut app, KeyCode::Esc);
    assert!(screen(&app).contains("keep this draft"));
}

#[test]
fn search_explains_disabled_commands_and_hands_off_to_the_chosen_picker() {
    let mut app = Application::default();
    fallback(&mut app);
    app.handle_terminal_event(Event::Paste("restart server".into()))
        .unwrap();
    assert!(screen(&app).contains("in the desktop app"));
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(screen(&app).contains("Command palette"));
    fallback(&mut app);
    assert!(!screen(&app).contains("Command palette"));
    fallback(&mut app);
    type_terminal_text(&mut app, "/themes");
    let frame = screen(&app);
    assert!(
        frame.contains("› Choose theme") && frame.contains("Ctrl+X T"),
        "{frame}"
    );
    key(&mut app, KeyCode::Enter);
    assert!(screen(&app).contains(" Themes "));
    shortcut(&mut app, KeyModifiers::CONTROL);
    assert!(!screen(&app).contains("Command palette"));
}

#[test]
fn navigation_wraps_and_pages_without_selecting_headers() {
    let mut app = Application::default();
    fallback(&mut app);
    assert!(screen(&app).contains("› New session"));
    key(&mut app, KeyCode::Up);
    let frame = screen(&app);
    assert!(frame.contains("› Invite a phone"), "{frame}");
    app.handle_terminal_event(Event::Key(KeyEvent::new(
        KeyCode::Char('n'),
        KeyModifiers::CONTROL,
    )))
    .unwrap();
    assert!(screen(&app).contains("› New session"));
    key(&mut app, KeyCode::PageDown);
    assert!(!screen(&app).contains("› New session"));
    key(&mut app, KeyCode::PageUp);
    assert!(screen(&app).contains("› New session"));
    type_terminal_text(&mut app, "rename");
    assert!(rows(&app, 42, 7).join("\n").contains("Open a session"));
}

fn mouse(
    app: &mut Application,
    kind: crossterm::event::MouseEventKind,
    column: u16,
    row: u16,
) -> ApplicationTransition {
    app.handle_terminal_event(Event::Mouse(crossterm::event::MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }))
    .unwrap()
}

#[test]
fn wheel_and_click_use_only_the_drawn_palette() {
    use crossterm::event::{MouseButton::Left, MouseEventKind::*};
    let mut app = Application::default();
    fallback(&mut app);
    assert!(screen(&app).contains("New session"));
    mouse(&mut app, ScrollDown, 30, 5);
    assert!(!screen(&app).contains("New session"));
    mouse(&mut app, Down(Left), 0, 0);
    mouse(&mut app, Up(Left), 0, 0);
    assert!(!screen(&app).contains("Command palette"));
    fallback(&mut app);
    let frame = rows(&app, 80, 20);
    let y = frame
        .iter()
        .position(|line| line.contains("New session"))
        .unwrap() as u16;
    mouse(&mut app, Down(Left), 16, y);
    assert_eq!(
        mouse(&mut app, Up(Left), 16, y),
        ApplicationTransition::DetachSession
    );
    assert!(!screen(&app).contains("Command palette"));
}

#[test]
fn clicking_a_disabled_row_selects_it_to_explain_why_it_cannot_run() {
    use crossterm::event::{MouseButton::Left, MouseEventKind::*};
    let mut app = Application::default();
    fallback(&mut app);
    let y = rows(&app, 80, 20)
        .iter()
        .position(|line| line.contains("Rename session"))
        .unwrap() as u16;
    mouse(&mut app, Down(Left), 16, y);
    mouse(&mut app, Up(Left), 16, y);
    let frame = screen(&app);
    assert!(
        frame.contains("› Rename session") && frame.contains("Open a session"),
        "{frame}"
    );
}

#[test]
fn very_short_terminals_keep_the_selection_visible() {
    let mut app = Application::default();
    fallback(&mut app);
    type_terminal_text(&mut app, "rename");
    for height in 1..5 {
        assert!(
            rows(&app, 44, height)
                .join("\n")
                .contains("Terminal too small")
        );
    }
    for height in 5..=7 {
        let frame = rows(&app, 44, height).join("\n");
        assert!(
            frame.contains("Rename session") && frame.contains("Open a session"),
            "{height}: {frame}"
        );
    }
}
