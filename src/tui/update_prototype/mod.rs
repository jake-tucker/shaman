//! Entry point and interactive event loop for the throwaway TUI update prototype (#956).
//!
//! Run with: `cargo run -- prototype-update` (optional `--variant A|B|C`).

mod shared;
mod switcher;
mod variant_a;
mod variant_b;
mod variant_c;

use std::{
    io::{self, Stdout},
    time::Duration,
};

use anyhow::Result;
use crossterm::{
    cursor::{Hide, Show},
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, MouseButton, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
};

use shared::{ActiveSurface, ClickAction, DrawerTab, MainView, ProtoOutlook, ProtoState, UpdateState, Variant};
use switcher::SWITCHER_HEIGHT;

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<(Self, Terminal<CrosstermBackend<Stdout>>)> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture, Hide)?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok((Self, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, Show, DisableMouseCapture, LeaveAlternateScreen);
    }
}

pub fn run(initial_variant: Option<char>) -> Result<()> {
    let variant = match initial_variant.map(|c| c.to_ascii_uppercase()) {
        Some('B') => Variant::B,
        Some('C') => Variant::C,
        _ => Variant::A,
    };

    let (_guard, mut terminal) = TerminalGuard::enter()?;
    let mut state = ProtoState::new(variant);

    loop {
        let theme = state.theme_preset.resolve();
        terminal.draw(|frame| {
            state.hits.clear();
            let full = frame.area();
            let [app_area, bar_area] = Layout::vertical([
                Constraint::Min(8),
                Constraint::Length(SWITCHER_HEIGHT),
            ])
            .areas(full);

            if let ActiveSurface::PostApplyTerminal(outcome) = state.surface {
                shared::render_post_apply_terminal(frame, &mut state, app_area, outcome, &theme);
            } else {
                match state.variant {
                    Variant::A => variant_a::render(frame, &mut state, app_area, &theme),
                    Variant::B => variant_b::render(frame, &mut state, app_area, &theme),
                    Variant::C => variant_c::render(frame, &mut state, app_area, &theme),
                }
            }

            switcher::render(frame, &mut state, bar_area);
        })?;

        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if handle_key(&mut state, key) {
                        break;
                    }
                }
                Event::Mouse(mouse) if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) => {
                    if let Some(action) = state.hit_at(mouse.column, mouse.row) {
                        handle_click(&mut state, action);
                    }
                }
                _ => {}
            }
        } else {
            state.on_tick();
        }
    }

    Ok(())
}

/// Returns `true` when the user wants to quit the prototype.
fn handle_key(state: &mut ProtoState, key: KeyEvent) -> bool {
    // Ctrl+C always exits cleanly.
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
        return true;
    }

    // Global variant & scenario switching that ALWAYS works even inside overlays (except when typing
    // in the slash composer).
    if state.surface != ActiveSurface::ComposerSlash {
        match key.code {
            KeyCode::F(1) | KeyCode::Char('[') => {
                state.variant = state.variant.prev();
                state.variant_a_armed = false;
                return false;
            }
            KeyCode::F(2) | KeyCode::Char(']') => {
                state.variant = state.variant.next();
                state.variant_a_armed = false;
                return false;
            }
            KeyCode::F(3) => {
                state.apply_scenario(state.scenario.next());
                return false;
            }
            _ => {}
        }
    }

    // Post-apply simulated terminal screen
    if matches!(state.surface, ActiveSurface::PostApplyTerminal(_)) {
        match key.code {
            KeyCode::Char('r') => {
                state.apply_scenario(state.scenario);
            }
            KeyCode::Char('q') => return true,
            KeyCode::Enter | KeyCode::Esc | KeyCode::Char(' ') => {
                state.surface = ActiveSurface::None;
                state.apply_scenario(scenario_after_apply(state.scenario));
            }
            _ => {
                state.surface = ActiveSurface::None;
            }
        }
        return false;
    }

    // `/` Slash command composer mode
    if state.surface == ActiveSurface::ComposerSlash {
        return handle_slash_composer_key(state, key);
    }

    // Confirm modal (Variant B stacked modal or Variant C docked confirm step)
    if state.surface == ActiveSurface::ConfirmModal
        || (state.surface == ActiveSurface::UpdateOverlay
            && state.variant == Variant::C
            && state.drawer_tab == DrawerTab::Confirm)
    {
        return handle_confirm_key(state, key);
    }

    // `/update` overlay
    if state.surface == ActiveSurface::UpdateOverlay {
        return handle_update_overlay_key(state, key);
    }

    // `/settings` overlay
    if state.surface == ActiveSurface::SettingsPanel {
        return handle_settings_key(state, key);
    }

    // Main view (no overlay open)
    // Variant A strictly honors CONTEXT.md's Notice rule: the reader's next interaction dismisses
    // a transient Notice! (Variant/scenario switcher keys shouldn't hide it before the user inspects
    // it, so we only dismiss on interactive main-view keys like Enter, Space, '/', etc., or 'x'.)
    match key.code {
        KeyCode::Char('q') => return true,
        KeyCode::Left => state.variant = state.variant.prev(),
        KeyCode::Right => state.variant = state.variant.next(),
        KeyCode::Char('1') => state.variant = Variant::A,
        KeyCode::Char('2') => state.variant = Variant::B,
        KeyCode::Char('3') => state.variant = Variant::C,
        KeyCode::Char('n') => state.apply_scenario(state.scenario.next()),
        KeyCode::Char('p') => state.apply_scenario(state.scenario.prev()),
        KeyCode::Char('v') => {
            state.view = match state.view {
                MainView::Session => MainView::Landing,
                MainView::Landing => MainView::Session,
            };
        }
        KeyCode::Char('o') => {
            state.outlook = match state.outlook {
                ProtoOutlook::Local => ProtoOutlook::Remote("workstation"),
                ProtoOutlook::Remote(_) => ProtoOutlook::Local,
            };
        }
        KeyCode::Char('w') => {
            state.working_sessions = (state.working_sessions + 1) % 3;
        }
        KeyCode::Char('k') => {
            state.os_target = state.os_target.next();
        }
        KeyCode::Char('b') => {
            state.sidebar_open = !state.sidebar_open;
        }
        KeyCode::Char('t') => {
            state.theme_preset = state.theme_preset.next();
        }
        KeyCode::Char('r') => {
            state.apply_scenario(state.scenario);
            state.flash("Reset scenario state (Notice / Snooze restored)");
        }
        KeyCode::Char('u') => {
            open_update(state);
        }
        KeyCode::Char('g') => {
            state.surface = ActiveSurface::SettingsPanel;
            state.settings_tab = 0;
            state.settings_row = 0;
        }
        KeyCode::Char('/') => {
            // Simulates real TUI interaction: typing in the composer also dismisses any transient
            // Notice per CONTEXT.md!
            state.notice_dismissed = true;
            state.surface = ActiveSurface::ComposerSlash;
            state.composer_draft = "/".to_owned();
            state.slash_selected = 0;
        }
        KeyCode::Esc | KeyCode::Char(' ') => {
            // Demonstrates transient Notice dismissal on interaction
            if !state.notice_dismissed {
                state.notice_dismissed = true;
                state.flash("Dismissed transient Notice (press r to restore)");
            }
        }
        _ => {}
    }

    false
}

fn scenario_after_apply(current: shared::Scenario) -> shared::Scenario {
    match current {
        shared::Scenario::ApplyingUnixReexec
        | shared::Scenario::ApplyingCleanExit
        | shared::Scenario::ApplyingRollback => shared::Scenario::Ready,
        other => other,
    }
}

fn open_update(state: &mut ProtoState) {
    state.variant_a_armed = false;
    state.notes_scroll = 0;
    state.variant_b_action = 0;
    state.drawer_tab = DrawerTab::Overview;
    state.surface = ActiveSurface::UpdateOverlay;
}

fn handle_slash_composer_key(state: &mut ProtoState, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc => {
            state.composer_draft.clear();
            state.surface = ActiveSurface::None;
        }
        KeyCode::Up => {
            state.slash_selected = state.slash_selected.saturating_sub(1);
        }
        KeyCode::Down => {
            let count = state.filtered_slash_entries().len();
            if count > 0 {
                state.slash_selected = (state.slash_selected + 1).min(count - 1);
            }
        }
        KeyCode::Backspace => {
            state.composer_draft.pop();
            state.slash_selected = 0;
            if state.composer_draft.is_empty() {
                state.surface = ActiveSurface::None;
            }
        }
        KeyCode::Enter => {
            let entries = state.filtered_slash_entries();
            let chosen = entries
                .get(state.slash_selected.min(entries.len().saturating_sub(1)))
                .map(|e| e.name)
                .unwrap_or(state.composer_draft.trim());
            match chosen {
                "/update" => {
                    state.composer_draft.clear();
                    open_update(state);
                }
                "/settings" => {
                    state.composer_draft.clear();
                    state.surface = ActiveSurface::SettingsPanel;
                    state.settings_tab = 0;
                    state.settings_row = 0;
                }
                other => {
                    let msg = format!("Prototype handles /update and /settings (selected {other})");
                    state.composer_draft.clear();
                    state.surface = ActiveSurface::None;
                    state.flash(msg);
                }
            }
        }
        KeyCode::Char(ch) => {
            state.composer_draft.push(ch);
            state.slash_selected = 0;
        }
        _ => {}
    }
    false
}

fn handle_confirm_key(state: &mut ProtoState, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc => {
            if state.variant == Variant::C {
                state.drawer_tab = DrawerTab::Overview;
                state.surface = ActiveSurface::UpdateOverlay;
            } else {
                state.surface = ActiveSurface::UpdateOverlay;
            }
        }
        KeyCode::Left | KeyCode::Right | KeyCode::Tab => {
            state.confirm_focus_accept = !state.confirm_focus_accept;
        }
        KeyCode::Enter => {
            if state.variant == Variant::C || state.confirm_focus_accept {
                state.trigger_apply_now();
            } else {
                state.surface = ActiveSurface::UpdateOverlay;
            }
        }
        KeyCode::Char('1') => state.variant = Variant::A,
        KeyCode::Char('2') => state.variant = Variant::B,
        KeyCode::Char('3') => {
            state.variant = Variant::C;
            state.drawer_tab = DrawerTab::Confirm;
        }
        _ => {}
    }
    false
}

fn handle_update_overlay_key(state: &mut ProtoState, key: KeyEvent) -> bool {
    // Variant A inline press-again arming: pressing u/Enter fires apply; ANY other key disarms!
    if state.variant == Variant::A && state.variant_a_armed {
        match key.code {
            KeyCode::Char('u') | KeyCode::Enter => {
                state.trigger_apply_now();
            }
            _ => {
                state.variant_a_armed = false;
                state.flash("Cancelled update confirmation");
            }
        }
        return false;
    }

    match key.code {
        KeyCode::Esc => {
            state.surface = ActiveSurface::None;
        }
        KeyCode::Char('q') => return true,
        KeyCode::Char('1') if state.variant == Variant::C => {
            state.drawer_tab = DrawerTab::Overview;
        }
        KeyCode::Char('2') if state.variant == Variant::C => {
            state.drawer_tab = DrawerTab::ReleaseNotes;
        }
        KeyCode::Tab | KeyCode::Char('n') if state.variant == Variant::C => {
            state.drawer_tab = match state.drawer_tab {
                DrawerTab::Overview => DrawerTab::ReleaseNotes,
                DrawerTab::ReleaseNotes => DrawerTab::Overview,
                DrawerTab::Confirm => DrawerTab::Overview,
            };
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if state.variant == Variant::B {
                state.variant_b_action = state.variant_b_action.saturating_sub(1);
            } else {
                state.notes_scroll = state.notes_scroll.saturating_sub(1);
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if state.variant == Variant::B {
                let len = variant_b::action_labels(state).len();
                if len > 0 {
                    state.variant_b_action = (state.variant_b_action + 1).min(len - 1);
                }
            } else {
                state.notes_scroll = state.notes_scroll.saturating_add(1);
            }
        }
        KeyCode::PageUp => {
            state.notes_scroll = state.notes_scroll.saturating_sub(5);
        }
        KeyCode::PageDown => {
            state.notes_scroll = state.notes_scroll.saturating_add(5);
        }
        KeyCode::Char('c') => {
            state.trigger_check();
        }
        KeyCode::Char('d') if matches!(state.update_state, UpdateState::Available { manual: None }) => {
            state.trigger_download();
        }
        KeyCode::Char('s') if state.variant != Variant::A => {
            state.snooze();
        }
        KeyCode::Char('g') => {
            state.flash(format!("Copied {}", shared::RELEASE_URL));
        }
        KeyCode::Char('y') => {
            if let UpdateState::Available { manual: Some(reason) } = state.update_state {
                state.flash(format!("Copied: {}", reason.command(state.os_target)));
            }
        }
        KeyCode::Char('u') => {
            trigger_primary_overlay_action(state);
        }
        KeyCode::Enter => {
            if state.variant == Variant::B {
                let actions = variant_b::action_labels(state);
                if let Some(&(_, act)) = actions.get(state.variant_b_action) {
                    handle_click(state, act);
                }
            } else {
                trigger_primary_overlay_action(state);
            }
        }
        KeyCode::Char('o') => {
            state.outlook = match state.outlook {
                ProtoOutlook::Local => ProtoOutlook::Remote("workstation"),
                ProtoOutlook::Remote(_) => ProtoOutlook::Local,
            };
        }
        KeyCode::Char('w') => {
            state.working_sessions = (state.working_sessions + 1) % 3;
        }
        _ => {}
    }
    false
}

fn trigger_primary_overlay_action(state: &mut ProtoState) {
    match state.update_state {
        UpdateState::Ready => match state.variant {
            Variant::A => {
                state.variant_a_armed = true;
            }
            Variant::B => {
                state.confirm_focus_accept = true;
                state.surface = ActiveSurface::ConfirmModal;
            }
            Variant::C => {
                state.drawer_tab = DrawerTab::Confirm;
            }
        },
        UpdateState::Available { manual: None } => {
            state.trigger_download();
        }
        UpdateState::Available { manual: Some(reason) } => {
            state.flash(format!("Copied: {}", reason.command(state.os_target)));
        }
        UpdateState::Error { .. } | UpdateState::UpToDate => {
            state.trigger_check();
        }
        _ => {}
    }
}

fn handle_settings_key(state: &mut ProtoState, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc => {
            state.surface = ActiveSurface::None;
        }
        KeyCode::Char('q') => return true,
        KeyCode::Up | KeyCode::Char('k') => {
            state.settings_row = state.settings_row.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            state.settings_row = (state.settings_row + 1).min(4);
        }
        KeyCode::Left => {
            state.settings_tab = state.settings_tab.saturating_sub(1);
        }
        KeyCode::Right => {
            state.settings_tab = (state.settings_tab + 1).min(5);
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            let is_software_row = state.variant == Variant::B && state.settings_row == 0;
            let is_mode_row = match state.variant {
                Variant::B => state.settings_row == 1,
                Variant::A | Variant::C => state.settings_row == 0,
            };
            if is_software_row {
                open_update(state);
            } else if is_mode_row {
                state.updates_mode = state.updates_mode.cycle();
                state.flash(format!(
                    "Set updates.mode = {} (POST /v1/settings)",
                    state.updates_mode.key_value()
                ));
            }
        }
        KeyCode::Char('c')
            if (state.variant == Variant::B && state.settings_row == 0)
                || (state.variant == Variant::C && state.settings_row == 0) =>
        {
            state.trigger_check();
        }
        KeyCode::Char('u') if state.variant == Variant::C && state.settings_row == 0 => {
            open_update(state);
        }
        _ => {}
    }
    false
}

fn handle_click(state: &mut ProtoState, action: ClickAction) {
    match action {
        ClickAction::VariantPrev => {
            state.variant = state.variant.prev();
            state.variant_a_armed = false;
        }
        ClickAction::VariantNext => {
            state.variant = state.variant.next();
            state.variant_a_armed = false;
        }
        ClickAction::ScenarioNext => {
            state.apply_scenario(state.scenario.next());
        }
        ClickAction::ToggleView => {
            state.view = match state.view {
                MainView::Session => MainView::Landing,
                MainView::Landing => MainView::Session,
            };
        }
        ClickAction::ToggleOutlook => {
            state.outlook = match state.outlook {
                ProtoOutlook::Local => ProtoOutlook::Remote("workstation"),
                ProtoOutlook::Remote(_) => ProtoOutlook::Local,
            };
        }
        ClickAction::CycleWorking => {
            state.working_sessions = (state.working_sessions + 1) % 3;
        }
        ClickAction::CycleOs => {
            state.os_target = state.os_target.next();
        }
        ClickAction::CycleTheme => {
            state.theme_preset = state.theme_preset.next();
        }
        ClickAction::OpenUpdate => open_update(state),
        ClickAction::OpenSettings => {
            state.surface = ActiveSurface::SettingsPanel;
            state.settings_tab = 0;
            state.settings_row = 0;
        }
        ClickAction::DismissNotice => {
            state.notice_dismissed = true;
            state.flash("Dismissed Notice (press r to restore)");
        }
        ClickAction::SettingsTab(idx) => {
            state.settings_tab = idx;
        }
        ClickAction::SettingsRow(idx) => {
            state.settings_row = idx;
            if state.variant == Variant::B && idx == 0 {
                open_update(state);
            } else if (state.variant == Variant::B && idx == 1)
                || (state.variant != Variant::B && idx == 0)
            {
                state.updates_mode = state.updates_mode.cycle();
            }
        }
        ClickAction::OverlayPrimary => trigger_primary_overlay_action(state),
        ClickAction::OverlaySecondary => {
            state.flash(format!("Copied {}", shared::RELEASE_URL));
        }
        ClickAction::OverlayCheck => state.trigger_check(),
        ClickAction::OverlaySnooze => state.snooze(),
        ClickAction::OverlayClose => {
            state.surface = ActiveSurface::None;
        }
        ClickAction::ConfirmAccept => state.trigger_apply_now(),
        ClickAction::ConfirmCancel => {
            if state.variant == Variant::C {
                state.drawer_tab = DrawerTab::Overview;
            }
            state.surface = ActiveSurface::UpdateOverlay;
        }
        ClickAction::DrawerTab(tab) => {
            state.drawer_tab = tab;
        }
    }
}
