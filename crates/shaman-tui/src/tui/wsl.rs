//! Terminal-side state, input mapping, and command handling for the Windows-only
//! `/wsl` overlay, driven directly by [`shaman_client_model::wsl::WslFlow`].

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use shaman_client_model::chord::Platform;
pub use shaman_client_model::wsl::{WslAnswer, WslAsk};
use shaman_client_model::wsl::{WslDistroAction, WslFlow, WslHandoffAction, WslSetupOptionField};

use crate::protocol::Outlook;

use super::{
    keymap::command_for_terminal_event,
    pointer_targets::PointerTargets,
    state::{Application, ApplicationTransition, CommandId, TuiState},
};

/// Clickable regions recorded when rendering the `/wsl` overlay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslPointerTarget {
    Distro(String),
    Action(WslDistroAction),
    OptionField(WslSetupOptionField),
    ConfirmationCancel,
    ConfirmationConfirm,
    ConsentCancel,
    ConsentAllow,
    HandoffAction(WslHandoffAction),
    CopyGuidanceCommand,
}

/// Terminal commands scoped to the `/wsl` overlay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslInputCommand {
    Previous,
    Next,
    ActionPrevious,
    ActionNext,
    Activate,
    ToggleOptions,
    OptionInsert(String),
    OptionBackspace,
    OptionTogglePairBack,
    OptionNextField,
    OptionPreviousField,
    CopyCommand,
    Refresh,
    Close,
    SwitchConfirmFocus,
    CancelModal,
    Pointer(WslPointerTarget),
}

/// Thin terminal-side surface state for `/wsl` (everything semantic lives in
/// [`WslFlow`] inside `ClientModel`).
#[derive(Clone, Debug, Default)]
pub(super) struct WslSurface {
    /// Focused action index on the selected distro.
    pub(super) action_focus: usize,
    /// The distro name and action list `action_focus` belonged to, so switching
    /// distros or changing states automatically resets focus back to the primary
    /// action (index 0).
    action_focus_key: Option<(String, Vec<WslDistroAction>)>,
    /// Focused button index on the post-setup handoff screen.
    pub(super) handoff_focus: usize,
    /// Clickable targets recorded by the last frame.
    pub(super) targets: PointerTargets<WslPointerTarget>,
}

impl WslSurface {
    pub(super) fn focused_action(&self, distro: &str, offered: &[WslDistroAction]) -> usize {
        if offered.is_empty() {
            return 0;
        }
        let matches_key = self
            .action_focus_key
            .as_ref()
            .is_some_and(|(name, actions)| name == distro && actions.as_slice() == offered);
        if matches_key {
            self.action_focus.min(offered.len() - 1)
        } else {
            0
        }
    }

    pub(super) fn set_action_focus(
        &mut self,
        distro: &str,
        offered: &[WslDistroAction],
        index: usize,
    ) {
        self.action_focus = if offered.is_empty() {
            0
        } else {
            index.min(offered.len() - 1)
        };
        self.action_focus_key = Some((distro.to_owned(), offered.to_vec()));
    }

    pub(super) fn focused_handoff_action(&self, offered: usize) -> usize {
        if offered == 0 {
            0
        } else {
            self.handoff_focus.min(offered - 1)
        }
    }

    pub(super) fn reset_focus(&mut self) {
        self.action_focus = 0;
        self.action_focus_key = None;
        self.handoff_focus = 0;
    }
}

/// Maps a terminal event into a [`CommandId`] while `/wsl` holds the keys.
pub(super) fn command_for_wsl_event(event: InputEvent, flow: &WslFlow) -> Option<CommandId> {
    match event {
        InputEvent::Mouse(_) => command_for_terminal_event(event),
        InputEvent::Paste(text) => {
            if flow.active_identity_consent().is_none()
                && flow.confirmation().is_none()
                && flow.handoff().is_none()
                && flow.options().expanded
            {
                Some(CommandId::Wsl(WslInputCommand::OptionInsert(text)))
            } else {
                None
            }
        }
        InputEvent::Key(key) if key.kind == KeyEventKind::Press => {
            command_for_wsl_key(key, flow).map(CommandId::Wsl)
        }
        _ => None,
    }
}

fn command_for_wsl_key(key: KeyEvent, flow: &WslFlow) -> Option<WslInputCommand> {
    // 1. Guarded ADR-0096 identity consent owns every key while open.
    if flow.active_identity_consent().is_some() {
        return match (key.code, key.modifiers) {
            (KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab, _) => {
                Some(WslInputCommand::SwitchConfirmFocus)
            }
            (KeyCode::Enter, KeyModifiers::NONE) => Some(WslInputCommand::Activate),
            (KeyCode::Esc, KeyModifiers::NONE) => Some(WslInputCommand::CancelModal),
            _ => None,
        };
    }

    // 2. Guarded Remove / Update / Set up again confirmation owns every key.
    if flow.confirmation().is_some() {
        return match (key.code, key.modifiers) {
            (KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab, _) => {
                Some(WslInputCommand::SwitchConfirmFocus)
            }
            (KeyCode::Enter, KeyModifiers::NONE) => Some(WslInputCommand::Activate),
            (KeyCode::Esc, KeyModifiers::NONE) => Some(WslInputCommand::CancelModal),
            _ => None,
        };
    }

    // 3. Post-setup handoff screen.
    if flow.handoff().is_some() {
        return match (key.code, key.modifiers) {
            (KeyCode::Left | KeyCode::Up, KeyModifiers::NONE) | (KeyCode::BackTab, _) => {
                Some(WslInputCommand::ActionPrevious)
            }
            (KeyCode::Right | KeyCode::Down | KeyCode::Tab, KeyModifiers::NONE) => {
                Some(WslInputCommand::ActionNext)
            }
            (KeyCode::Enter, KeyModifiers::NONE) => Some(WslInputCommand::Activate),
            (KeyCode::Char('c'), KeyModifiers::NONE) => Some(WslInputCommand::CopyCommand),
            (KeyCode::Esc, KeyModifiers::NONE) => Some(WslInputCommand::CancelModal),
            _ => None,
        };
    }

    // 4. Expanded lightweight secondary options on a ReadyToSetup distro.
    if flow.options().expanded
        && flow
            .selected_distro_reading()
            .is_some_and(|r| r.actions.contains(&WslDistroAction::ToggleOptions))
    {
        return match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) => Some(WslInputCommand::ToggleOptions),
            (KeyCode::Tab | KeyCode::Down, KeyModifiers::NONE) => {
                Some(WslInputCommand::OptionNextField)
            }
            (KeyCode::BackTab, _) | (KeyCode::Up, KeyModifiers::NONE) => {
                Some(WslInputCommand::OptionPreviousField)
            }
            (KeyCode::Enter, KeyModifiers::NONE) => Some(WslInputCommand::Activate),
            (KeyCode::Char(' '), KeyModifiers::NONE)
                if flow.options().focused == WslSetupOptionField::PairBack =>
            {
                Some(WslInputCommand::OptionTogglePairBack)
            }
            (KeyCode::Backspace, KeyModifiers::NONE) => Some(WslInputCommand::OptionBackspace),
            (KeyCode::Char(ch), modifiers)
                if !modifiers.intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
            {
                Some(WslInputCommand::OptionInsert(ch.to_string()))
            }
            _ => None,
        };
    }

    // 5. Main WSL distro list & host guidance view.
    match (key.code, key.modifiers) {
        (KeyCode::Up, KeyModifiers::NONE) | (KeyCode::Char('p'), KeyModifiers::CONTROL) => {
            Some(WslInputCommand::Previous)
        }
        (KeyCode::Down, KeyModifiers::NONE) | (KeyCode::Char('n'), KeyModifiers::CONTROL) => {
            Some(WslInputCommand::Next)
        }
        (KeyCode::Left, KeyModifiers::NONE) | (KeyCode::BackTab, _) => {
            Some(WslInputCommand::ActionPrevious)
        }
        (KeyCode::Right | KeyCode::Tab, KeyModifiers::NONE) => Some(WslInputCommand::ActionNext),
        (KeyCode::Enter, KeyModifiers::NONE) => Some(WslInputCommand::Activate),
        (KeyCode::Char('o'), KeyModifiers::NONE) => Some(WslInputCommand::ToggleOptions),
        (KeyCode::Char('c'), KeyModifiers::NONE) => Some(WslInputCommand::CopyCommand),
        (KeyCode::Char('r'), KeyModifiers::NONE) => Some(WslInputCommand::Refresh),
        (KeyCode::Esc, KeyModifiers::NONE) => Some(WslInputCommand::Close),
        _ => None,
    }
}

impl TuiState {
    pub(super) fn wsl_is_open(&self) -> bool {
        self.model.wsl().is_open()
    }

    pub(super) fn open_wsl(&mut self) {
        if self.platform != Platform::Windows {
            return;
        }
        self.close_composer_mode();
        self.connect_overlay.close(&mut self.model.discovery);
        self.wsl.reset_focus();
        self.model.wsl_mut().open();
    }

    pub(super) fn close_wsl(&mut self) {
        self.model.wsl_mut().close();
        self.wsl.reset_focus();
    }
}

impl Application {
    /// Drains queued WSL2 administration asks for the runtime to execute.
    pub fn take_wsl_asks(&mut self) -> Vec<WslAsk> {
        self.state.model.wsl_mut().take_asks()
    }

    /// Feeds a [`WslAnswer`] from the runtime back into the shared flow model.
    pub(super) fn take_wsl_answer(&mut self, answer: WslAnswer) {
        self.state.model.wsl_mut().take_answer(answer);
    }

    /// Handles `SemanticCommandId::WslOpen` (Windows-only; no-op on macOS/Linux).
    pub(super) fn invoke_wsl_open(&mut self) -> ApplicationTransition {
        if self.state.platform != Platform::Windows {
            return ApplicationTransition::Continue;
        }
        self.state.open_wsl();
        ApplicationTransition::Continue
    }

    /// Executes one `/wsl` overlay command against the shared [`WslFlow`].
    pub(super) fn handle_wsl_command(&mut self, command: WslInputCommand) -> ApplicationTransition {
        if !self.state.wsl_is_open() {
            return ApplicationTransition::Continue;
        }
        match command {
            WslInputCommand::Pointer(target) => self.handle_wsl_pointer(target),
            WslInputCommand::SwitchConfirmFocus => {
                if self.state.model.wsl().active_identity_consent().is_some() {
                    self.state.model.wsl_mut().consent_toggle_focus();
                } else if self.state.model.wsl().confirmation().is_some() {
                    self.state.model.wsl_mut().confirmation_toggle_focus();
                }
                ApplicationTransition::Continue
            }
            WslInputCommand::CancelModal => {
                if self.state.model.wsl().active_identity_consent().is_some() {
                    self.state.model.wsl_mut().consent_cancel();
                } else if self.state.model.wsl().confirmation().is_some() {
                    self.state.model.wsl_mut().confirmation_cancel();
                } else if self.state.model.wsl().handoff().is_some() {
                    self.state.model.wsl_mut().dismiss_handoff();
                    self.state.wsl.handoff_focus = 0;
                }
                ApplicationTransition::Continue
            }
            WslInputCommand::Previous => {
                if self.state.model.wsl_mut().select_previous() {
                    self.state.wsl.reset_focus();
                }
                ApplicationTransition::Continue
            }
            WslInputCommand::Next => {
                if self.state.model.wsl_mut().select_next() {
                    self.state.wsl.reset_focus();
                }
                ApplicationTransition::Continue
            }
            WslInputCommand::ActionPrevious => {
                if let Some(handoff) = self.state.model.wsl().handoff() {
                    if !handoff.actions.is_empty() {
                        let cur = self.state.wsl.focused_handoff_action(handoff.actions.len());
                        self.state.wsl.handoff_focus =
                            cur.checked_sub(1).unwrap_or(handoff.actions.len() - 1);
                    }
                } else if let Some(reading) = self.state.model.wsl().selected_distro_reading()
                    && !reading.actions.is_empty()
                {
                    let cur = self
                        .state
                        .wsl
                        .focused_action(&reading.name, &reading.actions);
                    let next = cur.checked_sub(1).unwrap_or(reading.actions.len() - 1);
                    self.state
                        .wsl
                        .set_action_focus(&reading.name, &reading.actions, next);
                }
                ApplicationTransition::Continue
            }
            WslInputCommand::ActionNext => {
                if let Some(handoff) = self.state.model.wsl().handoff() {
                    if !handoff.actions.is_empty() {
                        let cur = self.state.wsl.focused_handoff_action(handoff.actions.len());
                        self.state.wsl.handoff_focus = (cur + 1) % handoff.actions.len();
                    }
                } else if let Some(reading) = self.state.model.wsl().selected_distro_reading()
                    && !reading.actions.is_empty()
                {
                    let cur = self
                        .state
                        .wsl
                        .focused_action(&reading.name, &reading.actions);
                    let next = (cur + 1) % reading.actions.len();
                    self.state
                        .wsl
                        .set_action_focus(&reading.name, &reading.actions, next);
                }
                ApplicationTransition::Continue
            }
            WslInputCommand::ToggleOptions => {
                self.state.model.wsl_mut().toggle_options();
                ApplicationTransition::Continue
            }
            WslInputCommand::OptionNextField => {
                self.state.model.wsl_mut().options_mut().next_field();
                ApplicationTransition::Continue
            }
            WslInputCommand::OptionPreviousField => {
                self.state.model.wsl_mut().options_mut().previous_field();
                ApplicationTransition::Continue
            }
            WslInputCommand::OptionTogglePairBack => {
                self.state.model.wsl_mut().options_mut().toggle_pair_back();
                ApplicationTransition::Continue
            }
            WslInputCommand::OptionInsert(text) => {
                self.state.model.wsl_mut().options_mut().insert_text(&text);
                ApplicationTransition::Continue
            }
            WslInputCommand::OptionBackspace => {
                self.state.model.wsl_mut().options_mut().backspace();
                ApplicationTransition::Continue
            }
            WslInputCommand::Refresh => {
                self.state.model.wsl_mut().refresh();
                ApplicationTransition::Continue
            }
            WslInputCommand::Close => {
                self.state.close_wsl();
                ApplicationTransition::Continue
            }
            WslInputCommand::CopyCommand => self.copy_active_wsl_command(),
            WslInputCommand::Activate => self.activate_focused_wsl_item(),
        }
    }

    fn handle_wsl_pointer(&mut self, target: WslPointerTarget) -> ApplicationTransition {
        match target {
            WslPointerTarget::Distro(name) => {
                if self.state.model.wsl_mut().select_distro(&name) {
                    self.state.wsl.action_focus = 0;
                }
                ApplicationTransition::Continue
            }
            WslPointerTarget::Action(action) => self.run_wsl_distro_action(action),
            WslPointerTarget::OptionField(field) => {
                let options = self.state.model.wsl_mut().options_mut();
                options.focused = field;
                if field == WslSetupOptionField::PairBack {
                    options.toggle_pair_back();
                }
                ApplicationTransition::Continue
            }
            WslPointerTarget::ConfirmationCancel => {
                self.state.model.wsl_mut().confirmation_cancel();
                ApplicationTransition::Continue
            }
            WslPointerTarget::ConfirmationConfirm => {
                self.state.model.wsl_mut().confirmation_accept();
                ApplicationTransition::Continue
            }
            WslPointerTarget::ConsentCancel => {
                self.state.model.wsl_mut().consent_cancel();
                ApplicationTransition::Continue
            }
            WslPointerTarget::ConsentAllow => {
                self.state.model.wsl_mut().consent_approve();
                ApplicationTransition::Continue
            }
            WslPointerTarget::HandoffAction(action) => self.run_wsl_handoff_action(action),
            WslPointerTarget::CopyGuidanceCommand => self.copy_active_wsl_command(),
        }
    }

    fn activate_focused_wsl_item(&mut self) -> ApplicationTransition {
        if self.state.model.wsl().active_identity_consent().is_some() {
            self.state.model.wsl_mut().consent_choose();
            return ApplicationTransition::Continue;
        }
        if self.state.model.wsl().confirmation().is_some() {
            self.state.model.wsl_mut().confirmation_choose();
            return ApplicationTransition::Continue;
        }
        if let Some(handoff) = self.state.model.wsl().handoff() {
            let index = self.state.wsl.focused_handoff_action(handoff.actions.len());
            if let Some(&action) = handoff.actions.get(index) {
                return self.run_wsl_handoff_action(action);
            }
            return ApplicationTransition::Continue;
        }
        if self.state.model.wsl().options().expanded
            && let Some(reading) = self.state.model.wsl().selected_distro_reading()
            && reading.actions.contains(&WslDistroAction::ToggleOptions)
        {
            self.state.model.wsl_mut().start_setup(&reading.name);
            return ApplicationTransition::Continue;
        }
        if let Some(reading) = self.state.model.wsl().selected_distro_reading() {
            let index = self
                .state
                .wsl
                .focused_action(&reading.name, &reading.actions);
            if let Some(&action) = reading.actions.get(index) {
                return self.run_wsl_distro_action(action);
            }
        }
        ApplicationTransition::Continue
    }

    fn run_wsl_distro_action(&mut self, action: WslDistroAction) -> ApplicationTransition {
        let Some(reading) = self.state.model.wsl().selected_distro_reading() else {
            return ApplicationTransition::Continue;
        };
        let distro = reading.name.clone();
        match action {
            WslDistroAction::SetUp => {
                self.state.model.wsl_mut().start_setup(&distro);
                self.state.wsl.action_focus = 0;
                ApplicationTransition::Continue
            }
            WslDistroAction::ToggleOptions => {
                self.state.model.wsl_mut().toggle_options();
                ApplicationTransition::Continue
            }
            WslDistroAction::CancelSetup => {
                self.state.model.wsl_mut().cancel_setup(&distro);
                ApplicationTransition::Continue
            }
            WslDistroAction::SwitchOutlook => {
                if let Some(remote_name) = reading.remote_name {
                    self.switch_outlook_to_wsl_remote(remote_name)
                } else {
                    ApplicationTransition::Continue
                }
            }
            WslDistroAction::Start => {
                self.state.model.wsl_mut().start_distro(&distro);
                ApplicationTransition::Continue
            }
            WslDistroAction::PairBack => {
                self.state.model.wsl_mut().pair_back(&distro, None);
                ApplicationTransition::Continue
            }
            WslDistroAction::Update => {
                let active_sessions = reading
                    .remote_name
                    .as_deref()
                    .map(|name| {
                        self.state
                            .model
                            .working_sessions_on(&Outlook::Remote(name.to_owned()))
                    })
                    .unwrap_or(0);
                self.state
                    .model
                    .wsl_mut()
                    .request_update(&distro, active_sessions);
                ApplicationTransition::Continue
            }
            WslDistroAction::SetUpAgain => {
                self.state.model.wsl_mut().request_set_up_again(&distro);
                ApplicationTransition::Continue
            }
            WslDistroAction::Remove => {
                self.state.model.wsl_mut().request_remove(&distro);
                ApplicationTransition::Continue
            }
        }
    }

    fn run_wsl_handoff_action(&mut self, action: WslHandoffAction) -> ApplicationTransition {
        let Some(handoff) = self.state.model.wsl().handoff() else {
            return ApplicationTransition::Continue;
        };
        match action {
            WslHandoffAction::SwitchOutlook => {
                self.state.model.wsl_mut().dismiss_handoff();
                self.switch_outlook_to_wsl_remote(handoff.remote_name)
            }
            WslHandoffAction::CopyCommand => {
                self.state.model.wsl_mut().note_copied("WSL command");
                ApplicationTransition::CopyToClipboard(handoff.wsl_command.into())
            }
            WslHandoffAction::Done => {
                self.state.model.wsl_mut().dismiss_handoff();
                self.state.wsl.handoff_focus = 0;
                ApplicationTransition::Continue
            }
        }
    }

    fn copy_active_wsl_command(&mut self) -> ApplicationTransition {
        if let Some(handoff) = self.state.model.wsl().handoff() {
            self.state.model.wsl_mut().note_copied("WSL command");
            return ApplicationTransition::CopyToClipboard(handoff.wsl_command.into());
        }
        if let Some(command) = self.state.model.wsl().host_reading().guidance_command() {
            self.state.model.wsl_mut().note_copied(command);
            return ApplicationTransition::CopyToClipboard(command.to_owned().into());
        }
        if let Some(command) = self
            .state
            .model
            .wsl()
            .selected_distro_reading()
            .and_then(|r| r.copyable_command)
        {
            self.state.model.wsl_mut().note_copied(&command);
            return ApplicationTransition::CopyToClipboard(command.into());
        }
        ApplicationTransition::Continue
    }

    fn switch_outlook_to_wsl_remote(&mut self, remote_name: String) -> ApplicationTransition {
        let outlook = Outlook::Remote(remote_name);
        self.state.close_wsl();
        self.state.settings_panel.close();
        if *self.state.model.outlook() == outlook {
            return ApplicationTransition::Continue;
        }
        self.state.turn_outlook(outlook.clone());
        let catalog_origins = self.state.catalog_origins();
        ApplicationTransition::TurnOutlook {
            outlook,
            catalog_origins,
        }
    }
}
