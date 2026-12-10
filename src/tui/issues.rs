//! The Issues browser in the terminal: the keys it answers to, and what each
//! does to the shared [`IssuesBrowser`], which holds everything it means. The
//! terminal keeps only its columns, where it scrolled to, the caret in what
//! is typed, and where it drew things.
//!
//! The browser takes the place of the Sidebar, the main view and the Aside:
//! the inbox on the left, the reader in the middle and the inspector on the
//! right. A frame too narrow for three drops the inspector, whose acts the
//! reader's head then offers, and one too narrow for two shows the inbox or
//! the issue stepped into, one at a time. The Sidebar and the Aside are left
//! as they stood beneath it.

use std::{cell::Cell, time::Duration};

use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use shaman_client_model::{
    forge_guidance::GuidanceAction,
    issues::{
        ActiveSession, InspectorItem, IssueAt, IssuesBrowser, IssuesFocus, IssuesOutcome,
        IssuesSheet, StartFromIssue, TextField,
    },
};

pub use shaman_client_model::issues::{IssuesAnswer, IssuesAsk};

use super::{
    commands::{SemanticCommandId, is_leader},
    pointer_targets::PointerTargets,
    side_column::{FrameColumns, Side, SideColumn, lay_out},
    state::{Application, ApplicationTransition, CommandId, TuiState},
    text_layout::TextLayout,
};
use crate::protocol::{Outlook, SessionReference, SessionTimestamp};

/// How wide the inbox stands where the frame has room for it.
const INBOX_WIDTH: u16 = 34;
/// How wide the inspector stands.
const INSPECTOR_WIDTH: u16 = 30;
/// The narrowest frame the three parts share: below it the inspector goes.
pub(super) const THREE_COLUMNS_FROM: u16 = 118;
/// The narrowest frame the inbox and the reader share: below it one is shown
/// at a time.
pub(super) const TWO_COLUMNS_FROM: u16 = 88;
/// How many rows Page Up and Page Down move a reader nothing has been drawn
/// of.
const A_PAGE: usize = 10;
/// How many rows one turn of the wheel moves.
const WHEEL_ROWS: isize = 3;

/// What a frame drew that a pointer may act on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IssuesTarget {
    /// One of the three parts, which a press gives the keys.
    Part(IssuesFocus),
    /// The way back to the Sessions.
    Back,
    /// The way back to the inbox from an issue stepped into.
    Inbox,
    Search,
    Views,
    Origin,
    Filters,
    Issue(IssueAt),
    LoadMore,
    LoadOlder,
    Act(IssuesKey),
    Inspector(InspectorItem),
    /// Takes the issue's link from a Session.
    Unlink(SessionReference),
    /// What an error's guidance offers.
    Guidance(GuidanceAction),
    Link(String),
    /// A row of the sheet, by its place.
    SheetRow(usize),
    /// Somewhere on the sheet that does nothing.
    Sheet,
}

/// An act of the browser's a key names, and a label of the same name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IssuesKey {
    Refresh,
    New,
    Start,
    LinkSession,
    State,
    Labels,
    Assignees,
    Edit,
    Comment,
    React,
    Timeline,
    OpenOnTracker,
    /// More issues, or an issue's older comments.
    LoadMore,
    /// Opens this machine's Integrations settings, where what is wrong is
    /// put right there.
    Settings,
}

impl IssuesKey {
    /// Every act with the letter that stands for it: what the keys answer to
    /// and what the labels say, in one place.
    const LETTERS: [(Self, char); 14] = [
        (Self::Refresh, 'r'),
        (Self::New, 'n'),
        (Self::Start, 'S'),
        (Self::LinkSession, 'K'),
        (Self::State, 's'),
        (Self::Labels, 'l'),
        (Self::Assignees, 'a'),
        (Self::Edit, 'e'),
        (Self::Comment, 'c'),
        (Self::React, 'm'),
        (Self::Timeline, 't'),
        (Self::OpenOnTracker, 'o'),
        (Self::LoadMore, 'L'),
        (Self::Settings, 'i'),
    ];

    /// The act `letter` stands for. `+` files an issue too, as the head of
    /// the inbox marks it.
    fn of(letter: char) -> Option<Self> {
        if letter == '+' {
            return Some(Self::New);
        }
        Self::LETTERS
            .into_iter()
            .find_map(|(key, stands)| (stands == letter).then_some(key))
    }

    /// The letter as a label shows it: `[S]`.
    pub(super) fn hint(self) -> String {
        let letter = Self::LETTERS
            .into_iter()
            .find_map(|(key, letter)| (key == self).then_some(letter))
            .unwrap_or('?');
        format!("[{letter}]")
    }
}

/// Terminal commands scoped to the Issues browser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IssuesInputCommand {
    Act(IssuesKey),
    Search,
    Views,
    Filters,
    NextOrigin,
    NextView,
    PreviousView,
    /// Moves the keys to the next part on screen.
    NextPart(bool),
    FocusInbox,
    /// Moves the selection, the thread or the inspector's focus, by which
    /// part holds the keys.
    Move(isize),
    Page(isize),
    Edge(bool),
    /// Steps into the issue selected, or carries out what the inspector's
    /// focus stands on.
    Open,
    /// Takes the issue's link from the Session the inspector's focus stands
    /// on.
    Unlink,
    /// Opens the first picture or page the issue links, the one nearest the
    /// top of what is shown.
    OpenFirstLink,
    Back,
    Edit(TextEdit),
    SheetMove(isize),
    SheetNext(bool),
    SheetActivate,
    SheetToggle,
    SheetSubmit,
    SheetBack,
    SheetNewView,
    SheetRename,
    SheetRemove,
    SheetClear,
    Point(IssuesTarget),
    Wheel {
        position: Position,
        down: bool,
    },
}

/// An edit to the field that takes what is typed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TextEdit {
    Insert(String),
    DeleteBackward,
    DeleteForward,
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
}

/// The caret in the field that takes what is typed. The text is the model's;
/// where in it the next key lands is the terminal's.
#[derive(Clone, Debug, Default)]
pub(super) struct FieldCaret {
    field: Option<TextField>,
    at: usize,
}

/// The browser's columns, scroll and drawn places.
#[derive(Clone, Debug)]
pub(super) struct IssuesSurface {
    pub(super) inbox: SideColumn,
    pub(super) inspector: SideColumn,
    /// How wide the last frame was, or the terminal was last said to be,
    /// which says what parts there is room for.
    width: Cell<u16>,
    /// The first of the inbox's rows drawn, and how many rows it had room
    /// for.
    pub(super) first_row: Cell<usize>,
    /// The first row of the thread drawn, the issue it is of, and how far it
    /// may go.
    pub(super) scroll: Cell<usize>,
    pub(super) scrolled: std::cell::RefCell<Option<IssueAt>>,
    pub(super) furthest: Cell<usize>,
    pub(super) page: Cell<usize>,
    pub(super) targets: PointerTargets<IssuesTarget>,
    /// The web pages the last frame's reader linked, from the top.
    pub(super) links: std::cell::RefCell<Vec<String>>,
    /// Whether the last frame drew a countdown.
    pub(super) countdown_drawn: Cell<bool>,
    /// Whether the last frame drew the issue attached to the Landing, whole.
    pub(super) landing_shown: Cell<bool>,
    /// Where the sheet's rows stand drawn from.
    pub(super) sheet_first: Cell<usize>,
    /// How wide the field being typed in was last drawn.
    pub(super) field_width: Cell<u16>,
    caret: FieldCaret,
    /// Bodies already laid out as Markdown, kept while they are drawn.
    pub(super) rendered: std::cell::RefCell<super::render::issues::RenderedBodies>,
}

impl Default for IssuesSurface {
    fn default() -> Self {
        let column = |side, width: u16| {
            let mut column = SideColumn::new(side);
            column.set_width(u64::from(width));
            column.set_revealed(true);
            column
        };
        Self {
            inbox: column(Side::Left, INBOX_WIDTH),
            inspector: column(Side::Right, INSPECTOR_WIDTH),
            width: Cell::new(u16::MAX),
            first_row: Cell::new(0),
            scroll: Cell::new(0),
            scrolled: std::cell::RefCell::new(None),
            furthest: Cell::new(0),
            page: Cell::new(A_PAGE),
            targets: PointerTargets::default(),
            links: std::cell::RefCell::new(Vec::new()),
            countdown_drawn: Cell::new(false),
            landing_shown: Cell::new(false),
            sheet_first: Cell::new(0),
            field_width: Cell::new(u16::MAX),
            caret: FieldCaret::default(),
            rendered: std::cell::RefCell::default(),
        }
    }
}

impl IssuesSurface {
    /// Gives up what the last frame drew.
    pub(super) fn forget_frame(&self) {
        self.inbox.forget_frame();
        self.inspector.forget_frame();
        self.targets.forget();
        self.links.borrow_mut().clear();
        self.countdown_drawn.set(false);
        self.landing_shown.set(false);
    }

    /// Where the parts stand in `area`: the inspector gives way first, then
    /// the inbox, which a frame showing one part alone draws in the main
    /// view's place.
    pub(super) fn columns(&self, area: Rect) -> FrameColumns {
        self.width.set(area.width);
        lay_out(
            area,
            (!self.is_single()).then_some(&self.inbox),
            self.has_room_for_inspector().then_some(&self.inspector),
        )
    }

    /// Whether there is room for one part alone.
    pub(super) fn is_single(&self) -> bool {
        self.width.get() < TWO_COLUMNS_FROM
    }

    fn has_room_for_inspector(&self) -> bool {
        self.width.get() >= THREE_COLUMNS_FROM
    }

    /// Whether `part` is on screen, or may be turned to where one is shown
    /// at a time.
    fn shows(&self, part: IssuesFocus) -> bool {
        match part {
            IssuesFocus::Inbox => self.is_single() || self.inbox.is_revealed(),
            IssuesFocus::Reader => true,
            IssuesFocus::Inspector => self.has_room_for_inspector() && self.inspector.is_revealed(),
        }
    }

    /// The part holding the keys: the reader, always there, where the one
    /// given them is not on screen.
    pub(super) fn focus(&self, browser: &IssuesBrowser) -> IssuesFocus {
        Some(browser.focus())
            .filter(|part| self.shows(*part))
            .unwrap_or(IssuesFocus::Reader)
    }

    /// Where the caret stands in `text`, the field `field` holds: at its end
    /// where the field was only now come to.
    pub(super) fn caret_in(&self, field: TextField, text: &str) -> usize {
        if self.caret.field != Some(field) {
            return text.len();
        }
        let mut at = self.caret.at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }

    /// Edits the field the model says takes what is typed.
    fn edit(&mut self, browser: &mut IssuesBrowser, edit: TextEdit) {
        let Some((field, text)) = browser
            .text_field()
            .map(|(field, text)| (field, text.to_owned()))
        else {
            return;
        };
        let at = self.caret_in(field, &text);
        let before = |at: usize| text[..at].chars().next_back().map_or(0, char::len_utf8);
        let after = |at: usize| text[at..].chars().next().map_or(0, char::len_utf8);
        let line_start = text[..at].rfind('\n').map_or(0, |newline| newline + 1);
        let line_end = text[at..]
            .find('\n')
            .map_or(text.len(), |newline| at + newline);
        let mut edited = None;
        let at = match edit {
            TextEdit::Insert(inserted) => {
                let mut whole = text.clone();
                whole.insert_str(at, &inserted);
                // The model makes what is typed plain, so the caret follows
                // the text it kept.
                let rest = text.len() - at;
                browser.set_text(whole);
                let kept = browser.text_field().map_or(0, |(_, text)| text.len());
                self.caret = FieldCaret {
                    field: Some(field),
                    at: kept.saturating_sub(rest),
                };
                return;
            }
            TextEdit::DeleteBackward => {
                let from = at - before(at);
                edited = Some(format!("{}{}", &text[..from], &text[at..]));
                from
            }
            TextEdit::DeleteForward => {
                edited = Some(format!("{}{}", &text[..at], &text[at + after(at)..]));
                at
            }
            TextEdit::Left => at - before(at),
            TextEdit::Right => at + after(at),
            TextEdit::LineStart => line_start,
            TextEdit::LineEnd => line_end,
            TextEdit::Up | TextEdit::Down => {
                let layout = TextLayout::new(&text, self.field_width.get());
                let (row, column) = layout.cursor_position(at);
                let row = if edit == TextEdit::Up {
                    row.checked_sub(1)
                } else {
                    Some(row + 1).filter(|row| *row < layout.row_count())
                };
                row.map_or(at, |row| layout.cursor_target(row, column).offset)
            }
        };
        if let Some(edited) = edited {
            browser.set_text(edited);
        }
        self.caret = FieldCaret {
            field: Some(field),
            at,
        };
    }

    /// Scrolls the thread by `by` rows, within what the last frame drew.
    fn scroll_by(&self, by: isize) {
        self.scroll.set(
            self.scroll
                .get()
                .saturating_add_signed(by)
                .min(self.furthest.get()),
        );
    }
}

/// The command `event` stands for while the browser holds the keys.
pub(super) fn command_for_issues_event(
    event: InputEvent,
    browser: &IssuesBrowser,
    targets: &PointerTargets<IssuesTarget>,
) -> Option<CommandId> {
    let command = match event {
        InputEvent::Mouse(mouse) => {
            let position = Position::new(mouse.column, mouse.row);
            match mouse.kind {
                MouseEventKind::Up(MouseButton::Left) => {
                    IssuesInputCommand::Point(targets.at(position)?)
                }
                MouseEventKind::ScrollUp => IssuesInputCommand::Wheel {
                    position,
                    down: false,
                },
                MouseEventKind::ScrollDown => IssuesInputCommand::Wheel {
                    position,
                    down: true,
                },
                _ => return None,
            }
        }
        InputEvent::Paste(text) if browser.text_field().is_some() => {
            IssuesInputCommand::Edit(TextEdit::Insert(text))
        }
        InputEvent::Key(key) if key.kind != KeyEventKind::Release => {
            if is_leader(key) {
                return Some(CommandId::BeginLeader);
            }
            if key.modifiers == KeyModifiers::CONTROL {
                match key.code {
                    // What a sheet holds is the reader's to let go of, as Esc
                    // does, before Ctrl+C leaves Shaman.
                    KeyCode::Char('c') if browser.sheet().is_some() => {
                        return Some(CommandId::Issues(IssuesInputCommand::SheetBack));
                    }
                    KeyCode::Char('c') => {
                        return Some(CommandId::InvokeSemantic(
                            SemanticCommandId::ApplicationExit,
                        ));
                    }
                    KeyCode::Char('b') if browser.text_field().is_none() => {
                        return Some(CommandId::InvokeSemantic(SemanticCommandId::SidebarToggle));
                    }
                    _ => {}
                }
            }
            match browser.sheet() {
                Some(sheet) => command_for_sheet_key(key, sheet, browser)?,
                None if browser.is_searching() => command_for_search_key(key)?,
                None => command_for_browser_key(key, browser)?,
            }
        }
        _ => return None,
    };
    Some(CommandId::Issues(command))
}

/// The command `event` stands for after the Leader while the browser holds
/// the keys: its columns answer to the letters of the Sidebar and the Aside,
/// and everything else to what it always does.
pub(super) fn command_for_issues_leader_event(event: InputEvent) -> Option<CommandId> {
    if let InputEvent::Key(key) = &event
        && key.kind == KeyEventKind::Press
        && key.code == KeyCode::Char('b')
    {
        return Some(CommandId::InvokeSemantic(SemanticCommandId::SidebarToggle));
    }
    super::keymap::command_for_leader_event(event)
}

/// What a key typed into a field does to it, where it does anything.
fn text_edit(key: KeyEvent) -> Option<TextEdit> {
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL);
    Some(match key.code {
        KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => TextEdit::LineStart,
        KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => TextEdit::LineEnd,
        KeyCode::Char(character) if plain => TextEdit::Insert(character.to_string()),
        KeyCode::Backspace => TextEdit::DeleteBackward,
        KeyCode::Delete => TextEdit::DeleteForward,
        KeyCode::Left => TextEdit::Left,
        KeyCode::Right => TextEdit::Right,
        KeyCode::Home => TextEdit::LineStart,
        KeyCode::End => TextEdit::LineEnd,
        _ => return None,
    })
}

fn command_for_search_key(key: KeyEvent) -> Option<IssuesInputCommand> {
    use IssuesInputCommand as Command;
    Some(match key.code {
        KeyCode::Esc => Command::Back,
        KeyCode::Enter => Command::Open,
        KeyCode::Up => Command::Move(-1),
        KeyCode::Down => Command::Move(1),
        _ => Command::Edit(text_edit(key)?),
    })
}

fn command_for_sheet_key(
    key: KeyEvent,
    sheet: &IssuesSheet,
    browser: &IssuesBrowser,
) -> Option<IssuesInputCommand> {
    use IssuesInputCommand as Command;
    let field = browser.text_field().map(|(field, _)| field);
    let multiline = field.is_some_and(TextField::is_multiline);
    // A query narrows a list whose rows are chosen among, so the keys that
    // walk the list and choose from it stay the list's.
    let over_a_list = matches!(field, Some(TextField::ChoicesQuery | TextField::LinkQuery));
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => return Some(Command::SheetBack),
        (KeyCode::Char('s'), KeyModifiers::CONTROL) => return Some(Command::SheetSubmit),
        (KeyCode::Tab, _) => return Some(Command::SheetNext(true)),
        (KeyCode::BackTab, _) => return Some(Command::SheetNext(false)),
        (KeyCode::Enter, _) if multiline => {
            return Some(Command::Edit(TextEdit::Insert("\n".to_owned())));
        }
        (KeyCode::Enter, _) => return Some(Command::SheetActivate),
        (KeyCode::Up, _) if multiline => return Some(Command::Edit(TextEdit::Up)),
        (KeyCode::Down, _) if multiline => return Some(Command::Edit(TextEdit::Down)),
        (KeyCode::Up, _) => return Some(Command::SheetMove(-1)),
        (KeyCode::Down, _) => return Some(Command::SheetMove(1)),
        (KeyCode::Char('p'), KeyModifiers::CONTROL) => return Some(Command::SheetMove(-1)),
        (KeyCode::Char('n'), KeyModifiers::CONTROL) => return Some(Command::SheetMove(1)),
        (KeyCode::Char(' '), KeyModifiers::NONE) if field.is_none() || over_a_list => {
            return Some(Command::SheetToggle);
        }
        _ => {}
    }
    if field.is_some() {
        return text_edit(key).map(Command::Edit);
    }
    if key.modifiers != KeyModifiers::NONE {
        return None;
    }
    Some(match (sheet, key.code) {
        (_, KeyCode::Char('j')) => Command::SheetMove(1),
        (_, KeyCode::Char('k')) => Command::SheetMove(-1),
        (IssuesSheet::Views(_), KeyCode::Char('n')) => Command::SheetNewView,
        (IssuesSheet::Views(_), KeyCode::Char('r')) => Command::SheetRename,
        (IssuesSheet::Views(_), KeyCode::Char('d')) => Command::SheetRemove,
        (IssuesSheet::Filters(_), KeyCode::Right) => Command::SheetToggle,
        (IssuesSheet::Filters(_), KeyCode::Char('c')) => Command::SheetClear,
        (IssuesSheet::Create(_), KeyCode::Char('w')) => Command::SheetNext(true),
        _ => return None,
    })
}

fn command_for_browser_key(key: KeyEvent, browser: &IssuesBrowser) -> Option<IssuesInputCommand> {
    use IssuesInputCommand as Command;
    if key.modifiers == KeyModifiers::CONTROL {
        return match key.code {
            KeyCode::Char('p') => Some(Command::Move(-1)),
            KeyCode::Char('n') => Some(Command::Move(1)),
            _ => None,
        };
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        return None;
    }
    match key.code {
        KeyCode::Esc => Some(Command::Back),
        KeyCode::Enter => Some(Command::Open),
        KeyCode::Tab => Some(Command::NextPart(true)),
        KeyCode::BackTab => Some(Command::NextPart(false)),
        KeyCode::Up | KeyCode::Char('k') => Some(Command::Move(-1)),
        KeyCode::Down | KeyCode::Char('j') => Some(Command::Move(1)),
        KeyCode::PageUp => Some(Command::Page(-1)),
        KeyCode::PageDown | KeyCode::Char(' ') => Some(Command::Page(1)),
        KeyCode::Home => Some(Command::Edge(false)),
        KeyCode::End => Some(Command::Edge(true)),
        KeyCode::Char('h') => Some(Command::FocusInbox),
        KeyCode::Char('/') => Some(Command::Search),
        KeyCode::Char('[') => Some(Command::PreviousView),
        KeyCode::Char(']') => Some(Command::NextView),
        KeyCode::Char('v') => Some(Command::Views),
        KeyCode::Char('f') => Some(Command::Filters),
        KeyCode::Char('O') => Some(Command::NextOrigin),
        KeyCode::Char('g') => Some(Command::OpenFirstLink),
        KeyCode::Char('x') if browser.focus() == IssuesFocus::Inspector => Some(Command::Unlink),
        KeyCode::Char(letter) => IssuesKey::of(letter).map(Command::Act),
        _ => None,
    }
}

/// The next moment a countdown the last frame drew in the browser reads
/// differently, and how long until then on the Session clock, where it drew
/// one.
pub(super) fn countdown_due(state: &TuiState) -> Option<(SessionTimestamp, Duration)> {
    let browser = state.model.issues();
    if !browser.is_open() || !state.issues.countdown_drawn.get() {
        return None;
    }
    let changes_at = browser.countdown_changes_at()?;
    let ahead = changes_at.0.saturating_sub(state.session_now().0);
    Some((changes_at, Duration::from_millis(ahead)))
}

/// What a row of the inbox takes: its key and place, then its title.
pub(super) const INBOX_ROW_HEIGHT: usize = 2;

/// The first row of `rows` to draw so that `selected` is shown in `room`,
/// moving no further from `first` than that takes.
pub(super) fn first_shown(
    first: usize,
    selected: Option<usize>,
    rows: usize,
    room: usize,
) -> usize {
    let room = room.max(1);
    let furthest = rows.saturating_sub(room);
    match selected {
        Some(selected) if selected < first => selected,
        Some(selected) if selected >= first + room => selected + 1 - room,
        _ => first,
    }
    .min(furthest)
}

impl Application {
    /// The Issues browser, as the shared model holds it.
    pub fn issues(&self) -> &IssuesBrowser {
        self.state.model.issues()
    }

    /// Drains what the Issues browser asked of its Servers, for the runtime
    /// to carry out: called once per loop iteration, which also tells the
    /// browser the time and which Remotes are paired.
    pub fn take_issues_asks(&mut self) -> Vec<IssuesAsk> {
        if self.state.model.issues().is_open() {
            let now = self.state.session_now();
            self.state.model.reconcile_issues();
            self.state.model.issues_mut().tick(now);
        }
        self.state.model.issues_mut().take_asks()
    }

    /// How long until a countdown the last frame drew in the browser next
    /// reads differently, where it drew one.
    pub fn issues_wakeup(&self) -> Option<Duration> {
        countdown_due(&self.state).map(|(_, wait)| wait)
    }

    /// Drains what is to be asked of the pull requests shown.
    pub fn take_pull_request_asks(
        &mut self,
    ) -> Vec<shaman_client_model::pull_request_statuses::PullRequestStatusesAsk> {
        self.state.model.take_pull_request_asks()
    }

    pub(super) fn take_issues_answer(&mut self, answer: IssuesAnswer) {
        let now = self.state.session_now();
        let browser = self.state.model.issues_mut();
        browser.tick(now);
        browser.take_answer(answer);
    }

    /// Opens the browser over the columns and the main view, or leaves it
    /// for what it covered.
    pub(super) fn toggle_issues(&mut self) {
        self.state.close_composer_mode();
        if self.state.model.issues().is_open() {
            self.state.leave_issues();
            return;
        }
        self.state.model.clear_composer_line();
        self.state.text_selection.set(None);
        self.state.composers_mut().clear_selections();
        let now = self.state.session_now();
        self.state.model.issues_mut().tick(now);
        self.state.model.arrive_at_issues();
        self.state.issues.first_row.set(0);
    }

    /// Shows or hides one of the browser's columns, as the Sidebar's and the
    /// Aside's own acts do: one shown without the keys takes them first.
    pub(super) fn toggle_issues_column(&mut self, part: IssuesFocus) {
        self.state.close_composer_mode();
        self.settle_issues_focus();
        let surface = &mut self.state.issues;
        let browser = self.state.model.issues_mut();
        if part == IssuesFocus::Inspector && !surface.has_room_for_inspector() {
            browser.refuse(format!(
                "The inspector needs a terminal {THREE_COLUMNS_FROM} columns wide; its keys \
                 work from here"
            ));
            return;
        }
        // One part at a time, the inbox is turned to rather than shown
        // beside another.
        if part == IssuesFocus::Inbox && surface.is_single() {
            browser.set_focus(part);
            return;
        }
        let focus = browser.focus();
        let column = match part {
            IssuesFocus::Inspector => &mut surface.inspector,
            _ => &mut surface.inbox,
        };
        if !column.is_revealed() {
            column.set_revealed(true);
            browser.set_focus(part);
        } else if focus == part {
            column.set_revealed(false);
            browser.set_focus(IssuesFocus::Reader);
        } else {
            browser.set_focus(part);
        }
    }

    /// Takes the keys off a part no longer on screen, as one a narrower
    /// terminal has no room for, before anything is done with them.
    fn settle_issues_focus(&mut self) {
        let focus = self.state.issues.focus(self.state.model.issues());
        let browser = self.state.model.issues_mut();
        if browser.focus() != focus {
            browser.set_focus(focus);
        }
    }

    /// The terminal is now `width` columns wide, which says what is on screen
    /// before a frame is drawn at it.
    pub(super) fn resize_issues(&mut self, width: u16) {
        self.state.issues.width.set(width);
        if self.state.model.issues().is_open() {
            self.settle_issues_focus();
        }
    }

    /// Carries out one of the browser's own commands.
    pub(super) fn handle_issues_command(
        &mut self,
        command: IssuesInputCommand,
    ) -> ApplicationTransition {
        use IssuesInputCommand as Command;
        if !self.state.model.issues().is_open() {
            return ApplicationTransition::Continue;
        }
        if !matches!(command, Command::Wheel { .. }) {
            self.state.model.issues_mut().dismiss_notice();
        }
        self.settle_issues_focus();
        let browser = self.state.model.issues_mut();
        let surface = &mut self.state.issues;
        let outcome = match command {
            Command::Act(key) => return self.act_on_issue(key),
            Command::Search => {
                surface.inbox.set_revealed(true);
                browser.begin_search();
                IssuesOutcome::Nothing
            }
            Command::Views => {
                surface.sheet_first.set(0);
                browser.open_views_sheet();
                IssuesOutcome::Nothing
            }
            Command::Filters => {
                surface.sheet_first.set(0);
                browser.open_filters_sheet();
                IssuesOutcome::Nothing
            }
            Command::NextOrigin => {
                browser.cycle_origin();
                IssuesOutcome::Nothing
            }
            Command::NextView => {
                browser.next_view();
                IssuesOutcome::Nothing
            }
            Command::PreviousView => {
                browser.previous_view();
                IssuesOutcome::Nothing
            }
            Command::NextPart(forward) => {
                let shown = [
                    IssuesFocus::Inbox,
                    IssuesFocus::Reader,
                    IssuesFocus::Inspector,
                ]
                .into_iter()
                .filter(|part| surface.shows(*part))
                .collect::<Vec<_>>();
                let at = shown
                    .iter()
                    .position(|part| *part == browser.focus())
                    .unwrap_or(0);
                let by = if forward { 1 } else { shown.len() - 1 };
                browser.set_focus(shown[(at + by) % shown.len()]);
                IssuesOutcome::Nothing
            }
            Command::FocusInbox => {
                surface.inbox.set_revealed(true);
                browser.set_focus(IssuesFocus::Inbox);
                IssuesOutcome::Nothing
            }
            Command::Move(by) => {
                match browser.focus() {
                    IssuesFocus::Inbox => {
                        if by < 0 {
                            browser.select_previous();
                        } else {
                            browser.select_next();
                        }
                    }
                    IssuesFocus::Reader => surface.scroll_by(by * 2),
                    IssuesFocus::Inspector => {
                        if by < 0 {
                            browser.inspect_previous();
                        } else {
                            browser.inspect_next();
                        }
                    }
                }
                IssuesOutcome::Nothing
            }
            Command::Page(by) => {
                let page = isize::try_from(surface.page.get().max(2) - 1).unwrap_or(1);
                surface.scroll_by(by * page);
                IssuesOutcome::Nothing
            }
            Command::Edge(end) => {
                surface
                    .scroll
                    .set(if end { surface.furthest.get() } else { 0 });
                IssuesOutcome::Nothing
            }
            Command::Open if browser.is_searching() => {
                browser.confirm_search();
                IssuesOutcome::Nothing
            }
            Command::Open => match browser.focus() {
                IssuesFocus::Inspector => {
                    surface.sheet_first.set(0);
                    let item = browser.inspected();
                    browser.activate(&item)
                }
                _ => {
                    browser.open_selected();
                    IssuesOutcome::Nothing
                }
            },
            Command::Unlink => {
                if browser.focus() == IssuesFocus::Inspector {
                    browser.unlink_inspected();
                }
                IssuesOutcome::Nothing
            }
            Command::OpenFirstLink => {
                let link = surface.links.borrow().first().cloned();
                link.map_or(IssuesOutcome::Nothing, IssuesOutcome::OpenLink)
            }
            Command::Back => {
                if browser.clear_search() {
                    IssuesOutcome::Nothing
                } else if surface.is_single() && browser.is_drilled() {
                    browser.set_focus(IssuesFocus::Inbox);
                    IssuesOutcome::Nothing
                } else {
                    self.state.leave_issues();
                    return ApplicationTransition::Continue;
                }
            }
            Command::Edit(edit) => {
                surface.edit(browser, edit);
                IssuesOutcome::Nothing
            }
            Command::SheetMove(by) => {
                browser.sheet_move(by);
                IssuesOutcome::Nothing
            }
            Command::SheetNext(forward) => {
                browser.sheet_next(forward);
                IssuesOutcome::Nothing
            }
            Command::SheetActivate => browser.sheet_activate(),
            Command::SheetToggle => {
                browser.sheet_toggle();
                IssuesOutcome::Nothing
            }
            Command::SheetSubmit => {
                browser.sheet_submit();
                IssuesOutcome::Nothing
            }
            Command::SheetBack => {
                browser.sheet_back();
                IssuesOutcome::Nothing
            }
            Command::SheetNewView => {
                browser.name_new_view();
                IssuesOutcome::Nothing
            }
            Command::SheetRename => {
                browser.rename_view();
                IssuesOutcome::Nothing
            }
            Command::SheetRemove => {
                browser.remove_view();
                IssuesOutcome::Nothing
            }
            Command::SheetClear => {
                browser.clear_filters();
                IssuesOutcome::Nothing
            }
            Command::Point(target) => return self.point_at_issues(target),
            Command::Wheel { position, down } => {
                let by = if down { WHEEL_ROWS } else { -WHEEL_ROWS };
                let over = |column: &SideColumn| {
                    column
                        .drawn_area()
                        .is_some_and(|area| area.contains(position))
                };
                if browser.sheet().is_some() {
                    browser.sheet_move(by.signum());
                } else if over(&surface.inbox)
                    || surface.is_single() && browser.focus() == IssuesFocus::Inbox
                {
                    if down {
                        browser.select_next();
                    } else {
                        browser.select_previous();
                    }
                } else if !over(&surface.inspector) {
                    surface.scroll_by(by);
                }
                IssuesOutcome::Nothing
            }
        };
        self.after_issues(outcome)
    }

    fn act_on_issue(&mut self, key: IssuesKey) -> ApplicationTransition {
        self.state.issues.sheet_first.set(0);
        // An issue filed may be linked to the Session open beneath.
        let active = self.active_session_for_issues();
        let browser = self.state.model.issues_mut();
        let mut outcome = IssuesOutcome::Nothing;
        match key {
            IssuesKey::Refresh => browser.refresh(),
            IssuesKey::New => browser.open_create(active),
            IssuesKey::Start => outcome = browser.start_session(),
            IssuesKey::LinkSession => browser.open_link_sheet(),
            IssuesKey::State => browser.open_state_sheet(),
            IssuesKey::Labels => browser.open_labels_sheet(),
            IssuesKey::Assignees => browser.open_assignees_sheet(),
            IssuesKey::Edit => browser.open_edit_sheet(),
            IssuesKey::Comment => browser.open_comment_sheet(),
            IssuesKey::React => browser.open_reactions_sheet(),
            IssuesKey::Timeline => browser.toggle_timeline(),
            IssuesKey::OpenOnTracker => outcome = browser.open_on_tracker(),
            IssuesKey::LoadMore if browser.focus() == IssuesFocus::Reader => {
                browser.load_older_comments();
            }
            IssuesKey::LoadMore => browser.load_more(),
            IssuesKey::Settings => {
                if let Some(action) = browser.offered_action() {
                    outcome = browser.act_on(action);
                }
            }
        }
        self.after_issues(outcome)
    }

    /// The top-level Session open beneath the browser, where one is.
    fn active_session_for_issues(&self) -> Option<ActiveSession> {
        let open = self.state.model.open();
        let session = open.reference()?;
        let snapshot = open.projection()?.snapshot();
        (!snapshot.session.is_subagent()).then(|| ActiveSession {
            session: session.clone(),
            title: snapshot.title.clone(),
        })
    }

    fn point_at_issues(&mut self, target: IssuesTarget) -> ApplicationTransition {
        let browser = self.state.model.issues_mut();
        let outcome = match target {
            IssuesTarget::Part(part) => {
                // The main view of a frame showing one part is whichever it
                // already shows.
                if !self.state.issues.is_single() {
                    browser.set_focus(part);
                }
                IssuesOutcome::Nothing
            }
            IssuesTarget::Back => {
                self.state.leave_issues();
                return ApplicationTransition::Continue;
            }
            IssuesTarget::Inbox => {
                browser.set_focus(IssuesFocus::Inbox);
                IssuesOutcome::Nothing
            }
            IssuesTarget::Search => {
                return self.handle_issues_command(IssuesInputCommand::Search);
            }
            IssuesTarget::Views => {
                return self.handle_issues_command(IssuesInputCommand::Views);
            }
            IssuesTarget::Origin => {
                browser.cycle_origin();
                IssuesOutcome::Nothing
            }
            IssuesTarget::Filters => {
                return self.handle_issues_command(IssuesInputCommand::Filters);
            }
            IssuesTarget::Issue(at) => {
                // Pointing at the one selected steps into it, as Enter does.
                let again = browser.selected().as_ref() == Some(&at);
                browser.set_focus(IssuesFocus::Inbox);
                browser.select(&at);
                if again || self.state.issues.is_single() {
                    browser.open_selected();
                }
                IssuesOutcome::Nothing
            }
            IssuesTarget::LoadMore => {
                browser.load_more();
                IssuesOutcome::Nothing
            }
            IssuesTarget::LoadOlder => {
                browser.load_older_comments();
                IssuesOutcome::Nothing
            }
            IssuesTarget::Act(key) => return self.act_on_issue(key),
            IssuesTarget::Inspector(item) => {
                self.state.issues.sheet_first.set(0);
                browser.set_focus(IssuesFocus::Inspector);
                browser.activate(&item)
            }
            IssuesTarget::Unlink(session) => {
                browser.set_focus(IssuesFocus::Inspector);
                browser.unlink_saying(&session);
                IssuesOutcome::Nothing
            }
            IssuesTarget::Guidance(action) => browser.act_on(action),
            IssuesTarget::Link(url) => IssuesOutcome::OpenLink(url),
            IssuesTarget::SheetRow(place) => {
                browser.sheet_point(place);
                IssuesOutcome::Nothing
            }
            IssuesTarget::Sheet => IssuesOutcome::Nothing,
        };
        self.after_issues(outcome)
    }

    /// Carries out what an act of the browser's asks of the terminal.
    fn after_issues(&mut self, outcome: IssuesOutcome) -> ApplicationTransition {
        match outcome {
            IssuesOutcome::Nothing => ApplicationTransition::Continue,
            IssuesOutcome::OpenLink(url) => ApplicationTransition::OpenHyperlink(url),
            IssuesOutcome::OpenIntegrationsSettings => self
                .invoke_semantic(SemanticCommandId::SettingsIntegrationsOpen)
                .unwrap_or(ApplicationTransition::Continue),
            IssuesOutcome::OpenSession(session) => self.open_linked_session(session),
            IssuesOutcome::StartSession(start) => self.start_from_issue(&start),
        }
    }

    /// Leaves the browser for the Landing, the issue attached to it, in the
    /// Workspace the issue belongs to, or in the one the reader picks.
    fn start_from_issue(&mut self, start: &StartFromIssue) -> ApplicationTransition {
        if self.refuse_unreachable_for_issues(&start.origin) {
            return ApplicationTransition::Continue;
        }
        self.state.leave_issues();
        let turned = start.origin != *self.state.model.outlook();
        let Some(workspace) = &start.workspace else {
            let beginning = if turned {
                self.state.turn_outlook(start.origin.clone());
                ApplicationTransition::TurnOutlook {
                    outlook: start.origin.clone(),
                    catalog_origins: self.state.catalog_origins(),
                }
            } else {
                self.open_landing()
            };
            self.state.model.begin_from_issue(start);
            let listing = self.open_workspaces_to_land_in();
            self.state.asked_again.push(listing);
            return beginning;
        };
        if turned {
            self.state.turn_outlook_to_land(start.origin.clone());
        }
        let landed = self.land_in_workspace(workspace.clone());
        self.state.model.begin_from_issue(start);
        match landed {
            ApplicationTransition::DetachSessionAndResolveWorkspace {
                outlook,
                request_id,
                request,
            } if turned => ApplicationTransition::TurnOutlookAndResolveWorkspace {
                catalog_origins: self.state.catalog_origins(),
                outlook,
                request_id,
                request,
            },
            landed => landed,
        }
    }

    /// Leaves the browser for a Session linking an issue, on whichever Server
    /// it lives.
    fn open_linked_session(&mut self, session: SessionReference) -> ApplicationTransition {
        if self.refuse_unreachable_for_issues(&session.origin) {
            return ApplicationTransition::Continue;
        }
        if self.state.model.has_departed(&session) {
            self.state
                .model
                .issues_mut()
                .refuse("That session was deleted");
            return ApplicationTransition::Continue;
        }
        if session.origin != *self.state.model.outlook() {
            return self.open_across_outlook(session);
        }
        self.state.open_session_route(session.clone());
        ApplicationTransition::ViewAndAttachSession(session)
    }

    /// Says in the browser that `origin` is out of reach, answering whether
    /// it is.
    fn refuse_unreachable_for_issues(&mut self, origin: &Outlook) -> bool {
        let refusal = self.state.model.connection().unreachable_refusal(origin);
        let refused = refusal.is_some();
        if let Some(refusal) = refusal {
            self.state.model.issues_mut().refuse(refusal);
        }
        refused
    }
}
