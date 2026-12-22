//! Terminal input and placement for the shared command palette.
use super::*;
use crate::tui::list_window::ListWindow;
use shaman_client_model::{client::PaneVisibility, palette::PaletteRow};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaletteInput {
    Edit(crate::tui::TextEdit),
    Leader,
    Wheel(ScrollDirection),
    Press(Position),
    Release(Position),
    Step(isize),
    Page(isize),
    Activate(SemanticCommandId),
}

#[derive(Clone, Debug, Default)]
pub(in crate::tui) struct TerminalPalette {
    pub(in crate::tui) window: ListWindow,
    pub(in crate::tui) caret: crate::tui::field_caret::FieldCaret<()>,
    leader: bool,
    pub(in crate::tui) area: Cell<ratatui::layout::Rect>,
    pub(in crate::tui) targets: crate::tui::pointer_targets::PointerTargets<SemanticCommandId>,
    press: Option<Position>,
}

impl TuiState {
    pub(in crate::tui) fn palette_visible(&self) -> bool {
        self.model.command_palette().is_open() || self.confirm_delete.is_some()
    }

    pub(super) fn close_palette(&mut self) {
        self.model.command_palette_mut().close();
        self.confirm_delete = None;
        self.palette = TerminalPalette::default();
    }

    pub(super) fn palette_input(&self, event: InputEvent) -> Option<CommandId> {
        use crate::tui::{
            commands::{command_for_leader_key, is_leader},
            field_caret::{TextEdit, text_edit},
        };
        let close = CommandId::InvokeSemantic(SemanticCommandId::CommandPaletteOpen);
        let command = match event {
            InputEvent::Mouse(mouse) => {
                let position = Position::new(mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => PaletteInput::Press(position),
                    MouseEventKind::Up(MouseButton::Left) => PaletteInput::Release(position),
                    MouseEventKind::ScrollUp
                        if self.confirm_delete.is_none()
                            && self.palette.area.get().contains(position) =>
                    {
                        PaletteInput::Wheel(ScrollDirection::Up)
                    }
                    MouseEventKind::ScrollDown
                        if self.confirm_delete.is_none()
                            && self.palette.area.get().contains(position) =>
                    {
                        PaletteInput::Wheel(ScrollDirection::Down)
                    }
                    _ => return None,
                }
            }
            InputEvent::Paste(_) if self.confirm_delete.is_some() => return None,
            InputEvent::Paste(text) => PaletteInput::Edit(TextEdit::Insert(text)),
            InputEvent::Key(key) if key.kind == KeyEventKind::Press => {
                if key.code == KeyCode::Esc
                    || (self.palette.leader
                        && command_for_leader_key(key)
                            == Some(SemanticCommandId::CommandPaletteOpen))
                {
                    return Some(close);
                }
                match (key.code, key.modifiers) {
                    _ if is_leader(key) => PaletteInput::Leader,
                    (KeyCode::Enter, KeyModifiers::NONE) if self.confirm_delete.is_some() => {
                        PaletteInput::Activate(SemanticCommandId::SessionDelete)
                    }
                    _ if self.confirm_delete.is_some() => return None,
                    (KeyCode::Up, KeyModifiers::NONE)
                    | (KeyCode::Char('p'), KeyModifiers::CONTROL) => PaletteInput::Step(-1),
                    (KeyCode::Down, KeyModifiers::NONE)
                    | (KeyCode::Char('n'), KeyModifiers::CONTROL) => PaletteInput::Step(1),
                    (KeyCode::PageUp, KeyModifiers::NONE) => PaletteInput::Page(-1),
                    (KeyCode::PageDown, KeyModifiers::NONE) => PaletteInput::Page(1),
                    (KeyCode::Enter, KeyModifiers::NONE) => PaletteInput::Activate(
                        self.model.active_palette_command(&self.palette_rows())?,
                    ),
                    (_, modifiers)
                        if !modifiers.intersects(KeyModifiers::SUPER | KeyModifiers::ALT) =>
                    {
                        PaletteInput::Edit(text_edit(key)?)
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(CommandId::Palette(command))
    }

    pub(in crate::tui) fn can_confirm_delete(&self, target: &SessionReference) -> bool {
        self.model.open().reference() == Some(target)
            && self.with_availability(|ctx| {
                self.model
                    .command_availability(SemanticCommandId::SessionDelete, ctx)
                    .is_available()
            })
    }

    pub(in crate::tui) fn with_availability<R>(
        &self,
        read: impl FnOnce(&AvailabilityContext<'_>) -> R,
    ) -> R {
        let current_model = self
            .model_picker
            .cached_model_for_options(self.agent_selection().as_ref());
        read(&AvailabilityContext {
            platform: self.platform,
            in_sidekick_workspace: self.open_session_is_sidekicks(),
            current_model: current_model.as_ref(),
            ..AvailabilityContext::for_tui()
        })
    }

    pub(in crate::tui) fn palette_rows(&self) -> Vec<PaletteRow> {
        use shaman_client_model::keys::FocusedSurface;
        let focus = if self.sidebar.column().claims_keys() {
            FocusedSurface::Sidebar
        } else if self.aside.column().claims_keys() {
            FocusedSurface::Aside
        } else {
            FocusedSurface::Main
        };
        self.with_availability(|ctx| {
            self.model.palette_rows_with_focus(
                self.model.command_palette().query(),
                ctx,
                PaneVisibility {
                    sidebar_shown: self.sidebar.column().is_revealed(),
                    aside_shown: self.aside.column().is_revealed(),
                },
                focus,
            )
        })
    }

    pub(super) fn toggle_palette(&mut self) {
        if matches!(self.model.composer_mode(), ComposerMode::Leader) {
            self.close_composer_mode();
        }

        if self.palette_visible() {
            self.close_palette();
        } else if !self.reconnect_overlay_visible()
            && self.model.update().applying_overlay().is_none()
            && !self.approval_posture_picker.is_open()
            && matches!(
                self.top_selection_overlay(),
                None | Some(SelectionSurface::Completions)
            )
            && !matches!(
                self.model.composer_mode(),
                ComposerMode::InterruptConfirmation { .. }
            )
        {
            self.palette = TerminalPalette::default();
            self.palette.window.open();
            self.model.command_palette_mut().open();
        }
    }
}

impl Application {
    pub(super) fn handle_palette(&mut self, input: PaletteInput) -> Result<ApplicationTransition> {
        let state = &mut self.state;
        if !state.palette_visible() {
            return Ok(ApplicationTransition::Continue);
        }
        state.palette.leader = false;
        match input {
            PaletteInput::Press(position) => state.palette.press = Some(position),
            PaletteInput::Release(position) => {
                let Some(start) = state.palette.press.take() else {
                    return Ok(ApplicationTransition::Continue);
                };
                let area = state.palette.area.get();
                if !area.contains(position) && !area.contains(start) {
                    state.close_palette();
                } else if let Some(id) = state.palette.targets.at(position)
                    && state.palette.targets.at(start) == Some(id)
                {
                    return self.activate_palette_command(id);
                }
            }
            PaletteInput::Wheel(direction) => {
                let rows = state.palette_rows();
                let window = &state.palette.window;
                let capacity = window.capacity();
                let first = match direction {
                    ScrollDirection::Up => window.first().saturating_sub(WHEEL_SCROLL_ROWS),
                    ScrollDirection::Down => (window.first() + WHEEL_SCROLL_ROWS)
                        .min(rows.len().saturating_sub(capacity)),
                };
                window.scroll_to(first);
                // Keep Enter attached to a visible row after scrolling.
                let active = state.model.active_palette_command(&rows);
                let mut visible =
                    rows.iter()
                        .skip(first)
                        .take(capacity)
                        .filter_map(|row| match row {
                            PaletteRow::Header(_) => None,
                            PaletteRow::Command(cmd) => Some(cmd.id),
                        });
                if !visible.clone().any(|id| Some(id) == active)
                    && let Some(id) = visible.next()
                {
                    state.model.command_palette_mut().select(id);
                }
            }
            PaletteInput::Step(delta) => {
                state
                    .model
                    .move_palette_selection(&state.palette_rows(), delta);
                state.palette.window.reveal();
            }
            PaletteInput::Page(direction) => {
                let step = state.palette.window.capacity().max(1) as isize;
                state
                    .model
                    .page_palette_selection(&state.palette_rows(), direction * step);
                state.palette.window.reveal();
            }
            PaletteInput::Leader => state.palette.leader = true,
            PaletteInput::Edit(edit) => {
                let palette = state.model.command_palette_mut();
                let query = palette.query().to_owned();
                state
                    .palette
                    .caret
                    .edit((), &query, u16::MAX, edit, |text| {
                        let plain: String = text.chars().filter(|c| !c.is_control()).collect();
                        palette.set_query(&plain);
                        state.palette.window.open();
                        plain.len()
                    });
            }
            PaletteInput::Activate(id) => return self.activate_palette_command(id),
        }
        Ok(ApplicationTransition::Continue)
    }

    fn activate_palette_command(&mut self, id: SemanticCommandId) -> Result<ApplicationTransition> {
        if let Some(target) = self.state.confirm_delete.as_ref() {
            if id != SemanticCommandId::SessionDelete || !self.state.can_confirm_delete(target) {
                return Ok(ApplicationTransition::Continue);
            }
            let invocation = id.on_session(target.clone());
            self.state.close_palette();
            return self.invoke_semantic(invocation);
        }
        // A pointer may name an entry drawn before the last server event.
        let rows = self.state.palette_rows();
        let Some(PaletteRow::Command(command)) = rows
            .iter()
            .find(|row| matches!(row, PaletteRow::Command(cmd) if cmd.id == id))
        else {
            return Ok(ApplicationTransition::Continue);
        };
        self.state.model.command_palette_mut().select(id);
        if command.is_dimmed() {
            return Ok(ApplicationTransition::Continue);
        }
        self.state.close_palette();
        match id {
            SemanticCommandId::SessionDelete => {
                self.state.confirm_delete = self.state.model.open().reference().cloned();
                Ok(ApplicationTransition::Continue)
            }
            SemanticCommandId::SessionSettle if self.state.model.open_session_is_settled() => {
                self.invoke_semantic(SemanticCommandId::SessionUnsettle)
            }
            _ => self.invoke_semantic(id),
        }
    }
}
