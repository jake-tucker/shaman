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
    Activated, HostItem, IntegrationsLevel, IntegrationsRow, IntegrationsSettings,
    IntegrationsSheet, SSH_ALIASES,
};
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
    Insert(String),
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
                text,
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
            (KeyCode::Char(character), _) if plain => Command::Insert(character.to_string()),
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

/// Whether the tab, shown, counts down to a moment yet to come, so the
/// run loop's tick keeps telling the model the time.
pub(super) fn counts_down(state: &super::state::TuiState) -> bool {
    state.settings_panel.shows_integrations() && state.model.integrations().counts_down()
}

/// Tells the model the time on the tick, while the tab is shown.
pub(super) fn tick(state: &mut super::state::TuiState) {
    if state.settings_panel.shows_integrations() {
        state.model.integrations_mut().tick(SessionTimestamp::now());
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
                tab.tick(SessionTimestamp::now());
                tab.arrive();
            } else {
                tab.leave();
            }
        }
        self.state.model.integrations_mut().take_asks()
    }

    /// Takes what a Forge answered into the shared state, closing the SSH
    /// aliases editor once what it saved is in, or saying which entry was
    /// refused.
    pub(super) fn take_forge_answer(&mut self, answer: ForgeAnswer) {
        let tab = self.state.model.integrations_mut();
        tab.tick(SessionTimestamp::now());
        tab.take_answer(answer);
        if !self.state.settings_panel.list_editor_is_open()
            || !self.state.settings_panel.shows_integrations()
        {
            return;
        }
        match self.state.model.integrations().sheet() {
            Some(IntegrationsSheet::SshAliases(sheet)) => {
                if let (Some(failure), Some(editor)) =
                    (&sheet.failure, self.state.settings_panel.edit_list())
                {
                    editor.report(failure.clone());
                }
            }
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
    /// refused, or until what it saved is in.
    pub(super) fn save_ssh_aliases(&mut self) {
        let Some(entries) = self
            .state
            .settings_panel
            .edit_list()
            .map(|editor| editor.entries().to_vec())
        else {
            return;
        };
        if let Err(refusal) = self
            .state
            .model
            .integrations_mut()
            .save_ssh_aliases(&entries)
            && let Some(editor) = self.state.settings_panel.edit_list()
        {
            editor.refuse(refusal.index, refusal.reason);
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
            Command::Insert(text) => tab.insert(&text),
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
