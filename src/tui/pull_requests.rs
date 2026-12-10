//! A Session's work on pull requests in the terminal: the keys its links, its
//! git actions and the checking out of a pull request answer to, and what
//! each does to the shared [`PullRequestWork`], which holds everything it
//! means. The terminal keeps only where it scrolled to, the caret in what is
//! typed, and where it drew things.

use std::{cell::Cell, time::Duration};

use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::Position;
use shaman_client_model::pull_request_work::{
    ACTIONS, CheckoutDestination, LinkAct, LinkKey, PullRequestWork, RunStanding,
    StartFromPullRequest, WorkField, WorkOutcome, WorkSheet,
};

pub use shaman_client_model::pull_request_work::{WorkAnswer, WorkAsk};

use super::{
    commands::is_leader,
    field_caret::{FieldCaret, TextEdit, text_edit},
    pointer_targets::PointerTargets,
    state::{Application, ApplicationTransition, CommandId, TuiState},
};
use crate::protocol::{GitStackedAction, ResolveWorkspaceRequest, SessionTimestamp, Workspace};

/// How many rows Page Up and Page Down move where nothing has been drawn.
const A_PAGE: usize = 8;
/// How many rows one turn of the wheel moves what is scrolled.
const WHEEL_ROWS: isize = 3;

/// What a frame drew that a pointer may act on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkTarget {
    /// A link's row, which a press puts the list on.
    Link(LinkKey),
    /// An act on one link.
    LinkAct(LinkKey, WorkLinkAct),
    AddLink,
    LinkKind,
    Action(GitStackedAction),
    Option(WorkOption),
    File(String),
    Field(WorkField),
    Destination(WorkDestination),
    Submit,
    Retry,
    SetOutAgain,
    Cancel,
    OpenCreated,
    Close,
    /// Somewhere on the sheet that does nothing.
    Sheet,
}

/// An act on a link, as the shared model names it.
pub type WorkLinkAct = LinkAct;
/// Where a pull request is checked out, as the shared model names it.
pub type WorkDestination = CheckoutDestination;

/// What a git action may be set out with.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkOption {
    FeatureBranch,
    Draft,
    Base,
    Files,
    WriteAgain,
}

/// Terminal commands scoped to the work on pull requests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkInputCommand {
    Edit(TextEdit),
    /// Steps back from a field, has a git action stop, or closes the sheet.
    Back,
    /// Carries out what Enter does where it stands.
    Activate,
    Move(isize),
    Page(isize),
    Edge(bool),
    /// The next action, field, kind or destination, or the one before.
    Next(bool),
    FinishEditing,
    Link(LinkAct),
    AddLink,
    Reread,
    Action(GitStackedAction),
    Option(WorkOption),
    ToggleFile,
    Field(WorkField),
    Retry,
    SetOutAgain,
    OpenCreated,
    Point(WorkTarget),
    Wheel {
        down: bool,
    },
}

/// What the terminal keeps of the sheets.
#[derive(Clone, Debug)]
pub(super) struct WorkSurface {
    pub(super) targets: PointerTargets<WorkTarget>,
    /// Where the sheet's rows stand drawn from.
    pub(super) first: Cell<usize>,
    /// The first line of a git action's output drawn, counted from the first
    /// it ever wrote, or none where the last is followed.
    pub(super) output_from: Cell<Option<usize>>,
    /// The furthest down and up that may stand, as last drawn.
    pub(super) output_span: Cell<(usize, usize)>,
    pub(super) page: Cell<usize>,
    /// How wide the field being typed in was last drawn.
    pub(super) field_width: Cell<u16>,
    caret: FieldCaret<WorkField>,
    /// Whether the last frame drew a sheet, whose ages it is then woken for.
    pub(super) drawn: Cell<bool>,
    /// Whether the last frame drew the pull request attached to the Landing,
    /// whole.
    pub(super) landing_shown: Cell<bool>,
}

impl Default for WorkSurface {
    fn default() -> Self {
        Self {
            targets: PointerTargets::default(),
            first: Cell::new(0),
            output_from: Cell::new(None),
            output_span: Cell::new((0, 0)),
            page: Cell::new(A_PAGE),
            field_width: Cell::new(u16::MAX),
            caret: FieldCaret::default(),
            drawn: Cell::new(false),
            landing_shown: Cell::new(false),
        }
    }
}

impl WorkSurface {
    /// Gives up what the last frame drew.
    pub(super) fn forget_frame(&self) {
        self.targets.forget();
        self.drawn.set(false);
        self.landing_shown.set(false);
    }

    /// Where the caret stands in `text`, the field `field` holds.
    pub(super) fn caret_in(&self, field: WorkField, text: &str) -> usize {
        self.caret.within(field, text)
    }

    /// A sheet was opened afresh.
    fn open(&self) {
        self.first.set(0);
        self.output_from.set(None);
    }

    fn edit(&mut self, work: &mut PullRequestWork, edit: TextEdit) {
        let Some((field, text)) = work
            .text_field()
            .map(|(field, text)| (field, text.to_owned()))
        else {
            return;
        };
        self.caret
            .edit(field, &text, self.field_width.get(), edit, |text| {
                work.set_text(text);
                work.text_field().map_or(0, |(_, text)| text.len())
            });
    }

    /// Scrolls a git action's output by `by` lines: at its end, it follows
    /// what is written next.
    fn scroll_output(&self, by: isize) {
        let (first, last) = self.output_span.get();
        let from = self.output_from.get().unwrap_or(last);
        let to = from.saturating_add_signed(by).clamp(first, last);
        self.output_from.set((to < last).then_some(to));
    }
}

/// The command `event` stands for while a sheet holds the keys.
pub(super) fn command_for_work_event(
    event: InputEvent,
    work: &PullRequestWork,
    targets: &PointerTargets<WorkTarget>,
) -> Option<CommandId> {
    use WorkInputCommand as Command;
    let command = match event {
        InputEvent::Mouse(mouse) => match mouse.kind {
            MouseEventKind::Up(MouseButton::Left) => {
                Command::Point(targets.at(Position::new(mouse.column, mouse.row))?)
            }
            MouseEventKind::ScrollUp => Command::Wheel { down: false },
            MouseEventKind::ScrollDown => Command::Wheel { down: true },
            _ => return None,
        },
        InputEvent::Paste(text) if work.text_field().is_some() => {
            Command::Edit(TextEdit::Insert(text))
        }
        InputEvent::Key(key) if key.kind != KeyEventKind::Release => {
            if is_leader(key) {
                return Some(CommandId::BeginLeader);
            }
            // What a sheet holds is the reader's to let go of, as Esc does,
            // before Ctrl+C leaves Shaman.
            if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
                return Some(CommandId::Work(Command::Back));
            }
            match work.sheet()? {
                WorkSheet::Links(sheet) if sheet.form.is_some() => command_for_form_key(key)?,
                WorkSheet::Links(_) => command_for_links_key(key)?,
                WorkSheet::CheckOut(_) => command_for_form_key(key)?,
                WorkSheet::Actions(sheet) => match work.text_field() {
                    Some((field, _)) => command_for_editing_key(key, field)?,
                    None => command_for_actions_key(
                        key,
                        work.run(&sheet.place.at).map(|run| run.standing()),
                    )?,
                },
            }
        }
        _ => return None,
    };
    Some(CommandId::Work(command))
}

/// A field of one line whose Tab turns to what stands beside it.
fn command_for_form_key(key: KeyEvent) -> Option<WorkInputCommand> {
    use WorkInputCommand as Command;
    Some(match key.code {
        KeyCode::Esc => Command::Back,
        KeyCode::Enter => Command::Activate,
        KeyCode::Tab | KeyCode::Down => Command::Next(true),
        KeyCode::BackTab | KeyCode::Up => Command::Next(false),
        _ => Command::Edit(text_edit(key)?),
    })
}

fn command_for_editing_key(key: KeyEvent, field: WorkField) -> Option<WorkInputCommand> {
    use WorkInputCommand as Command;
    Some(match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => Command::Back,
        (KeyCode::Char('s'), KeyModifiers::CONTROL) => Command::FinishEditing,
        (KeyCode::Tab, _) => Command::Next(true),
        (KeyCode::BackTab, _) => Command::Next(false),
        (KeyCode::Enter, _) if field.is_multiline() => {
            Command::Edit(TextEdit::Insert("\n".to_owned()))
        }
        (KeyCode::Enter, _) => Command::FinishEditing,
        (KeyCode::Up, _) => Command::Edit(TextEdit::Up),
        (KeyCode::Down, _) => Command::Edit(TextEdit::Down),
        _ => Command::Edit(text_edit(key)?),
    })
}

/// The keys walking a list or scrolling what is drawn.
fn command_for_walking_key(key: KeyEvent) -> Option<WorkInputCommand> {
    use WorkInputCommand as Command;
    if key.modifiers == KeyModifiers::CONTROL {
        return match key.code {
            KeyCode::Char('p') => Some(Command::Move(-1)),
            KeyCode::Char('n') => Some(Command::Move(1)),
            _ => None,
        };
    }
    Some(match key.code {
        KeyCode::Esc => Command::Back,
        KeyCode::Enter => Command::Activate,
        KeyCode::Up | KeyCode::Char('k') => Command::Move(-1),
        KeyCode::Down | KeyCode::Char('j') => Command::Move(1),
        KeyCode::PageUp => Command::Page(-1),
        KeyCode::PageDown => Command::Page(1),
        KeyCode::Home => Command::Edge(false),
        KeyCode::End => Command::Edge(true),
        _ => return None,
    })
}

fn is_plain(key: KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
}

fn command_for_links_key(key: KeyEvent) -> Option<WorkInputCommand> {
    use WorkInputCommand as Command;
    if let Some(command) = command_for_walking_key(key) {
        return Some(command);
    }
    if !is_plain(key) {
        return None;
    }
    Some(match key.code {
        KeyCode::Char('w') => Command::Link(LinkAct::Watch),
        KeyCode::Char('u') => Command::Link(LinkAct::Until),
        KeyCode::Char('e') => Command::Link(LinkAct::Checks),
        KeyCode::Char('o') => Command::Link(LinkAct::Open),
        KeyCode::Char('x') => Command::Link(LinkAct::Unlink),
        KeyCode::Char('a') => Command::AddLink,
        KeyCode::Char('r') => Command::Reread,
        _ => return None,
    })
}

fn command_for_actions_key(
    key: KeyEvent,
    standing: Option<&RunStanding>,
) -> Option<WorkInputCommand> {
    use WorkInputCommand as Command;
    if let Some(command) = command_for_walking_key(key) {
        return Some(command);
    }
    if !is_plain(key) {
        return None;
    }
    match standing {
        None => Some(match key.code {
            KeyCode::Right | KeyCode::Tab => Command::Next(true),
            KeyCode::Left | KeyCode::BackTab => Command::Next(false),
            KeyCode::Char(digit @ '1'..='5') => {
                let place = usize::from(digit as u8 - b'1');
                Command::Action(*ACTIONS.get(place)?)
            }
            KeyCode::Char('b') => Command::Option(WorkOption::FeatureBranch),
            KeyCode::Char('d') => Command::Option(WorkOption::Draft),
            KeyCode::Char('B') => Command::Option(WorkOption::Base),
            KeyCode::Char('f') => Command::Option(WorkOption::Files),
            KeyCode::Char('r') => Command::Option(WorkOption::WriteAgain),
            KeyCode::Char(' ') => Command::ToggleFile,
            KeyCode::Char('e') => Command::Field(WorkField::CommitMessage),
            KeyCode::Char('p') => Command::Field(WorkField::PullRequestTitle),
            _ => return None,
        }),
        Some(RunStanding::Failed(_) | RunStanding::Lost(_)) => Some(match key.code {
            KeyCode::Char('r') => Command::Retry,
            KeyCode::Char('n') => Command::SetOutAgain,
            KeyCode::Char('e') => Command::Field(WorkField::CommitMessage),
            KeyCode::Char('p') => Command::Field(WorkField::PullRequestTitle),
            _ => return None,
        }),
        Some(RunStanding::Finished) => {
            (key.code == KeyCode::Char('o')).then_some(Command::OpenCreated)
        }
        Some(RunStanding::Starting | RunStanding::Running { .. }) => None,
    }
}

/// The next moment anything the last frame drew of a sheet reads differently,
/// and how long until then on the Session clock, where it drew one.
pub(super) fn work_due(state: &TuiState) -> Option<(SessionTimestamp, Duration)> {
    if !state.work.drawn.get() {
        return None;
    }
    let changes_at = state
        .model
        .work()
        .changes_at(state.model.shown_links().as_ref())?;
    let ahead = changes_at.0.saturating_sub(state.session_now().0);
    Some((changes_at, Duration::from_millis(ahead)))
}

impl Application {
    /// The work on pull requests, as the shared model holds it.
    pub fn work(&self) -> &PullRequestWork {
        self.state.model.work()
    }

    /// Drains what the work on pull requests asks of its Servers, for the
    /// runtime to carry out: called once per loop iteration, which also tells
    /// the work the time and where the reader stands.
    pub fn take_work_asks(&mut self) -> Vec<WorkAsk> {
        let now = self.state.session_now();
        self.state.model.settle_work(now);
        self.state.model.take_work_asks()
    }

    /// How long until something the last frame drew of a sheet next reads
    /// differently, where it drew one.
    pub fn work_wakeup(&self) -> Option<Duration> {
        work_due(&self.state).map(|(_, wait)| wait)
    }

    /// Takes in what one of those asks came to.
    pub(super) fn take_work_answer(&mut self, answer: WorkAnswer) -> ApplicationTransition {
        let now = self.state.session_now();
        self.state.model.work_mut().tick(now);
        let outcome = self.state.model.take_work_answer(answer);
        self.after_work(outcome)
    }

    /// Opens the links of the open Session, or closes them.
    pub(super) fn toggle_links(&mut self) {
        let open = matches!(self.state.model.work().sheet(), Some(WorkSheet::Links(_)));
        self.begin_work_command();
        if open {
            self.state.model.work_mut().close();
        } else {
            self.state.model.open_links_sheet();
        }
    }

    /// Opens the git actions on `preset`, or else on what the branch most
    /// wants, or closes them, what is under way going on.
    pub(super) fn toggle_git_actions(&mut self, preset: Option<GitStackedAction>) {
        let open = matches!(self.state.model.work().sheet(), Some(WorkSheet::Actions(_)));
        self.begin_work_command();
        if open && preset.is_none() {
            self.state.model.work_mut().close();
        } else {
            self.state.model.open_git_actions(preset);
        }
    }

    /// Opens the checking out of a pull request, the one `reference` names
    /// found at once.
    pub(super) fn open_pull_request_checkout(&mut self, reference: Option<String>) {
        self.begin_work_command();
        self.state.model.worktree_picker_mut().close();
        self.state.model.open_pull_request_checkout(reference);
    }

    /// Makes way for a command of the work on pull requests: it acts on the
    /// Session or the Landing, so the Issues browser over them is left.
    pub(super) fn begin_work_command(&mut self) {
        self.state.close_composer_mode();
        self.state.leave_issues();
        self.state.model.clear_composer_line();
        self.state.work.open();
        let now = self.state.session_now();
        self.state.model.settle_work(now);
    }

    /// The command a draft spelled set off, so the draft is spent: a draft
    /// that spells none, as where a key invoked it, stands.
    pub(super) fn spend_slash_command(&mut self) -> ApplicationTransition {
        let key = self.state.composer_key();
        let spelled = super::commands::slash_text_invocation_on(
            self.state.composers().text(key.clone()),
            self.state.platform,
        )
        .is_some();
        if spelled {
            self.state.composers_mut().clear(key);
            self.state.sync_composer_completion();
        }
        ApplicationTransition::Continue
    }

    /// Carries out one of the sheets' own commands.
    pub(super) fn handle_work_command(
        &mut self,
        command: WorkInputCommand,
    ) -> ApplicationTransition {
        use WorkInputCommand as Command;
        let now = self.state.session_now();
        self.state.model.settle_work(now);
        let links = self.state.model.shown_links();
        let surface = &mut self.state.work;
        let work = self.state.model.work_mut();
        let Some(sheet) = work.sheet() else {
            return ApplicationTransition::Continue;
        };
        // Whether what is drawn is a git action's output, to be scrolled.
        let scrolls = match sheet {
            WorkSheet::Actions(sheet) => work.run(&sheet.place.at).is_some(),
            _ => false,
        };
        let on_links = matches!(work.sheet(), Some(WorkSheet::Links(_)));
        let on_actions = matches!(work.sheet(), Some(WorkSheet::Actions(_)));
        let mut outcome = WorkOutcome::Nothing;
        match command {
            Command::Edit(edit) => surface.edit(work, edit),
            Command::Back => work.step_back(),
            Command::Activate => match (work.sheet(), &links) {
                (Some(WorkSheet::Links(sheet)), Some(links)) if sheet.form.is_some() => {
                    work.submit_link(links);
                }
                (Some(WorkSheet::Links(_)), Some(links)) => {
                    outcome = work.act_on_link(links, LinkAct::Open);
                }
                (Some(WorkSheet::Actions(_)), _) => {
                    surface.output_from.set(None);
                    outcome = work.activate_actions();
                }
                (Some(WorkSheet::CheckOut(_)), _) => work.activate_checkout(),
                _ => {}
            },
            Command::Move(by) if scrolls => surface.scroll_output(by),
            Command::Page(by) if scrolls => {
                let page = isize::try_from(surface.page.get().max(2) - 1).unwrap_or(1);
                surface.scroll_output(by * page);
            }
            Command::Edge(end) if scrolls => {
                surface.scroll_output(if end { isize::MAX } else { isize::MIN });
            }
            Command::Move(by) => match &links {
                Some(links) => work.move_link_focus(links, by),
                None if on_actions => work.move_file_focus(by),
                None => {}
            },
            Command::Page(by) => match &links {
                Some(links) => work.move_link_focus(links, by * 3),
                None if on_actions => work.move_file_focus(by * A_PAGE as isize),
                None => {}
            },
            Command::Edge(end) => {
                let by = if end { isize::MAX } else { isize::MIN };
                match &links {
                    Some(links) => work.move_link_focus(links, by),
                    None if on_actions => work.move_file_focus(by),
                    None => {}
                }
            }
            Command::Next(forward) if on_links => {
                let _ = forward;
                work.switch_link_kind();
            }
            Command::Next(forward) if on_actions => {
                if work.text_field().is_some() {
                    work.next_field(forward);
                } else {
                    surface.first.set(0);
                    work.next_action(forward);
                }
            }
            Command::Next(forward) => work.next_destination(forward),
            Command::FinishEditing => {
                work.finish_editing();
            }
            Command::Link(act) => {
                if let Some(links) = &links {
                    outcome = work.act_on_link(links, act);
                }
            }
            Command::AddLink => work.open_link_form(),
            Command::Reread => {
                if let Some(links) = &links {
                    work.reread_links(links);
                }
            }
            Command::Action(action) => {
                surface.first.set(0);
                work.choose_action(action);
            }
            Command::Option(option) => match option {
                WorkOption::FeatureBranch => work.toggle_feature_branch(),
                WorkOption::Draft => work.toggle_draft(),
                WorkOption::Base => work.edit_field(WorkField::BaseBranch),
                WorkOption::Files => work.toggle_files(),
                WorkOption::WriteAgain => work.write_copy_again(),
            },
            Command::ToggleFile => work.toggle_file(None),
            Command::Field(field) => work.edit_field(field),
            Command::Retry => {
                surface.output_from.set(None);
                work.retry_action();
            }
            Command::SetOutAgain => work.set_out_again(),
            Command::OpenCreated => outcome = work.open_created(),
            Command::Point(target) => return self.point_at_work(target),
            Command::Wheel { down } => {
                let by = if down { 1 } else { -1 };
                if scrolls {
                    surface.scroll_output(by * WHEEL_ROWS);
                } else if let Some(links) = &links {
                    work.move_link_focus(links, by);
                } else if on_actions {
                    work.move_file_focus(by);
                }
            }
        }
        self.after_work(outcome)
    }

    fn point_at_work(&mut self, target: WorkTarget) -> ApplicationTransition {
        use WorkInputCommand as Command;
        let command = match target {
            WorkTarget::Link(key) => {
                self.state.model.work_mut().focus_link(Some(key));
                return ApplicationTransition::Continue;
            }
            WorkTarget::LinkAct(key, act) => {
                self.state.model.work_mut().focus_link(Some(key));
                Command::Link(act)
            }
            WorkTarget::AddLink => Command::AddLink,
            WorkTarget::LinkKind => Command::Next(true),
            WorkTarget::Action(action) => Command::Action(action),
            WorkTarget::Option(option) => Command::Option(option),
            WorkTarget::File(path) => {
                self.state.model.work_mut().toggle_file(Some(&path));
                return ApplicationTransition::Continue;
            }
            WorkTarget::Field(field) => Command::Field(field),
            WorkTarget::Destination(destination) => {
                self.state.model.work_mut().choose_destination(destination);
                return ApplicationTransition::Continue;
            }
            WorkTarget::Submit => Command::Activate,
            WorkTarget::Retry => Command::Retry,
            WorkTarget::SetOutAgain => Command::SetOutAgain,
            WorkTarget::Cancel => {
                self.state.model.work_mut().cancel_action();
                return ApplicationTransition::Continue;
            }
            WorkTarget::OpenCreated => Command::OpenCreated,
            WorkTarget::Close => {
                self.state.model.work_mut().close();
                return ApplicationTransition::Continue;
            }
            WorkTarget::Sheet => return ApplicationTransition::Continue,
        };
        self.handle_work_command(command)
    }

    /// Carries out what an act, or an answer, asks of the terminal.
    fn after_work(&mut self, outcome: WorkOutcome) -> ApplicationTransition {
        match outcome {
            WorkOutcome::Nothing => ApplicationTransition::Continue,
            WorkOutcome::OpenLink(url) => ApplicationTransition::OpenHyperlink(url),
            WorkOutcome::OpenIssue(at) => {
                self.state.model.work_mut().close();
                if !self.state.model.issues().is_open() {
                    self.toggle_issues();
                }
                self.state.model.issues_mut().show_issue(at);
                ApplicationTransition::Continue
            }
            WorkOutcome::BeginFromPullRequest(start) => self.start_from_pull_request(&start),
        }
    }

    /// Leaves for the Landing in the Worktree a pull request was checked out
    /// in, the pull request attached to it.
    fn start_from_pull_request(&mut self, start: &StartFromPullRequest) -> ApplicationTransition {
        // Until its Server resolves where that is, it is known by the
        // Workspace it was checked out from.
        let workspace: Workspace = match self.state.model.open().projection() {
            Some(open) => open.snapshot().session.workspace.clone(),
            None => self.state.model.landing().workspace().clone(),
        };
        let turned = start.origin != *self.state.model.outlook();
        if turned {
            self.state.turn_outlook_to_land(start.origin.clone());
        }
        let request = ResolveWorkspaceRequest {
            path: start.directory.path.clone(),
            base: None,
            remembered_execution_directory: None,
            workspace_id: None,
            checkout_id: None,
        };
        let landed = self.land_in_chosen_workspace(workspace, request);
        self.state.model.begin_from_pull_request(start);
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
}
