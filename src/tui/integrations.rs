//! Settings → Integrations in the terminal: the keys the tab answers to and
//! what each does to the shared
//! [`IntegrationsSettings`](shaman_client_model::integrations::IntegrationsSettings),
//! which holds everything the tab means. The terminal keeps only where it
//! drew things.
//!
//! The tab mirrors the Providers tab: the hosts down the left, the focused
//! host beside them on a wide panel or in their place on a narrow one, and
//! a subview — a token, a host to add, the preferred `gh` user — stepped
//! into and back out of. Esc, Left and Tab step back out a level, never
//! closing the panel from inside a host, and the hosts themselves keep the
//! panel's own Left and Right between tabs.

use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::Position;
use shaman_client_model::integrations::{
    Activated, AliasesRefused, HostItem, IntegrationsLevel, IntegrationsRow, IntegrationsSettings,
    IntegrationsSheet, SSH_ALIASES,
};
use zeroize::Zeroizing;

pub use shaman_client_model::integrations::{ForgeAnswer, ForgeAsk};

use super::{
    commands::SemanticCommandId,
    pointer_targets::PointerTargets,
    state::{Application, ApplicationTransition, CommandId},
};
use crate::protocol::SessionTimestamp;

/// What the row a new SSH alias is added at reads.
const ADD_AN_ALIAS: &str = "Add an alias, as your SSH config names the host…";

/// What a frame drew on the Integrations tab that a pointer may focus.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntegrationsTarget {
    /// A host's row in the list.
    Host(String),
    /// The row adding a host.
    AddHost,
    /// One of the focused host's items.
    Item(HostItem),
}

/// Terminal commands scoped to Settings → Integrations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntegrationsInputCommand {
    Previous,
    Next,
    /// Opens the focused row, carries out the focused item, or submits the
    /// subview.
    Open,
    /// Steps back out one level.
    Back,
    /// Turns the focused host on or off.
    Toggle,
    /// Re-checks the focused host.
    Recheck,
    Insert(TypedText),
    DeleteBackward,
    /// Moves the subview's focus to its next field.
    SheetFocusNext,
    /// Focuses what the reader pointed at, as the arrows would: a click
    /// never acts.
    Point(IntegrationsTarget),
}

/// The command `event` stands for while the settings panel shows
/// Integrations.
pub(super) fn command_for_integrations_event(
    event: InputEvent,
    tab: &IntegrationsSettings,
    targets: &PointerTargets<IntegrationsTarget>,
) -> Option<CommandId> {
    let level = tab.level();
    let key = match event {
        // A host, the row adding one, or an item takes the focus; anything
        // else — a tab label above all — is the panel's to resolve.
        InputEvent::Mouse(mouse) => {
            if !matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
                return None;
            }
            return Some(match targets.at(Position::new(mouse.column, mouse.row)) {
                Some(target) if level != IntegrationsLevel::Sheet => {
                    CommandId::Integrations(IntegrationsInputCommand::Point(target))
                }
                _ => CommandId::FocusSettingsPanelAt {
                    column: mouse.column,
                    screen_row: mouse.row,
                },
            });
        }
        InputEvent::Paste(text) if level == IntegrationsLevel::Sheet => {
            return Some(CommandId::Integrations(IntegrationsInputCommand::Insert(
                TypedText::new(text),
            )));
        }
        InputEvent::Key(key) if key.kind == KeyEventKind::Press => key,
        _ => return None,
    };
    command_for_key(key, level).map(|command| match command {
        Keyed::Tab(command) => command,
        Keyed::Integrations(command) => CommandId::Integrations(command),
    })
}

enum Keyed {
    Tab(CommandId),
    Integrations(IntegrationsInputCommand),
}

fn command_for_key(key: KeyEvent, level: IntegrationsLevel) -> Option<Keyed> {
    use IntegrationsInputCommand as Command;
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL);
    let semantic = |id| Some(Keyed::Tab(CommandId::InvokeSemantic(id)));
    let command = match level {
        IntegrationsLevel::Sheet => match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => Command::Back,
            (KeyCode::Enter, _) => Command::Open,
            (KeyCode::Backspace, _) => Command::DeleteBackward,
            (KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down, _) => {
                Command::SheetFocusNext
            }
            (KeyCode::Char(character), _) if plain => {
                Command::Insert(TypedText::new(character.to_string()))
            }
            _ => return None,
        },
        IntegrationsLevel::Host | IntegrationsLevel::Hosts => {
            let host = level == IntegrationsLevel::Host;
            match (key.code, key.modifiers) {
                (KeyCode::Up, KeyModifiers::NONE) | (KeyCode::Char('p'), KeyModifiers::CONTROL) => {
                    Command::Previous
                }
                (KeyCode::Down, KeyModifiers::NONE)
                | (KeyCode::Char('n'), KeyModifiers::CONTROL) => Command::Next,
                (KeyCode::Enter, KeyModifiers::NONE) => Command::Open,
                (KeyCode::Char(' '), KeyModifiers::NONE) => Command::Toggle,
                (KeyCode::Char('r'), KeyModifiers::NONE) => Command::Recheck,
                (KeyCode::Esc | KeyCode::Left | KeyCode::Tab, KeyModifiers::NONE) if host => {
                    Command::Back
                }
                (KeyCode::Right, KeyModifiers::NONE) if host => return None,
                (KeyCode::Left, KeyModifiers::NONE) => {
                    return semantic(SemanticCommandId::SettingsTabPrevious);
                }
                (KeyCode::Right, KeyModifiers::NONE) => {
                    return semantic(SemanticCommandId::SettingsTabNext);
                }
                (KeyCode::Esc, KeyModifiers::NONE) => {
                    return semantic(SemanticCommandId::SettingsClose);
                }
                _ => return None,
            }
        }
    };
    Some(Keyed::Integrations(command))
}

/// The next moment the countdown the last frame drew on the tab reads
/// differently, and how long until then on the Session clock — none at all
/// where that moment has already come since the model was last told the
/// time — and none where the frame drew no countdown, so one nobody can see
/// wakes nothing.
pub(super) fn countdown_due(
    state: &super::state::TuiState,
) -> Option<(SessionTimestamp, std::time::Duration)> {
    if !state.settings_panel.shows_integrations() || !state.integrations_countdown_drawn.get() {
        return None;
    }
    let changes_at = state.model.integrations().countdown_changes_at()?;
    let ahead = changes_at.0.saturating_sub(state.session_now().0);
    Some((changes_at, std::time::Duration::from_millis(ahead)))
}

/// Text the reader typed or pasted into a subview, which may be a token: its
/// `Debug` shows none of it, and it is wiped once dropped.
#[derive(Clone, Eq, PartialEq)]
pub struct TypedText(Zeroizing<String>);

impl TypedText {
    pub fn new(text: impl Into<String>) -> Self {
        Self(Zeroizing::new(text.into()))
    }
}

impl std::fmt::Debug for TypedText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TypedText(<redacted>)")
    }
}

impl Application {
    /// Drains the Forge asks Settings → Integrations queued, for the runtime
    /// to carry out. Arriving on the tab reads every host afresh, and leaving
    /// it, or closing the panel, drops whatever a subview held: called once
    /// per loop iteration, so neither is missed.
    pub fn take_forge_asks(&mut self) -> Vec<ForgeAsk> {
        let shown = self.state.settings_panel.shows_integrations();
        if shown != self.state.integrations_shown {
            self.state.integrations_shown = shown;
            let tab = self.state.model.integrations_mut();
            if shown {
                tab.arrive();
            } else {
                tab.leave();
            }
        }
        // Told the time before every frame, so a countdown is drawn as it
        // stands whatever woke the loop.
        let now = self.state.session_now();
        let tab = self.state.model.integrations_mut();
        if shown {
            tab.tick(now);
        }
        tab.take_asks()
    }

    /// How long until the countdown the last frame drew on Integrations next
    /// reads differently, where it drew one.
    pub fn integrations_wakeup(&self) -> Option<std::time::Duration> {
        countdown_due(&self.state).map(|(_, wait)| wait)
    }

    /// Takes what a Forge answered into the shared state, closing the SSH
    /// aliases editor once what it saved is in, or saying which entry was
    /// refused.
    pub(super) fn take_forge_answer(&mut self, answer: ForgeAnswer) {
        let saving_aliases = |tab: &IntegrationsSettings| matches!(tab.sheet(), Some(IntegrationsSheet::SshAliases(sheet)) if sheet.saving);
        let now = self.state.session_now();
        let tab = self.state.model.integrations_mut();
        let was_saving = saving_aliases(tab);
        tab.tick(now);
        tab.take_answer(answer);
        if !self.state.settings_panel.list_editor_is_open()
            || !self.state.settings_panel.shows_integrations()
        {
            return;
        }
        let tab = self.state.model.integrations();
        match tab.sheet() {
            // Only the answer to the aliases' own save says anything of it.
            Some(IntegrationsSheet::SshAliases(sheet)) if was_saving && !saving_aliases(tab) => {
                if let (Some(failure), Some(editor)) =
                    (sheet.failure.clone(), self.state.settings_panel.edit_list())
                {
                    editor.report(failure);
                }
            }
            Some(IntegrationsSheet::SshAliases(_)) => {}
            _ => self.state.settings_panel.cancel_list_edit(),
        }
    }

    /// Whether the open list editor edits the focused host's SSH aliases.
    pub(super) fn edits_ssh_aliases(&self) -> bool {
        self.state.settings_panel.shows_integrations()
            && self.state.settings_panel.list_editor_is_open()
            && matches!(
                self.state.model.integrations().sheet(),
                Some(IntegrationsSheet::SshAliases(_))
            )
    }

    /// Saves the SSH aliases editor's entries, leaving it open on the entry
    /// refused, saying why none may be saved now, or until what it saved is
    /// in.
    pub(super) fn save_ssh_aliases(&mut self) {
        let Some(entries) = self
            .state
            .settings_panel
            .edit_list()
            .map(|editor| editor.entries().to_vec())
        else {
            return;
        };
        let saved = self
            .state
            .model
            .integrations_mut()
            .save_ssh_aliases(&entries);
        let Some(editor) = self.state.settings_panel.edit_list() else {
            return;
        };
        match saved {
            Ok(()) => editor.clear_error(),
            Err(AliasesRefused::Entry(refusal)) => editor.refuse(refusal.index, refusal.reason),
            Err(AliasesRefused::Unsaved(why)) => editor.report(why),
        }
    }

    /// Closes the SSH aliases editor without saving.
    pub(super) fn cancel_ssh_aliases(&mut self) {
        self.state.settings_panel.cancel_list_edit();
        self.state.model.integrations_mut().close_sheet();
    }

    /// Carries out one of the tab's own commands.
    pub(super) fn handle_integrations_command(
        &mut self,
        command: IntegrationsInputCommand,
    ) -> ApplicationTransition {
        use IntegrationsInputCommand as Command;
        if !self.state.settings_panel.shows_integrations() {
            return ApplicationTransition::Continue;
        }
        let tab = self.state.model.integrations_mut();
        let level = tab.level();
        match command {
            Command::Previous if level == IntegrationsLevel::Host => tab.item_previous(),
            Command::Previous => tab.select_previous(),
            Command::Next if level == IntegrationsLevel::Host => tab.item_next(),
            Command::Next => tab.select_next(),
            Command::Open => match level {
                IntegrationsLevel::Hosts => tab.open_selected(),
                IntegrationsLevel::Host => {
                    if let Activated::EditSshAliases(entries) = tab.activate_item() {
                        self.state.settings_panel.open_list_draft(
                            SSH_ALIASES,
                            ADD_AN_ALIAS,
                            entries,
                        );
                    }
                }
                IntegrationsLevel::Sheet => tab.submit(),
            },
            Command::Back => match level {
                IntegrationsLevel::Sheet => tab.close_sheet(),
                IntegrationsLevel::Host => tab.leave_host(),
                IntegrationsLevel::Hosts => {}
            },
            Command::Toggle => {
                if let Some(host) = tab.selected_host() {
                    tab.toggle_enabled(&host.host);
                }
            }
            Command::Recheck => {
                if let Some(host) = tab.selected_host() {
                    tab.recheck(&host.host);
                }
            }
            Command::Insert(TypedText(text)) => tab.insert(&text),
            Command::DeleteBackward => tab.delete_backward(),
            Command::SheetFocusNext => tab.sheet_focus_next(),
            Command::Point(IntegrationsTarget::Host(host)) => {
                tab.select(IntegrationsRow::Host(host));
            }
            Command::Point(IntegrationsTarget::AddHost) => {
                tab.select(IntegrationsRow::AddHost);
            }
            Command::Point(IntegrationsTarget::Item(item)) => {
                tab.focus_item(item);
            }
        }
        ApplicationTransition::Continue
    }
}
