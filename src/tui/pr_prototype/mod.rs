//! Entry point and interactive event loop for the throwaway TUI Session PR workflows,
//! status badges, Aside links, and PR watch UX prototype (#1063).
//!
//! Renders **Shaman's actual `Application` (`TuiState` + `render_with_slots`)** — real Sidebar
//! with `Search:`, Standing Rails, real 1-line Session Header, real Markdown/Activity Transcript,
//! real Composer with slash autocomplete & caret, real Prompt Footer, real Aside, and real Landing
//! — with surgical throwaway hooks in `hooks.rs` for the three structural variants:
//! - **A (Header & Overlays — Desktop C parity)**: Real Aside stays 100% untouched; conditional
//!   PR/Watch pill + smart Git action chip sit beside real `Checkout State` in the Session header.
//! - **B (Aside Links + Fallback)**: Adds a keyboard-navigable `Links` section inside the real
//!   Aside beneath `Subagents`, promoting a header fallback pill automatically when Aside hides.
//! - **C (Composer Dock)**: Real Header and real Aside stay 100% pure; a 1-line Git & PR dock +
//!   expandable inline Links/Git drawer sits flush above the real Composer.
//!
//! Run with: `cargo run -- prototype-pr` (optional `--variant A|B|C`, `--density detailed|balanced|compact`).

#![allow(dead_code)]

pub(in crate::tui) mod hooks;
mod host;
mod shared;
pub(in crate::tui) mod state;
mod switcher;

use std::{
    cell::RefCell,
    io::{self, Stdout},
    path::Path,
    rc::Rc,
    time::Duration,
};

use anyhow::Result;
use crossterm::{
    cursor::{Hide, Show},
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, Event as InputEvent, KeyCode,
        KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Position, Rect},
    widgets::{Block, Borders},
};

use crate::tui::{
    commands::SemanticCommandId,
    state::{Application, ApplicationEvent, CommandId},
};

use state::{
    CheckoutDestination, CheckoutPrState, CiCheckRow, CiState, ClickAction, DockDrawer, FocusPane,
    GitActionKind, GitEditField, GitRunState, LandingState, LinkInputState, LinkedIssue, LinkedPr,
    Overlay, PrState, ProtoState, SidebarDensity, Variant, WatchState, WatchUntil, WorktreeRow,
    WorktreeSelectorState,
};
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

pub fn run(initial_variant: Option<char>, initial_density: Option<&str>) -> Result<()> {
    let variant = match initial_variant.map(|c| c.to_ascii_uppercase()) {
        Some('B') => Variant::B,
        Some('C') => Variant::C,
        _ => Variant::A,
    };
    let density = match initial_density.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("balanced") => SidebarDensity::Balanced,
        Some("compact") => SidebarDensity::Compact,
        _ => SidebarDensity::Detailed,
    };

    let (_guard, mut terminal) = TerminalGuard::enter()?;
    let proto_rc = Rc::new(RefCell::new(ProtoState::new(variant, density)));
    let (mut app, workspace) = host::build_host_application(&proto_rc.borrow());
    let configured_theme = *app.theme();
    app.set_pr_proto(Rc::clone(&proto_rc));

    let mut last_effective_cols: u16 = 140;

    loop {
        // Resolve active theme (defaults to user's real configured Shaman theme!).
        let active_theme = proto_rc.borrow().theme_preset.resolve(&configured_theme);
        app.set_theme_direct(active_theme);

        terminal.draw(|frame| {
            proto_rc.borrow_mut().hits.clear();
            let full = frame.area();
            let [outer_app, bar_area] =
                Layout::vertical([Constraint::Min(12), Constraint::Length(SWITCHER_HEIGHT)])
                    .areas(full);

            // Optional narrow-width simulator (F5) drives the REAL `side_column::lay_out`!
            let app_area = if let Some(max_w) = proto_rc.borrow().width_sim.max_cols()
                && outer_app.width > max_w + 2
            {
                let x = outer_app.x + (outer_app.width.saturating_sub(max_w)) / 2;
                let frame_rect = Rect::new(
                    x.saturating_sub(1),
                    outer_app.y,
                    max_w.saturating_add(2).min(outer_app.width),
                    outer_app.height,
                );
                let frame_box = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT)
                    .border_style(active_theme.border.subdued);
                let inner = frame_box.inner(frame_rect);
                frame.render_widget(frame_box, frame_rect);
                inner
            } else {
                outer_app
            };
            last_effective_cols = app_area.width;

            // 1. Render the 100% REAL Shaman TUI Application!
            app.render_in_area(frame, app_area);
            if proto_rc.borrow().overlay.is_none()
                && proto_rc.borrow().dock_drawer == DockDrawer::Collapsed
            {
                app.render_caret(frame);
            }

            // 2. Render any active prototype modal overlay on top of the real Shaman frame.
            if proto_rc.borrow().overlay.is_some() {
                shared::render_overlay(frame, &mut proto_rc.borrow_mut(), app_area, &active_theme);
            }

            // 3. Render the high-contrast prototype switcher bar at the bottom.
            {
                let mut proto = proto_rc.borrow_mut();
                proto.focus = if app.sidebar_has_focus() {
                    FocusPane::Sidebar
                } else if app.aside_has_focus() {
                    FocusPane::Aside
                } else if proto.dock_drawer != DockDrawer::Collapsed
                    && proto.focus == FocusPane::Dock
                {
                    FocusPane::Dock
                } else {
                    FocusPane::Composer
                };
                switcher::render(frame, &mut proto, bar_area);
            }
        })?;

        if event::poll(Duration::from_millis(120))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if handle_key(&mut app, &proto_rc, &workspace, key, last_effective_cols) {
                        break;
                    }
                }
                Event::Mouse(mouse) => {
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                        let pos = Position::new(mouse.column, mouse.row);
                        if !handle_proto_click(&mut app, &proto_rc, &workspace, pos) {
                            let _ = app.handle_terminal_event(InputEvent::Mouse(mouse));
                        }
                    } else {
                        let _ = app.handle_terminal_event(InputEvent::Mouse(mouse));
                    }
                }
                _ => {}
            }
        } else {
            let _ = app.handle_event(ApplicationEvent::SpinnerTick);
            let prev_state = proto_rc.borrow().git_state.run_state;
            proto_rc.borrow_mut().tick_advance();
            let now_state = proto_rc.borrow().git_state.run_state;
            if prev_state != now_state && now_state == GitRunState::Succeeded {
                host::sync_host_application(&mut app, &proto_rc.borrow(), &workspace);
            }
        }
    }

    Ok(())
}

fn handle_proto_click(
    app: &mut Application,
    proto_rc: &Rc<RefCell<ProtoState>>,
    workspace: &Path,
    pos: Position,
) -> bool {
    let matched = proto_rc
        .borrow()
        .hits
        .iter()
        .rev()
        .find(|h| h.area.contains(pos))
        .map(|h| h.action.clone());
    let Some(action) = matched else {
        return false;
    };

    let mut need_sync = false;
    match action {
        ClickAction::VariantPrev => {
            let mut p = proto_rc.borrow_mut();
            p.variant = p.variant.prev();
            p.dock_drawer = DockDrawer::Collapsed;
            let lbl = p.variant.label();
            p.set_toast(format!("Variant: {lbl}"));
        }
        ClickAction::VariantNext => {
            let mut p = proto_rc.borrow_mut();
            p.variant = p.variant.next();
            p.dock_drawer = DockDrawer::Collapsed;
            let lbl = p.variant.label();
            p.set_toast(format!("Variant: {lbl}"));
        }
        ClickAction::DensityNext => {
            let mut p = proto_rc.borrow_mut();
            p.density = p.density.next();
            let lbl = p.density.label();
            p.set_toast(format!("Sidebar density: {lbl}"));
        }
        ClickAction::ScenarioNext => {
            let mut p = proto_rc.borrow_mut();
            let next = p.scenario.next();
            p.apply_scenario(next);
            p.set_toast(format!("Scenario: {}", next.label()));
            need_sync = true;
        }
        ClickAction::WidthNext => {
            let mut p = proto_rc.borrow_mut();
            p.width_sim = p.width_sim.next();
            let lbl = p.width_sim.label();
            p.set_toast(format!("Width simulator: {lbl}"));
        }
        ClickAction::ThemeNext => {
            let mut p = proto_rc.borrow_mut();
            p.theme_preset = p.theme_preset.next();
            let lbl = p.theme_preset.label();
            p.set_toast(format!("Theme: {lbl}"));
        }
        ClickAction::ToggleHelp => {
            let mut p = proto_rc.borrow_mut();
            if matches!(p.overlay, Some(Overlay::Help)) {
                p.overlay = None;
            } else {
                p.overlay = Some(Overlay::Help);
            }
        }
        ClickAction::OpenLinks => open_links_surface(app, proto_rc),
        ClickAction::OpenGitActions => {
            proto_rc.borrow_mut().open_git_actions(None);
        }
        ClickAction::OpenWorktreeSelector => {
            let mut p = proto_rc.borrow_mut();
            let branch = p.active_session().branch.clone();
            p.overlay = Some(Overlay::WorktreeSelector(WorktreeSelectorState::new(&branch)));
        }
        ClickAction::OpenCheckoutPr => {
            let mut p = proto_rc.borrow_mut();
            let dirty = p.dirty_count() > 0;
            p.overlay = Some(Overlay::CheckoutPr(CheckoutPrState::new("159", dirty)));
        }
        ClickAction::OpenLinkInput => {
            proto_rc.borrow_mut().overlay = Some(Overlay::LinkInput(LinkInputState {
                input: String::new(),
                kind_is_pr: true,
            }));
        }
        ClickAction::ToggleWatch(idx) => {
            proto_rc.borrow_mut().toggle_watch(idx);
            need_sync = true;
        }
        ClickAction::ToggleWatchUntil(idx) => {
            proto_rc.borrow_mut().toggle_watch_until(idx);
            need_sync = true;
        }
        ClickAction::ToggleChecks(idx) => {
            if let Some(pr) = proto_rc.borrow_mut().linked_prs.get_mut(idx) {
                pr.checks_expanded = !pr.checks_expanded;
            }
        }
        ClickAction::UnlinkPr(idx) => {
            let mut p = proto_rc.borrow_mut();
            if idx < p.linked_prs.len() {
                let removed = p.linked_prs.remove(idx);
                p.sync_active_session_badge();
                p.set_toast(format!("Unlinked PR #{}", removed.number));
                need_sync = true;
            }
        }
        ClickAction::UnlinkIssue(idx) => {
            let mut p = proto_rc.borrow_mut();
            if idx < p.linked_issues.len() {
                let removed = p.linked_issues.remove(idx);
                p.set_toast(format!("Unlinked issue {}", removed.key));
            }
        }
        ClickAction::SelectGitTab(act) => {
            let mut p = proto_rc.borrow_mut();
            if p.git_state.run_state == GitRunState::Configure {
                p.git_state.action = act;
            }
        }
        ClickAction::ToggleFileSelection(i) => {
            if let Some(f) = proto_rc.borrow_mut().changed_files.get_mut(i) {
                f.selected = !f.selected;
            }
        }
        ClickAction::RunGitAction => {
            let mut p = proto_rc.borrow_mut();
            if p.is_commit_blocked_by_sibling().is_none() {
                p.git_state.start_run(None);
            }
        }
        ClickAction::CancelGitAction => proto_rc.borrow_mut().cancel_git_action(),
        ClickAction::RetryGitAction => {
            let mut p = proto_rc.borrow_mut();
            if let GitRunState::Failed { failed_phase } = p.git_state.run_state {
                p.git_state.start_run(Some(failed_phase));
            }
        }
        ClickAction::ToggleDockLinks => {
            let mut p = proto_rc.borrow_mut();
            if p.dock_drawer == DockDrawer::Links {
                p.dock_drawer = DockDrawer::Collapsed;
                p.focus = FocusPane::Composer;
            } else {
                p.dock_drawer = DockDrawer::Links;
                p.focus = FocusPane::Dock;
            }
        }
        ClickAction::ToggleDockGit => {
            let mut p = proto_rc.borrow_mut();
            if p.dock_drawer == DockDrawer::GitActions {
                p.dock_drawer = DockDrawer::Collapsed;
                p.focus = FocusPane::Composer;
            } else {
                p.open_git_actions(None);
            }
        }
        ClickAction::FocusAsideRow(idx) => {
            proto_rc.borrow_mut().aside_cursor = idx;
            if !app.aside_has_focus() {
                let _ = app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                    SemanticCommandId::AsideToggle,
                )));
            }
        }
        ClickAction::DetachLandingPr => {
            let mut p = proto_rc.borrow_mut();
            if let Some(ref mut l) = p.landing {
                l.pending_pr_number = None;
                p.set_toast("Detached pending pull request link");
            }
        }
        _ => {}
    }

    if need_sync {
        host::sync_host_application(app, &proto_rc.borrow(), workspace);
    }
    true
}

fn open_links_surface(app: &mut Application, proto_rc: &Rc<RefCell<ProtoState>>) {
    let aside_on_screen = app.aside_is_on_screen();
    let variant = proto_rc.borrow().variant;
    match variant {
        Variant::A => {
            proto_rc.borrow_mut().overlay = Some(Overlay::Links);
        }
        Variant::B => {
            if aside_on_screen {
                if !app.aside_has_focus() {
                    let _ = app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                        SemanticCommandId::AsideToggle,
                    )));
                }
                proto_rc.borrow_mut().set_toast(
                    "Aside Links focused (j/k · w: watch · u: until · e: checks · a: link · x: unlink)",
                );
            } else {
                proto_rc.borrow_mut().overlay = Some(Overlay::Links);
            }
        }
        Variant::C => {
            let mut p = proto_rc.borrow_mut();
            if p.dock_drawer == DockDrawer::Links {
                p.dock_drawer = DockDrawer::Collapsed;
                p.focus = FocusPane::Composer;
            } else {
                p.dock_drawer = DockDrawer::Links;
                p.focus = FocusPane::Dock;
            }
        }
    }
}

fn handle_key(
    app: &mut Application,
    proto_rc: &Rc<RefCell<ProtoState>>,
    workspace: &Path,
    key: KeyEvent,
    _effective_cols: u16,
) -> bool {
    // Global quit (or cancel running git hook first)
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        let running = proto_rc.borrow().git_state.run_state == GitRunState::Running
            && (matches!(proto_rc.borrow().overlay, Some(Overlay::GitActions))
                || proto_rc.borrow().dock_drawer == DockDrawer::GitActions);
        if running {
            proto_rc.borrow_mut().cancel_git_action();
            return false;
        }
        return true;
    }

    // Prototype switcher hotkeys (never collide with real Shaman bindings!)
    match key.code {
        KeyCode::F(2) => {
            let mut p = proto_rc.borrow_mut();
            p.variant = p.variant.prev();
            p.dock_drawer = DockDrawer::Collapsed;
            let lbl = p.variant.label();
            p.set_toast(format!("Variant: {lbl}"));
            return false;
        }
        KeyCode::F(3) => {
            let mut p = proto_rc.borrow_mut();
            p.variant = p.variant.next();
            p.dock_drawer = DockDrawer::Collapsed;
            let lbl = p.variant.label();
            p.set_toast(format!("Variant: {lbl}"));
            return false;
        }
        KeyCode::Left if key.modifiers.contains(KeyModifiers::ALT) => {
            let mut p = proto_rc.borrow_mut();
            p.variant = p.variant.prev();
            p.dock_drawer = DockDrawer::Collapsed;
            let lbl = p.variant.label();
            p.set_toast(format!("Variant: {lbl}"));
            return false;
        }
        KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
            let mut p = proto_rc.borrow_mut();
            p.variant = p.variant.next();
            p.dock_drawer = DockDrawer::Collapsed;
            let lbl = p.variant.label();
            p.set_toast(format!("Variant: {lbl}"));
            return false;
        }
        KeyCode::F(4) => {
            let mut p = proto_rc.borrow_mut();
            p.density = p.density.next();
            let lbl = p.density.label();
            p.set_toast(format!("Sidebar row density: {lbl}"));
            return false;
        }
        KeyCode::F(5) => {
            let mut p = proto_rc.borrow_mut();
            p.width_sim = p.width_sim.next();
            let lbl = p.width_sim.label();
            p.set_toast(format!("Width simulator: {lbl}"));
            return false;
        }
        KeyCode::F(6) => {
            let next = {
                let mut p = proto_rc.borrow_mut();
                let next = p.scenario.next();
                p.apply_scenario(next);
                p.set_toast(format!("Scenario: {}", next.label()));
                next
            };
            let _ = next;
            host::sync_host_application(app, &proto_rc.borrow(), workspace);
            return false;
        }
        KeyCode::F(7) => {
            let mut p = proto_rc.borrow_mut();
            p.theme_preset = p.theme_preset.next();
            let lbl = p.theme_preset.label();
            p.set_toast(format!("Theme: {lbl}"));
            return false;
        }
        _ => {}
    }

    // Intercept our 3 new prototype leader chords (`Ctrl+X C`, `Ctrl+X K`, `Ctrl+X W`) while
    // forwarding every other `Ctrl+X <key>` (like `Ctrl+X A`, `Ctrl+X T`, `Ctrl+X ,`, `Ctrl+X F`)
    // straight into the REAL Shaman `Application`!
    if proto_rc.borrow().leader_pending {
        proto_rc.borrow_mut().leader_pending = false;
        if let KeyCode::Char(c) = key.code {
            match c.to_ascii_lowercase() {
                'c' => {
                    proto_rc.borrow_mut().open_git_actions(None);
                    return false;
                }
                'k' => {
                    open_links_surface(app, proto_rc);
                    return false;
                }
                'w' => {
                    let mut p = proto_rc.borrow_mut();
                    let branch = p.active_session().branch.clone();
                    p.overlay =
                        Some(Overlay::WorktreeSelector(WorktreeSelectorState::new(&branch)));
                    return false;
                }
                _ => {
                    // Replay `Ctrl+X` then this key into the real `Application`!
                    let _ = app.handle_terminal_event(InputEvent::Key(KeyEvent::new(
                        KeyCode::Char('x'),
                        KeyModifiers::CONTROL,
                    )));
                    let _ = app.handle_terminal_event(InputEvent::Key(key));
                    return false;
                }
            }
        }
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('x') {
        proto_rc.borrow_mut().leader_pending = true;
        return false;
    }

    // 1. Active prototype modal overlay captures input first
    if proto_rc.borrow().overlay.is_some() {
        let need_sync = handle_overlay_key(app, proto_rc, key);
        if need_sync {
            host::sync_host_application(app, &proto_rc.borrow(), workspace);
        }
        return false;
    }

    // 2. Variant C inline Dock Drawer when focused
    let in_dock = proto_rc.borrow().variant == Variant::C
        && proto_rc.borrow().dock_drawer != DockDrawer::Collapsed
        && proto_rc.borrow().focus == FocusPane::Dock;
    if in_dock {
        let need_sync = handle_dock_key(proto_rc, key);
        if need_sync {
            host::sync_host_application(app, &proto_rc.borrow(), workspace);
        }
        return false;
    }

    // 3. Variant B inline Aside Links hotkeys when the REAL Aside holds focus!
    if proto_rc.borrow().variant == Variant::B && app.aside_has_focus() {
        if let Some(need_sync) = handle_variant_b_aside_key(proto_rc, key) {
            if need_sync {
                host::sync_host_application(app, &proto_rc.borrow(), workspace);
            }
            return false;
        }
    }

    // 4. Clean Landing handoff after PR checkout (`Ctrl+D` detaches pending PR pill; `Enter` starts session)
    if app.is_on_landing() && proto_rc.borrow().landing.is_some() {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('d') {
            let mut p = proto_rc.borrow_mut();
            if let Some(ref mut l) = p.landing {
                l.pending_pr_number = None;
                p.set_toast("Detached pending pull request link");
            }
            return false;
        }
        if key.code == KeyCode::Enter {
            app.clear_active_composer();
            finish_landing_into_session(app, proto_rc, workspace);
            return false;
        }
        if key.code == KeyCode::Esc && app.active_composer_text().is_empty() {
            proto_rc.borrow_mut().landing = None;
            host::sync_host_application(app, &proto_rc.borrow(), workspace);
            return false;
        }
    }

    // 5. `?` opens prototype Help when composer is empty and neither Sidebar nor Aside is focused
    if key.code == KeyCode::Char('?')
        && !app.sidebar_has_focus()
        && !app.aside_has_focus()
        && app.active_composer_text().is_empty()
    {
        proto_rc.borrow_mut().overlay = Some(Overlay::Help);
        return false;
    }

    // 6. Intercept our prototype slash commands when Enter is pressed in the REAL Composer!
    if key.code == KeyCode::Enter && !app.sidebar_has_focus() && !app.aside_has_focus() {
        let draft = app.active_composer_text();
        let trimmed = draft.trim();
        if is_proto_slash_command(trimmed) {
            app.clear_active_composer();
            if execute_proto_slash_command(app, proto_rc, trimmed) {
                host::sync_host_application(app, &proto_rc.borrow(), workspace);
            }
            return false;
        }
    }

    // 7. `Esc` in an empty Composer while holding `Monitoring` stops PR watches (per #1050)!
    if key.code == KeyCode::Esc
        && !app.sidebar_has_focus()
        && !app.aside_has_focus()
        && app.active_composer_text().is_empty()
        && proto_rc.borrow().is_holding_monitoring()
    {
        {
            let mut p = proto_rc.borrow_mut();
            for pr in &mut p.linked_prs {
                pr.watch.active = false;
                pr.watch.holding = false;
            }
            p.sync_active_session_badge();
            p.set_toast("Stopped active PR watches (Monitoring interrupted)");
        }
        host::sync_host_application(app, &proto_rc.borrow(), workspace);
        return false;
    }

    // 8. Pass EVERYTHING else straight to the REAL Shaman `Application`!
    let _ = app.handle_terminal_event(InputEvent::Key(key));
    false
}

fn is_proto_slash_command(trimmed: &str) -> bool {
    let head = trimmed.split_whitespace().next().unwrap_or("");
    matches!(
        head,
        "/commit"
            | "/push"
            | "/pr"
            | "/commit-push"
            | "/commit-push-pr"
            | "/links"
            | "/watch"
            | "/unwatch"
            | "/checkout-pr"
    )
}

fn execute_proto_slash_command(
    app: &mut Application,
    proto_rc: &Rc<RefCell<ProtoState>>,
    cmd: &str,
) -> bool {
    let mut parts = cmd.split_whitespace();
    let head = parts.next().unwrap_or("");
    let arg = parts.next();
    match head {
        "/commit" => {
            proto_rc.borrow_mut().open_git_actions(Some(GitActionKind::Commit));
            false
        }
        "/push" => {
            proto_rc.borrow_mut().open_git_actions(Some(GitActionKind::Push));
            false
        }
        "/pr" => {
            proto_rc.borrow_mut().open_git_actions(Some(GitActionKind::CreatePr));
            false
        }
        "/commit-push" => {
            proto_rc.borrow_mut().open_git_actions(Some(GitActionKind::CommitPush));
            false
        }
        "/commit-push-pr" => {
            proto_rc.borrow_mut().open_git_actions(Some(GitActionKind::CommitPushPr));
            false
        }
        "/links" => {
            open_links_surface(app, proto_rc);
            false
        }
        "/watch" => {
            let mut p = proto_rc.borrow_mut();
            if let Some(pr) = p.linked_prs.first_mut() {
                if arg == Some("merged") {
                    pr.watch.until = WatchUntil::Merged;
                } else if arg == Some("checks") {
                    pr.watch.until = WatchUntil::Checks;
                }
                pr.watch.active = true;
                pr.watch.holding = pr.watch.until == WatchUntil::Checks || pr.ci == CiState::Running;
                let msg = format!("Watching PR #{} until {}", pr.number, pr.watch.until.label());
                p.sync_active_session_badge();
                p.set_toast(msg);
                true
            } else {
                p.set_toast("No pull request linked to this session yet");
                false
            }
        }
        "/unwatch" => {
            let mut p = proto_rc.borrow_mut();
            for pr in &mut p.linked_prs {
                pr.watch.active = false;
                pr.watch.holding = false;
            }
            p.sync_active_session_badge();
            p.set_toast("Stopped PR watches on this session");
            true
        }
        "/checkout-pr" => {
            let mut p = proto_rc.borrow_mut();
            let dirty = p.dirty_count() > 0;
            p.overlay = Some(Overlay::CheckoutPr(CheckoutPrState::new(
                arg.unwrap_or("159"),
                dirty,
            )));
            false
        }
        _ => false,
    }
}

fn handle_variant_b_aside_key(
    proto_rc: &Rc<RefCell<ProtoState>>,
    key: KeyEvent,
) -> Option<bool> {
    let mut p = proto_rc.borrow_mut();
    let pr_len = p.linked_prs.len();
    let total = pr_len + p.linked_issues.len();

    match key.code {
        KeyCode::Char('j') | KeyCode::Down if total > 0 => {
            p.aside_cursor = (p.aside_cursor + 1) % total;
            Some(false)
        }
        KeyCode::Char('k') | KeyCode::Up if total > 0 => {
            p.aside_cursor = (p.aside_cursor + total - 1) % total;
            Some(false)
        }
        KeyCode::Char('w') => {
            let idx = if p.aside_cursor < pr_len { p.aside_cursor } else { 0 };
            p.toggle_watch(idx);
            Some(true)
        }
        KeyCode::Char('u') => {
            let idx = if p.aside_cursor < pr_len { p.aside_cursor } else { 0 };
            p.toggle_watch_until(idx);
            Some(true)
        }
        KeyCode::Char('e') => {
            if p.aside_cursor < pr_len {
                let idx = p.aside_cursor;
                p.linked_prs[idx].checks_expanded = !p.linked_prs[idx].checks_expanded;
            }
            Some(false)
        }
        KeyCode::Char('a') => {
            p.overlay = Some(Overlay::LinkInput(LinkInputState {
                input: String::new(),
                kind_is_pr: true,
            }));
            Some(false)
        }
        KeyCode::Char('x') => {
            if p.aside_cursor < pr_len {
                let idx = p.aside_cursor;
                let removed = p.linked_prs.remove(idx);
                p.sync_active_session_badge();
                p.set_toast(format!("Unlinked PR #{}", removed.number));
                Some(true)
            } else {
                let idx = p.aside_cursor.saturating_sub(pr_len);
                if idx < p.linked_issues.len() {
                    let removed = p.linked_issues.remove(idx);
                    p.set_toast(format!("Unlinked issue {}", removed.key));
                }
                Some(false)
            }
        }
        KeyCode::Char('o') => {
            if p.aside_cursor < pr_len {
                let n = p.linked_prs[p.aside_cursor].number;
                p.set_toast(format!("Opened PR #{n} on GitHub"));
            } else if let Some(iss) = p.linked_issues.get(p.aside_cursor.saturating_sub(pr_len)) {
                let k = iss.key.clone();
                p.set_toast(format!("Opened {k} in Issues browser"));
            }
            Some(false)
        }
        KeyCode::Char('c') => {
            p.open_git_actions(None);
            Some(false)
        }
        _ => None,
    }
}

fn handle_dock_key(proto_rc: &Rc<RefCell<ProtoState>>, key: KeyEvent) -> bool {
    let drawer = proto_rc.borrow().dock_drawer;
    match drawer {
        DockDrawer::Links => {
            if key.code == KeyCode::Esc {
                let mut p = proto_rc.borrow_mut();
                p.dock_drawer = DockDrawer::Collapsed;
                p.focus = FocusPane::Composer;
                false
            } else {
                handle_links_keys(&mut proto_rc.borrow_mut(), key)
            }
        }
        DockDrawer::GitActions => {
            if key.code == KeyCode::Char('z')
                && proto_rc.borrow().git_state.editing == GitEditField::None
            {
                let mut p = proto_rc.borrow_mut();
                p.dock_drawer = DockDrawer::Collapsed;
                p.overlay = Some(Overlay::GitActions);
                return false;
            }
            if key.code == KeyCode::Esc
                && proto_rc.borrow().git_state.editing == GitEditField::None
                && proto_rc.borrow().git_state.run_state != GitRunState::Running
            {
                let mut p = proto_rc.borrow_mut();
                p.dock_drawer = DockDrawer::Collapsed;
                p.focus = FocusPane::Composer;
                false
            } else {
                handle_git_actions_keys(&mut proto_rc.borrow_mut(), key, true)
            }
        }
        DockDrawer::Collapsed => false,
    }
}

fn handle_overlay_key(
    app: &mut Application,
    proto_rc: &Rc<RefCell<ProtoState>>,
    key: KeyEvent,
) -> bool {
    let overlay = proto_rc.borrow().overlay.clone();
    let Some(overlay) = overlay else {
        return false;
    };
    match overlay {
        Overlay::Help => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Enter) {
                proto_rc.borrow_mut().overlay = None;
            }
            false
        }
        Overlay::Links => {
            if key.code == KeyCode::Esc {
                proto_rc.borrow_mut().overlay = None;
                false
            } else {
                handle_links_keys(&mut proto_rc.borrow_mut(), key)
            }
        }
        Overlay::GitActions => handle_git_actions_keys(&mut proto_rc.borrow_mut(), key, false),
        Overlay::WorktreeSelector(mut ws) => {
            match key.code {
                KeyCode::Esc => {
                    proto_rc.borrow_mut().overlay = None;
                    return false;
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    ws.selected = (ws.selected + 1) % ws.entries.len();
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    ws.selected = (ws.selected + ws.entries.len() - 1) % ws.entries.len();
                }
                KeyCode::Enter => match &ws.entries[ws.selected] {
                    WorktreeRow::CheckoutPr => {
                        let mut p = proto_rc.borrow_mut();
                        let dirty = p.dirty_count() > 0;
                        p.overlay = Some(Overlay::CheckoutPr(CheckoutPrState::new("159", dirty)));
                        return false;
                    }
                    WorktreeRow::NewWorktree => {
                        let mut p = proto_rc.borrow_mut();
                        p.overlay = None;
                        p.set_toast("Created new managed worktree from main");
                        return false;
                    }
                    WorktreeRow::Current { branch, .. } | WorktreeRow::Managed { branch, .. } => {
                        let b = branch.clone();
                        let mut p = proto_rc.borrow_mut();
                        p.active_session_mut().branch = b.clone();
                        p.overlay = None;
                        p.set_toast(format!("Switched worktree -> {b}"));
                        return true;
                    }
                },
                _ => {}
            }
            proto_rc.borrow_mut().overlay = Some(Overlay::WorktreeSelector(ws));
            false
        }
        Overlay::CheckoutPr(mut cp) => {
            match key.code {
                KeyCode::Esc => {
                    proto_rc.borrow_mut().overlay = None;
                    return false;
                }
                KeyCode::Tab => cp.cycle_destination(),
                KeyCode::Backspace => {
                    cp.input.pop();
                    cp.resolve_input();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    cp.input.push(c);
                    cp.resolve_input();
                }
                KeyCode::Enter => {
                    if let Some(cand) = cp.resolved.clone() {
                        let wt_path = match cp.destination {
                            CheckoutDestination::ReuseManagedWorktree => cand
                                .existing_worktree
                                .unwrap_or_else(|| {
                                    format!("~/.shaman/worktrees/shaman/pr-{}", cand.number)
                                }),
                            CheckoutDestination::NewManagedWorktree => {
                                format!("~/.shaman/worktrees/shaman/pr-{}", cand.number)
                            }
                            CheckoutDestination::LocalCheckout => "~/Projects/shaman".to_owned(),
                        };
                        let fork_note = if cand.is_fork {
                            Some(if cand.maintainer_can_modify {
                                format!(
                                    "⑂ Fork PR ({}) · push enabled via URL pushRemote",
                                    cand.fork_owner.unwrap_or_default()
                                )
                            } else {
                                format!(
                                    "⑂ Fork PR ({}) · read-only fetch (refs/pull/{}/head)",
                                    cand.fork_owner.unwrap_or_default(),
                                    cand.number
                                )
                            })
                        } else {
                            None
                        };
                        {
                            let mut p = proto_rc.borrow_mut();
                            p.landing = Some(LandingState {
                                workspace: "shaman".to_owned(),
                                worktree_path: wt_path,
                                branch: cand.head,
                                pending_pr_number: Some(cand.number),
                                pending_pr_title: cand.title.clone(),
                                fork_note,
                                prompt: String::new(),
                            });
                            p.overlay = None;
                            p.set_toast(format!(
                                "PR #{} checked out -> real Shaman Landing (Enter starts session, Ctrl+D detaches)",
                                cand.number
                            ));
                        }
                        // Switch the REAL Shaman Application onto its genuine Landing screen!
                        let _ = app.handle_event(ApplicationEvent::Command(
                            CommandId::InvokeSemantic(SemanticCommandId::SessionNew),
                        ));
                        return false;
                    }
                }
                _ => {}
            }
            proto_rc.borrow_mut().overlay = Some(Overlay::CheckoutPr(cp));
            false
        }
        Overlay::LinkInput(mut li) => {
            match key.code {
                KeyCode::Esc => {
                    proto_rc.borrow_mut().overlay = None;
                    return false;
                }
                KeyCode::Tab => li.kind_is_pr = !li.kind_is_pr,
                KeyCode::Backspace => {
                    li.input.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    li.input.push(c);
                }
                KeyCode::Enter => {
                    let digits: String = li.input.chars().filter(|c| c.is_ascii_digit()).collect();
                    let num: u32 = digits
                        .parse()
                        .unwrap_or(if li.kind_is_pr { 159 } else { 1049 });
                    let mut p = proto_rc.borrow_mut();
                    if li.kind_is_pr {
                        p.linked_prs.push(LinkedPr {
                            number: num,
                            title: format!("Pull request #{num} linked manually"),
                            repo: "jake-tucker/shaman".to_owned(),
                            head: format!("feat/pr-{num}"),
                            base: "main".to_owned(),
                            state: PrState::Open,
                            ci: CiState::Passing,
                            review_summary: "Approved".to_owned(),
                            mergeable_summary: "Mergeable".to_owned(),
                            checks: vec![CiCheckRow {
                                name: "cargo nextest".to_owned(),
                                state: CiState::Passing,
                                detail: "1m 52s".to_owned(),
                            }],
                            checks_expanded: false,
                            watch: WatchState {
                                active: false,
                                until: WatchUntil::Checks,
                                holding: false,
                                age_label: "0m".to_owned(),
                                last_checked: "just now".to_owned(),
                            },
                            source: "manual",
                        });
                        p.sync_active_session_badge();
                        p.set_toast(format!("Linked PR #{num}"));
                        p.overlay = None;
                        return true;
                    } else {
                        p.linked_issues.push(LinkedIssue {
                            key: format!("#{num}"),
                            title: format!("Linked issue #{num}"),
                            state: "Open".to_owned(),
                            repo: "jake-tucker/shaman".to_owned(),
                            source: "manual",
                        });
                        p.set_toast(format!("Linked issue #{num}"));
                        p.overlay = None;
                        return false;
                    }
                }
                _ => {}
            }
            proto_rc.borrow_mut().overlay = Some(Overlay::LinkInput(li));
            false
        }
    }
}

fn handle_links_keys(state: &mut ProtoState, key: KeyEvent) -> bool {
    let total = state.linked_prs.len() + state.linked_issues.len();
    let pr_len = state.linked_prs.len();
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            if total > 0 {
                state.links_cursor = (state.links_cursor + 1) % total;
            }
            false
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if total > 0 {
                state.links_cursor = (state.links_cursor + total - 1) % total;
            }
            false
        }
        KeyCode::Char('w') => {
            if state.links_cursor < pr_len {
                state.toggle_watch(state.links_cursor);
                true
            } else if pr_len > 0 {
                state.toggle_watch(0);
                true
            } else {
                false
            }
        }
        KeyCode::Char('u') => {
            if state.links_cursor < pr_len {
                state.toggle_watch_until(state.links_cursor);
                true
            } else if pr_len > 0 {
                state.toggle_watch_until(0);
                true
            } else {
                false
            }
        }
        KeyCode::Char('e') => {
            if state.links_cursor < pr_len {
                state.linked_prs[state.links_cursor].checks_expanded =
                    !state.linked_prs[state.links_cursor].checks_expanded;
            }
            false
        }
        KeyCode::Char('a') => {
            state.overlay = Some(Overlay::LinkInput(LinkInputState {
                input: String::new(),
                kind_is_pr: true,
            }));
            false
        }
        KeyCode::Char('o') => {
            if state.links_cursor < pr_len {
                let n = state.linked_prs[state.links_cursor].number;
                state.set_toast(format!("Opened PR #{n} in browser"));
            } else if let Some(iss) = state
                .linked_issues
                .get(state.links_cursor.saturating_sub(pr_len))
            {
                state.set_toast(format!("Opened {} in Issues browser", iss.key));
            }
            false
        }
        KeyCode::Char('x') => {
            if state.links_cursor < pr_len {
                let removed = state.linked_prs.remove(state.links_cursor);
                state.sync_active_session_badge();
                state.links_cursor = state
                    .links_cursor
                    .min(state.total_links_count().saturating_sub(1));
                state.set_toast(format!("Unlinked PR #{}", removed.number));
                true
            } else {
                let idx = state.links_cursor.saturating_sub(pr_len);
                if idx < state.linked_issues.len() {
                    let removed = state.linked_issues.remove(idx);
                    state.links_cursor = state
                        .links_cursor
                        .min(state.total_links_count().saturating_sub(1));
                    state.set_toast(format!("Unlinked issue {}", removed.key));
                }
                false
            }
        }
        _ => false,
    }
}

fn handle_git_actions_keys(state: &mut ProtoState, key: KeyEvent, in_dock: bool) -> bool {
    if state.git_state.editing != GitEditField::None {
        match key.code {
            KeyCode::Esc | KeyCode::Enter => state.git_state.editing = GitEditField::None,
            KeyCode::Backspace => match state.git_state.editing {
                GitEditField::CommitSubject => {
                    state.git_state.commit_subject.pop();
                }
                GitEditField::CommitBody => {
                    state.git_state.commit_body.pop();
                }
                GitEditField::PrTitle => {
                    state.git_state.pr_title.pop();
                }
                GitEditField::PrBody => {
                    state.git_state.pr_body.pop();
                }
                GitEditField::None => {}
            },
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                match state.git_state.editing {
                    GitEditField::CommitSubject => state.git_state.commit_subject.push(c),
                    GitEditField::CommitBody => state.git_state.commit_body.push(c),
                    GitEditField::PrTitle => state.git_state.pr_title.push(c),
                    GitEditField::PrBody => state.git_state.pr_body.push(c),
                    GitEditField::None => {}
                }
            }
            _ => {}
        }
        return false;
    }

    match state.git_state.run_state {
        GitRunState::Running => {
            match key.code {
                KeyCode::Esc => state.cancel_git_action(),
                KeyCode::Char('j') | KeyCode::Down => {
                    let max = state.git_state.hook_output.len().saturating_sub(1);
                    state.git_state.hook_scroll = (state.git_state.hook_scroll + 1).min(max);
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    state.git_state.hook_scroll = state.git_state.hook_scroll.saturating_sub(1);
                }
                _ => {}
            }
            false
        }
        GitRunState::Failed { failed_phase } => {
            match key.code {
                KeyCode::Char('r') | KeyCode::Enter => state.git_state.start_run(Some(failed_phase)),
                KeyCode::Esc => {
                    if in_dock {
                        state.dock_drawer = DockDrawer::Collapsed;
                        state.focus = FocusPane::Composer;
                    } else {
                        state.overlay = None;
                    }
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    let max = state.git_state.hook_output.len().saturating_sub(1);
                    state.git_state.hook_scroll = (state.git_state.hook_scroll + 1).min(max);
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    state.git_state.hook_scroll = state.git_state.hook_scroll.saturating_sub(1);
                }
                _ => {}
            }
            false
        }
        GitRunState::Succeeded | GitRunState::Cancelled => {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    state.git_state.run_state = GitRunState::Configure;
                    state.git_state.phases.clear();
                    if in_dock {
                        state.dock_drawer = DockDrawer::Collapsed;
                        state.focus = FocusPane::Composer;
                    } else {
                        state.overlay = None;
                    }
                    return true;
                }
                KeyCode::Char('r') => state.git_state.start_run(None),
                _ => {}
            }
            false
        }
        GitRunState::Configure => {
            match key.code {
                KeyCode::Esc => {
                    if in_dock {
                        state.dock_drawer = DockDrawer::Collapsed;
                        state.focus = FocusPane::Composer;
                    } else {
                        state.overlay = None;
                    }
                }
                KeyCode::Char('1') => state.git_state.action = GitActionKind::Commit,
                KeyCode::Char('2') => state.git_state.action = GitActionKind::Push,
                KeyCode::Char('3') => state.git_state.action = GitActionKind::CreatePr,
                KeyCode::Char('4') => state.git_state.action = GitActionKind::CommitPush,
                KeyCode::Char('5') => state.git_state.action = GitActionKind::CommitPushPr,
                KeyCode::Right | KeyCode::Tab => {
                    state.git_state.action = state.git_state.action.next();
                }
                KeyCode::Left => state.git_state.action = state.git_state.action.prev(),
                KeyCode::Char('b') => {
                    state.git_state.feature_branch = !state.git_state.feature_branch;
                }
                KeyCode::Char('d') => state.git_state.draft_pr = !state.git_state.draft_pr,
                KeyCode::Char('B') => {
                    state.git_state.base_branch_idx =
                        (state.git_state.base_branch_idx + 1) % state.git_state.base_branches.len();
                }
                KeyCode::Char('f') => {
                    state.git_state.select_files_mode = !state.git_state.select_files_mode;
                }
                KeyCode::Char('j') | KeyCode::Down if state.git_state.select_files_mode => {
                    if !state.changed_files.is_empty() {
                        state.git_state.file_cursor =
                            (state.git_state.file_cursor + 1) % state.changed_files.len();
                    }
                }
                KeyCode::Char('k') | KeyCode::Up if state.git_state.select_files_mode => {
                    if !state.changed_files.is_empty() {
                        state.git_state.file_cursor = (state.git_state.file_cursor
                            + state.changed_files.len()
                            - 1)
                            % state.changed_files.len();
                    }
                }
                KeyCode::Char(' ') if state.git_state.select_files_mode => {
                    if let Some(f) = state.changed_files.get_mut(state.git_state.file_cursor) {
                        f.selected = !f.selected;
                    }
                }
                KeyCode::Char('e') => {
                    if state.git_state.action.includes_commit() {
                        state.git_state.editing = GitEditField::CommitSubject;
                    } else if state.git_state.action.includes_pr() {
                        state.git_state.editing = GitEditField::PrTitle;
                    }
                }
                KeyCode::Char('p') if state.git_state.action.includes_pr() => {
                    state.git_state.editing = GitEditField::PrTitle;
                }
                KeyCode::Char('r') => {
                    state.git_state.regenerate_copy();
                    state.set_toast("Regenerated commit message & PR copy via errand");
                }
                KeyCode::Char('F') => {
                    state.git_state.simulate_push_hook_failure =
                        !state.git_state.simulate_push_hook_failure;
                    state.set_toast(if state.git_state.simulate_push_hook_failure {
                        "Pre-push hook failure simulation: ON"
                    } else {
                        "Pre-push hook failure simulation: OFF"
                    });
                }
                KeyCode::Enter => {
                    if let Some(busy) = state.is_commit_blocked_by_sibling() {
                        let msg = format!(
                            "Refused: \"{busy}\" is working in this worktree — switch to Push or Create PR"
                        );
                        state.set_toast(msg);
                    } else {
                        state.git_state.start_run(None);
                    }
                }
                _ => {}
            }
            false
        }
    }
}

fn finish_landing_into_session(
    app: &mut Application,
    proto_rc: &Rc<RefCell<ProtoState>>,
    workspace: &Path,
) {
    let landing = proto_rc.borrow_mut().landing.take();
    let Some(landing) = landing else {
        return;
    };
    {
        let mut p = proto_rc.borrow_mut();
        p.active_session_mut().branch = landing.branch.clone();
        if let Some(num) = landing.pending_pr_number {
            p.linked_prs.insert(
                0,
                LinkedPr {
                    number: num,
                    title: landing.pending_pr_title.clone(),
                    repo: "jake-tucker/shaman".to_owned(),
                    head: landing.branch,
                    base: "main".to_owned(),
                    state: PrState::Open,
                    ci: CiState::Passing,
                    review_summary: "Checked out from PR".to_owned(),
                    mergeable_summary: "Mergeable".to_owned(),
                    checks: vec![CiCheckRow {
                        name: "cargo nextest".to_owned(),
                        state: CiState::Passing,
                        detail: "2m 08s".to_owned(),
                    }],
                    checks_expanded: false,
                    watch: WatchState {
                        active: false,
                        until: WatchUntil::Checks,
                        holding: false,
                        age_label: "0m".to_owned(),
                        last_checked: "just now".to_owned(),
                    },
                    source: "checkout",
                },
            );
            p.sync_active_session_badge();
            p.set_toast(format!("Started session on PR #{num} (source: checkout)"));
        } else {
            p.set_toast("Started session on checked-out worktree");
        }
    }
    host::sync_host_application(app, &proto_rc.borrow(), workspace);
}
