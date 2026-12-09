//! Entry point and interactive event loop for the throwaway TUI GitHub Issues browser prototype (#1062).
//!
//! Run with: `cargo run -- prototype-issues` (optional `--variant A|B|C`, `--session`).

mod shared;
mod state;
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
    layout::{Constraint, Layout, Rect},
    widgets::{Block, Borders},
};

use state::{
    ALL_ASSIGNEES, ALL_LABELS, BuiltInPreset, CURRENT_USER, ClickAction, FocusPane, HostSurface,
    InvolvementFilter, IssueStateFilter, MockComment, MockIssue, MockLinkedSession, MockReaction,
    MockSavedView, OriginFilter, Overlay, ProtoState, SavedViewEditMode, SortOrder, StateCategory,
    TemplateKind, Variant, VariantCTab, states_for_issue,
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

pub fn run(initial_variant: Option<char>, start_in_session: bool) -> Result<()> {
    let variant = match initial_variant.map(|c| c.to_ascii_uppercase()) {
        Some('B') => Variant::B,
        Some('C') => Variant::C,
        _ => Variant::A,
    };

    let (_guard, mut terminal) = TerminalGuard::enter()?;
    let mut state = ProtoState::new(variant, start_in_session);

    loop {
        let theme = state.theme_preset.resolve();
        terminal.draw(|frame| {
            state.hits.clear();
            let full = frame.area();
            let [outer_app, bar_area] =
                Layout::vertical([Constraint::Min(10), Constraint::Length(SWITCHER_HEIGHT)])
                    .areas(full);

            // Optional narrow-width simulator (F5) so narrow collapse is testable at any window size.
            let app_area = if let Some(max_w) = state.width_sim.max_cols()
                && outer_app.width > max_w + 2
            {
                let x = outer_app.x + (outer_app.width.saturating_sub(max_w)) / 2;
                let sim_rect = Rect::new(x, outer_app.y, max_w, outer_app.height);
                let frame_box = Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT)
                    .border_style(theme.border.subdued);
                let inner = frame_box.inner(Rect::new(
                    x.saturating_sub(1),
                    outer_app.y,
                    max_w.saturating_add(2).min(outer_app.width),
                    outer_app.height,
                ));
                frame.render_widget(
                    frame_box,
                    Rect::new(
                        x.saturating_sub(1),
                        outer_app.y,
                        max_w.saturating_add(2).min(outer_app.width),
                        outer_app.height,
                    ),
                );
                let _ = sim_rect;
                inner
            } else {
                outer_app
            };

            match state.surface {
                HostSurface::Session => {
                    shared::render_host_session(frame, &mut state, app_area, &theme, false);
                }
                HostSurface::Landing => {
                    shared::render_host_landing(frame, &mut state, app_area, &theme);
                }
                HostSurface::Issues => match state.variant {
                    Variant::A => variant_a::render(frame, &mut state, app_area, &theme),
                    Variant::B => variant_b::render(frame, &mut state, app_area, &theme),
                    Variant::C => variant_c::render(frame, &mut state, app_area, &theme),
                },
            }

            if state.overlay.is_some() {
                shared::render_overlay(frame, &state, app_area, &theme);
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
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(action) = state.hit_at(mouse.column, mouse.row) {
                            handle_click(&mut state, action);
                        }
                    }
                    MouseEventKind::ScrollDown => {
                        if state.surface == HostSurface::Issues && state.overlay.is_none() {
                            state.detail_scroll = state.detail_scroll.saturating_add(2);
                        }
                    }
                    MouseEventKind::ScrollUp => {
                        if state.surface == HostSurface::Issues && state.overlay.is_none() {
                            state.detail_scroll = state.detail_scroll.saturating_sub(2);
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        } else {
            state.on_tick();
        }
    }

    Ok(())
}

/// Returns `true` to quit the prototype.
fn handle_key(state: &mut ProtoState, key: KeyEvent) -> bool {
    // Ctrl+C always exits cleanly.
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
        return true;
    }

    // Prototype switcher function keys & Alt+Arrows always work regardless of focus.
    match key.code {
        KeyCode::F(2) => {
            state.variant = state.variant.prev();
            state.set_toast(format!("Switched to {}", state.variant.label()));
            return false;
        }
        KeyCode::F(3) => {
            state.variant = state.variant.next();
            state.set_toast(format!("Switched to {}", state.variant.label()));
            return false;
        }
        KeyCode::F(4) => {
            state.scenario = state.scenario.next();
            state.ensure_valid_selection();
            state.set_toast(format!("Scenario: {}", state.scenario.label()));
            return false;
        }
        KeyCode::F(5) => {
            state.width_sim = state.width_sim.next();
            state.set_toast(format!("Simulated width: {}", state.width_sim.label()));
            return false;
        }
        KeyCode::F(6) => {
            state.theme_preset = state.theme_preset.next();
            state.set_toast(format!("Theme: {}", state.theme_preset.label()));
            return false;
        }
        KeyCode::Left if key.modifiers.contains(KeyModifiers::ALT) => {
            state.variant = state.variant.prev();
            state.set_toast(format!("Switched to {}", state.variant.label()));
            return false;
        }
        KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
            state.variant = state.variant.next();
            state.set_toast(format!("Switched to {}", state.variant.label()));
            return false;
        }
        _ => {}
    }

    // Real Shaman leader chord (`Ctrl+X` then `i`, `b`, `a`).
    if state.leader_pending {
        state.leader_pending = false;
        match key.code {
            KeyCode::Char('i') | KeyCode::Char('I') => {
                toggle_issues_surface(state);
                return false;
            }
            KeyCode::Char('b') | KeyCode::Char('B') => {
                if state.surface == HostSurface::Issues {
                    state.issues_sidebar_open = !state.issues_sidebar_open;
                    state.set_toast(if state.issues_sidebar_open {
                        "Sidebar shown"
                    } else {
                        "Sidebar collapsed (← Sessions promoted)"
                    });
                } else {
                    state.session_sidebar_open = !state.session_sidebar_open;
                }
                return false;
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                if state.surface == HostSurface::Issues {
                    state.issues_aside_open = !state.issues_aside_open;
                    state.set_toast(if state.issues_aside_open {
                        "Aside inspector shown"
                    } else {
                        "Aside collapsed (Start CTA promoted to Reader)"
                    });
                } else {
                    state.session_aside_open = !state.session_aside_open;
                }
                return false;
            }
            _ => {
                state.set_toast("Leader cancelled");
                return false;
            }
        }
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('x')) {
        state.leader_pending = true;
        return false;
    }

    // Active overlay captures all remaining keys.
    if state.overlay.is_some() {
        handle_overlay_key(state, key);
        return false;
    }

    // Session / Landing composer mode (supports typing `/issues` + Enter!).
    if state.surface != HostSurface::Issues {
        match key.code {
            KeyCode::Left => {
                state.variant = state.variant.prev();
                state.set_toast(format!("Switched to {}", state.variant.label()));
            }
            KeyCode::Right => {
                state.variant = state.variant.next();
                state.set_toast(format!("Switched to {}", state.variant.label()));
            }
            KeyCode::Enter => {
                let cmd = state.composer_draft.trim().to_owned();
                state.composer_draft.clear();
                if cmd == "/issues" || cmd.is_empty() {
                    state.surface = HostSurface::Issues;
                    state.set_toast("Opened /issues");
                } else {
                    state.set_toast(format!("Mock sent: {cmd} (try /issues or Ctrl+X I)"));
                }
            }
            KeyCode::Backspace => {
                state.composer_draft.pop();
            }
            KeyCode::Char('?') if state.composer_draft.is_empty() => {
                state.overlay = Some(Overlay::Help);
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                state.composer_draft.push(c);
            }
            _ => {}
        }
        return false;
    }

    // Inline search input mode inside Issues
    if state.search_focused {
        match key.code {
            KeyCode::Esc => {
                state.search_query.clear();
                state.search_focused = false;
                state.ensure_valid_selection();
            }
            KeyCode::Enter => {
                state.search_focused = false;
                state.ensure_valid_selection();
            }
            KeyCode::Backspace => {
                state.search_query.pop();
                state.ensure_valid_selection();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                state.search_query.push(c);
                state.ensure_valid_selection();
            }
            _ => {}
        }
        return false;
    }

    // Main Issues keyboard handling
    match key.code {
        KeyCode::Char('?') => state.overlay = Some(Overlay::Help),
        KeyCode::Char('q') => return true,

        // Quick variant switching with ←/→ when not in a text box (per prototype/UI.md)
        KeyCode::Left => {
            state.variant = state.variant.prev();
            state.set_toast(format!("Switched to {}", state.variant.label()));
        }
        KeyCode::Right => {
            state.variant = state.variant.next();
            state.set_toast(format!("Switched to {}", state.variant.label()));
        }

        // Back / drill-out / return to Session
        KeyCode::Esc => {
            if !state.search_query.is_empty() {
                state.search_query.clear();
                state.ensure_valid_selection();
                state.set_toast("Cleared search");
            } else if state.variant == Variant::B
                && state.workbench_in_detail
                && !state.workbench_wide_split
            {
                state.workbench_in_detail = false;
            } else if state.narrow_in_detail {
                state.narrow_in_detail = false;
            } else {
                state.surface = HostSurface::Session;
                state.set_toast("Returned to Session");
            }
        }

        // Search
        KeyCode::Char('/') => {
            state.search_focused = true;
        }

        // Focus switching (Variant A & C)
        KeyCode::Tab => {
            state.focus = match (state.variant, state.focus) {
                (Variant::A, FocusPane::Inbox) => FocusPane::Reader,
                (Variant::A, FocusPane::Reader) => FocusPane::Inspector,
                (Variant::A, FocusPane::Inspector) => FocusPane::Inbox,
                (_, FocusPane::Inbox) => FocusPane::Reader,
                (_, _) => FocusPane::Inbox,
            };
            state.set_toast(format!("Focus: {}", state.focus.label()));
        }
        KeyCode::Char('h') => {
            state.focus = FocusPane::Inbox;
        }
        KeyCode::Char('l') if key.modifiers.contains(KeyModifiers::SHIFT) => {
            // Shift+L: Load more / load older
            load_more_or_older(state);
        }
        KeyCode::Char('L') => {
            load_more_or_older(state);
        }

        // List movement or Reader scroll
        KeyCode::Down | KeyCode::Char('j') => {
            let reading = (state.variant == Variant::B
                && state.workbench_in_detail
                && !state.workbench_wide_split)
                || state.narrow_in_detail
                || state.focus == FocusPane::Reader;
            if reading {
                state.detail_scroll = state.detail_scroll.saturating_add(2);
            } else {
                state.move_selection(1);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            let reading = (state.variant == Variant::B
                && state.workbench_in_detail
                && !state.workbench_wide_split)
                || state.narrow_in_detail
                || state.focus == FocusPane::Reader;
            if reading {
                state.detail_scroll = state.detail_scroll.saturating_sub(2);
            } else {
                state.move_selection(-1);
            }
        }

        // Enter: drill into detail (Variant B or narrow A/C) or focus Reader
        KeyCode::Enter => match state.variant {
            Variant::B => {
                if !state.workbench_wide_split {
                    state.workbench_in_detail = true;
                    state.focus = FocusPane::Reader;
                }
            }
            Variant::A | Variant::C => {
                state.narrow_in_detail = true;
                state.focus = FocusPane::Reader;
            }
        },

        // Saved Views cycling & modals
        KeyCode::Char('[') => state.cycle_view(false),
        KeyCode::Char(']') => state.cycle_view(true),
        KeyCode::Char('v') => {
            state.overlay = Some(Overlay::SavedViews {
                cursor: 0,
                naming: None,
            });
        }
        KeyCode::Char('f') => {
            state.overlay = Some(Overlay::Filter { cursor: 0 });
        }
        KeyCode::Char('O') => {
            state.origin_filter = state.origin_filter.next();
            state.ensure_valid_selection();
            state.set_toast(format!("Origin: {}", state.origin_filter.label()));
        }
        KeyCode::Char('r') => {
            state.set_toast("Refreshed issues (conditional ETag 304 — 0 quota used)");
        }

        // Variant B layout toggles
        KeyCode::Char('W') if state.variant == Variant::B => {
            state.workbench_wide_split = !state.workbench_wide_split;
            state.set_toast(if state.workbench_wide_split {
                "Workbench: wide split ON (needs ≥120 cols)"
            } else {
                "Workbench: full-width drill-in mode"
            });
        }
        KeyCode::Char('i') if state.variant == Variant::B => {
            state.workbench_show_meta_rail = !state.workbench_show_meta_rail;
        }

        // Variant C right-pane tabs (1/2/3)
        KeyCode::Char('1') if state.variant == Variant::C => {
            state.variant_c_tab = VariantCTab::Thread;
        }
        KeyCode::Char('2') if state.variant == Variant::C => {
            state.variant_c_tab = VariantCTab::Details;
        }
        KeyCode::Char('3') if state.variant == Variant::C => {
            state.variant_c_tab = VariantCTab::Timeline;
        }

        // Issue mutations & Session flows
        KeyCode::Char('n') => state.open_create_issue(),
        KeyCode::Char('S') => state.open_start_session(),
        KeyCode::Char('K') => {
            state.overlay = Some(Overlay::LinkSession { cursor: 0 });
        }
        KeyCode::Char('s') => open_if_writable(state, Overlay::StatePicker { cursor: 0 }),
        KeyCode::Char('l') => open_if_writable(state, Overlay::LabelPicker { cursor: 0 }),
        KeyCode::Char('a') => open_if_writable(state, Overlay::AssigneePicker { cursor: 0 }),
        KeyCode::Char('m') => open_if_writable(state, Overlay::ReactionPicker { cursor: 0 }),
        KeyCode::Char('e') => {
            if let Some(iss) = state.selected_issue().cloned() {
                if iss.writable {
                    state.overlay = Some(Overlay::EditIssue {
                        title: iss.title,
                        body: iss.body,
                        editing_body: false,
                    });
                } else {
                    state.set_toast("Read-only · outside local workspaces");
                }
            }
        }
        KeyCode::Char('c') => {
            open_if_writable(
                state,
                Overlay::CommentComposer {
                    draft: String::new(),
                },
            );
        }
        KeyCode::Char('t') => {
            state.show_timeline = !state.show_timeline;
            state.set_toast(if state.show_timeline {
                "Timeline events shown"
            } else {
                "Timeline events hidden"
            });
        }
        KeyCode::Char('g') => {
            if let Some(iss) = state.selected_issue() {
                if let Some(media) = iss.media_links.first() {
                    state.set_toast(format!("OSC-8 media link → {}", media.url));
                } else {
                    state.set_toast("No media links on this issue");
                }
            }
        }
        KeyCode::Char('o') => {
            if let Some(iss) = state.selected_issue() {
                let url = format!(
                    "https://{}/{}/issues/{}",
                    iss.tracker_host,
                    iss.scope,
                    iss.display_key.trim_start_matches('#')
                );
                state.set_toast(format!("Opened {url}"));
            }
        }
        _ => {}
    }

    false
}

fn toggle_issues_surface(state: &mut ProtoState) {
    if state.surface == HostSurface::Issues {
        state.surface = HostSurface::Session;
        state.set_toast("Returned to Session (Ctrl+X I)");
    } else {
        state.surface = HostSurface::Issues;
        state.set_toast("Opened Issues (Ctrl+X I)");
    }
}

fn open_if_writable(state: &mut ProtoState, overlay: Overlay) {
    if state.selected_issue().is_some_and(|i| i.writable) {
        state.overlay = Some(overlay);
    } else {
        state.set_toast("Read-only · outside local workspaces");
    }
}

fn load_more_or_older(state: &mut ProtoState) {
    let reading_older = state.focus == FocusPane::Reader
        && state
            .selected_issue()
            .is_some_and(|i| !i.older_comments.is_empty());
    if reading_older {
        load_older_comments(state);
    } else {
        state.load_more();
    }
}

fn load_older_comments(state: &mut ProtoState) {
    if let Some(iss) = state.selected_issue_mut() {
        if iss.older_comments.is_empty() {
            state.set_toast("No older comments");
            return;
        }
        let mut older = std::mem::take(&mut iss.older_comments);
        let count = older.len();
        older.append(&mut iss.comments);
        iss.comments = older;
        state.set_toast(format!("Loaded {count} older comments"));
    }
}

fn handle_click(state: &mut ProtoState, action: ClickAction) {
    match action {
        ClickAction::VariantPrev => {
            state.variant = state.variant.prev();
            state.set_toast(format!("Switched to {}", state.variant.label()));
        }
        ClickAction::VariantNext => {
            state.variant = state.variant.next();
            state.set_toast(format!("Switched to {}", state.variant.label()));
        }
        ClickAction::ScenarioNext => {
            state.scenario = state.scenario.next();
            state.ensure_valid_selection();
            state.set_toast(format!("Scenario: {}", state.scenario.label()));
        }
        ClickAction::WidthNext => {
            state.width_sim = state.width_sim.next();
            state.set_toast(format!("Simulated width: {}", state.width_sim.label()));
        }
        ClickAction::SurfaceToggle => {
            state.surface = match state.surface {
                HostSurface::Issues => HostSurface::Session,
                HostSurface::Session => HostSurface::Landing,
                HostSurface::Landing => HostSurface::Issues,
            };
        }
        ClickAction::ThemeNext => {
            state.theme_preset = state.theme_preset.next();
            state.set_toast(format!("Theme: {}", state.theme_preset.label()));
        }
        ClickAction::ToggleHelp => {
            state.overlay = if matches!(state.overlay, Some(Overlay::Help)) {
                None
            } else {
                Some(Overlay::Help)
            };
        }
        ClickAction::OpenIssues => {
            state.surface = HostSurface::Issues;
        }
        ClickAction::BackToSessions => {
            state.surface = HostSurface::Session;
            state.set_toast("Returned to Session");
        }
        ClickAction::SelectIssue(id) => {
            let same = state.selected_issue_id == id;
            state.selected_issue_id = id;
            state.detail_scroll = 0;
            if state.variant == Variant::B && !state.workbench_wide_split && same {
                state.workbench_in_detail = true;
            } else if state.variant == Variant::B && !state.workbench_wide_split {
                // Single click selects; clicking again or Enter drills in
                state.set_toast("Selected issue (Enter or click again to open detail)");
            } else if same {
                state.narrow_in_detail = true;
            }
        }
        ClickAction::Focus(pane) => {
            state.focus = pane;
        }
        ClickAction::ToggleWorkbenchDrill(in_detail) => {
            state.workbench_in_detail = in_detail;
            state.narrow_in_detail = in_detail;
        }
        ClickAction::ToggleWorkbenchWideSplit => {
            state.workbench_wide_split = !state.workbench_wide_split;
        }
        ClickAction::SelectVariantCTab(tab) => {
            state.variant_c_tab = tab;
        }
        ClickAction::FocusSearch => {
            state.search_focused = true;
        }
        ClickAction::ClearSearch => {
            state.search_query.clear();
            state.search_focused = false;
            state.ensure_valid_selection();
        }
        ClickAction::ApplyBuiltIn(p) => state.apply_built_in(p),
        ClickAction::ApplySavedView(id) => state.apply_saved_view(&id),
        ClickAction::CycleOrigin => {
            state.origin_filter = state.origin_filter.next();
            state.ensure_valid_selection();
            state.set_toast(format!("Origin: {}", state.origin_filter.label()));
        }
        ClickAction::CycleState => {
            state.state_filter = state.state_filter.next();
            state.ensure_valid_selection();
        }
        ClickAction::CycleInvolvement => {
            state.involvement_filter = state.involvement_filter.next();
            state.ensure_valid_selection();
        }
        ClickAction::ToggleSort => {
            state.sort_order = state.sort_order.toggle();
        }
        ClickAction::OpenFilterOverlay => {
            state.overlay = Some(Overlay::Filter { cursor: 0 });
        }
        ClickAction::OpenSavedViewsOverlay => {
            state.overlay = Some(Overlay::SavedViews {
                cursor: 0,
                naming: None,
            });
        }
        ClickAction::LoadMoreIssues => state.load_more(),
        ClickAction::RefreshIssues => {
            state.set_toast("Refreshed issues (conditional ETag 304)");
        }
        ClickAction::OpenCreateIssue => state.open_create_issue(),
        ClickAction::OpenStatePicker => open_if_writable(state, Overlay::StatePicker { cursor: 0 }),
        ClickAction::OpenLabelPicker => open_if_writable(state, Overlay::LabelPicker { cursor: 0 }),
        ClickAction::OpenAssigneePicker => {
            open_if_writable(state, Overlay::AssigneePicker { cursor: 0 });
        }
        ClickAction::OpenLinkSession => {
            state.overlay = Some(Overlay::LinkSession { cursor: 0 });
        }
        ClickAction::OpenReactionPicker => {
            open_if_writable(state, Overlay::ReactionPicker { cursor: 0 });
        }
        ClickAction::OpenEditIssue => {
            if let Some(iss) = state.selected_issue().cloned() {
                if iss.writable {
                    state.overlay = Some(Overlay::EditIssue {
                        title: iss.title,
                        body: iss.body,
                        editing_body: false,
                    });
                } else {
                    state.set_toast("Read-only · outside local workspaces");
                }
            }
        }
        ClickAction::OpenCommentComposer => open_if_writable(
            state,
            Overlay::CommentComposer {
                draft: String::new(),
            },
        ),
        ClickAction::StartSessionForSelected => state.open_start_session(),
        ClickAction::LoadOlderComments => load_older_comments(state),
        ClickAction::ToggleTimeline => {
            state.show_timeline = !state.show_timeline;
        }
        ClickAction::ToggleReaction(_) => {
            open_if_writable(state, Overlay::ReactionPicker { cursor: 0 });
        }
        ClickAction::OpenMediaLink(url) => {
            state.set_toast(format!("Opened OSC-8 link in browser: {url}"));
        }
        ClickAction::OpenOnGitHub => {
            if let Some(iss) = state.selected_issue() {
                state.set_toast(format!(
                    "Opened https://{}/{}/issues/{}",
                    iss.tracker_host,
                    iss.scope,
                    iss.display_key.trim_start_matches('#')
                ));
            }
        }
        ClickAction::JumpToSession(sess_id) => {
            if let Some(sess) = state.sessions.iter().find(|s| s.id == sess_id).cloned() {
                state.active_session_id = sess.id;
                state.active_session_title = sess.title.clone();
                state.surface = HostSurface::Session;
                state.set_toast(format!("Jumped to session: {}", sess.title));
            }
        }
        ClickAction::UnlinkSession(sess_id) => {
            if let Some(iss) = state.selected_issue_mut() {
                iss.linked_sessions.retain(|s| s.id != sess_id);
                state.set_toast("Unlinked session from issue");
            }
        }
    }
}

fn handle_overlay_key(state: &mut ProtoState, key: KeyEvent) {
    let Some(mut overlay) = state.overlay.take() else {
        return;
    };
    let mut keep = true;

    match &mut overlay {
        Overlay::Help => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Enter) {
                keep = false;
            }
        }
        Overlay::Filter { cursor } => {
            let total = 6 + state.workspaces.len();
            match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1) % total,
                KeyCode::Up | KeyCode::Char('k') => *cursor = (*cursor + total - 1) % total,
                KeyCode::Char('c') => {
                    state.state_filter = IssueStateFilter::Open;
                    state.involvement_filter = InvolvementFilter::Everyone;
                    state.origin_filter = OriginFilter::Everywhere;
                    state.label_filter = None;
                    state.assignee_filter = None;
                    state.sort_order = SortOrder::Updated;
                    state.hide_workspaces.clear();
                    state.ensure_valid_selection();
                    state.set_toast("Cleared all filters");
                }
                KeyCode::Enter | KeyCode::Char(' ') => match *cursor {
                    0 => state.state_filter = state.state_filter.next(),
                    1 => state.involvement_filter = state.involvement_filter.next(),
                    2 => state.origin_filter = state.origin_filter.next(),
                    3 => {
                        state.label_filter = match &state.label_filter {
                            None => Some(ALL_LABELS[0].to_owned()),
                            Some(cur) => {
                                let pos = ALL_LABELS.iter().position(|l| l == cur).unwrap_or(0);
                                if pos + 1 < ALL_LABELS.len() {
                                    Some(ALL_LABELS[pos + 1].to_owned())
                                } else {
                                    None
                                }
                            }
                        };
                    }
                    4 => {
                        state.assignee_filter = match &state.assignee_filter {
                            None => Some(ALL_ASSIGNEES[0].to_owned()),
                            Some(cur) => {
                                let pos = ALL_ASSIGNEES.iter().position(|a| a == cur).unwrap_or(0);
                                if pos + 1 < ALL_ASSIGNEES.len() {
                                    Some(ALL_ASSIGNEES[pos + 1].to_owned())
                                } else {
                                    None
                                }
                            }
                        };
                    }
                    5 => state.sort_order = state.sort_order.toggle(),
                    ws_row => {
                        if let Some(ws) = state.workspaces.get(ws_row - 6) {
                            let ws_id = ws.id.clone();
                            if let Some(pos) =
                                state.hide_workspaces.iter().position(|h| h == &ws_id)
                            {
                                state.hide_workspaces.remove(pos);
                            } else {
                                state.hide_workspaces.push(ws_id);
                            }
                        }
                    }
                },
                _ => {}
            }
            state.ensure_valid_selection();
        }
        Overlay::SavedViews { cursor, naming } => {
            if let Some(edit) = naming {
                match key.code {
                    KeyCode::Esc => *naming = None,
                    KeyCode::Backspace => {
                        edit.name.pop();
                    }
                    KeyCode::Enter => {
                        let name = edit.name.trim().to_owned();
                        if !name.is_empty() {
                            if let Some(id) = &edit.editing_id {
                                if let Some(sv) = state.saved_views.iter_mut().find(|v| &v.id == id)
                                {
                                    sv.name = name.clone();
                                    state.set_toast(format!("Renamed saved view to {name}"));
                                }
                            } else {
                                let new_id = format!("sv-{}", state.saved_views.len() + 1);
                                state.saved_views.push(MockSavedView {
                                    id: new_id.clone(),
                                    name: name.clone(),
                                    state: state.state_filter,
                                    involvement: state.involvement_filter,
                                    label_filter: state.label_filter.clone(),
                                    assignee_filter: state.assignee_filter.clone(),
                                    origin: state.origin_filter,
                                    hide_workspaces: state.hide_workspaces.clone(),
                                });
                                state.apply_saved_view(&new_id);
                                state.set_toast(format!("Saved view '{name}'"));
                            }
                        }
                        *naming = None;
                    }
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        edit.name.push(c);
                    }
                    _ => {}
                }
            } else {
                let total = BuiltInPreset::ALL.len() + state.saved_views.len();
                match key.code {
                    KeyCode::Esc => keep = false,
                    KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1) % total,
                    KeyCode::Up | KeyCode::Char('k') => *cursor = (*cursor + total - 1) % total,
                    KeyCode::Char('n') => {
                        *naming = Some(SavedViewEditMode {
                            editing_id: None,
                            name: String::new(),
                        });
                    }
                    KeyCode::Char('r') if *cursor >= BuiltInPreset::ALL.len() => {
                        let sv = &state.saved_views[*cursor - BuiltInPreset::ALL.len()];
                        *naming = Some(SavedViewEditMode {
                            editing_id: Some(sv.id.clone()),
                            name: sv.name.clone(),
                        });
                    }
                    KeyCode::Char('d') if *cursor >= BuiltInPreset::ALL.len() => {
                        let removed = state.saved_views.remove(*cursor - BuiltInPreset::ALL.len());
                        *cursor = (*cursor).saturating_sub(1);
                        state.set_toast(format!("Deleted saved view '{}'", removed.name));
                    }
                    KeyCode::Enter => {
                        if *cursor < BuiltInPreset::ALL.len() {
                            state.apply_built_in(BuiltInPreset::ALL[*cursor]);
                        } else {
                            let id = state.saved_views[*cursor - BuiltInPreset::ALL.len()]
                                .id
                                .clone();
                            state.apply_saved_view(&id);
                        }
                        keep = false;
                    }
                    _ => {}
                }
            }
        }
        Overlay::StatePicker { cursor } => {
            let supports = state
                .selected_issue()
                .is_some_and(|i| i.supports_planning_statuses);
            let opts = states_for_issue(supports);
            match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1) % opts.len(),
                KeyCode::Up | KeyCode::Char('k') => {
                    *cursor = (*cursor + opts.len() - 1) % opts.len();
                }
                KeyCode::Enter => {
                    let chosen = &opts[*cursor];
                    if let Some(iss) = state.selected_issue_mut() {
                        iss.state_name = chosen.name.to_owned();
                        iss.state_category = chosen.category;
                        state.set_toast(format!("State updated → {}", chosen.name));
                    }
                    keep = false;
                }
                _ => {}
            }
        }
        Overlay::LabelPicker { cursor } => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1) % ALL_LABELS.len(),
            KeyCode::Up | KeyCode::Char('k') => {
                *cursor = (*cursor + ALL_LABELS.len() - 1) % ALL_LABELS.len();
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let lbl = ALL_LABELS[*cursor];
                if let Some(iss) = state.selected_issue_mut() {
                    if let Some(pos) = iss.labels.iter().position(|l| l == lbl) {
                        iss.labels.remove(pos);
                    } else {
                        iss.labels.push(lbl.to_owned());
                    }
                }
            }
            _ => {}
        },
        Overlay::AssigneePicker { cursor } => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1) % ALL_ASSIGNEES.len(),
            KeyCode::Up | KeyCode::Char('k') => {
                *cursor = (*cursor + ALL_ASSIGNEES.len() - 1) % ALL_ASSIGNEES.len();
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let who = ALL_ASSIGNEES[*cursor];
                if let Some(iss) = state.selected_issue_mut() {
                    if let Some(pos) = iss.assignees.iter().position(|a| a == who) {
                        iss.assignees.remove(pos);
                    } else {
                        iss.assignees.push(who.to_owned());
                    }
                }
            }
            _ => {}
        },
        Overlay::LinkSession { cursor } => {
            let n = state.sessions.len();
            match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1) % n,
                KeyCode::Up | KeyCode::Char('k') => *cursor = (*cursor + n - 1) % n,
                KeyCode::Enter | KeyCode::Char(' ') => {
                    let sess = state.sessions[*cursor].clone();
                    if let Some(iss) = state.selected_issue_mut() {
                        if let Some(pos) = iss.linked_sessions.iter().position(|l| l.id == sess.id)
                        {
                            iss.linked_sessions.remove(pos);
                            state.set_toast(format!("Unlinked '{}'", sess.title));
                        } else {
                            iss.linked_sessions.push(MockLinkedSession {
                                id: sess.id,
                                title: sess.title.clone(),
                                origin: sess.origin,
                                standing: sess.standing,
                                source: "manual",
                            });
                            state.set_toast(format!("Linked '{}'", sess.title));
                        }
                    }
                }
                _ => {}
            }
        }
        Overlay::ReactionPicker { cursor } => {
            let choices = ["👍", "🚀", "👀", "❤️", "🎉", "🔥"];
            match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1) % choices.len(),
                KeyCode::Up | KeyCode::Char('k') => {
                    *cursor = (*cursor + choices.len() - 1) % choices.len();
                }
                KeyCode::Enter => {
                    let emoji = choices[*cursor];
                    if let Some(iss) = state.selected_issue_mut() {
                        if let Some(r) = iss.reactions.iter_mut().find(|r| r.emoji == emoji) {
                            if r.viewer_reacted {
                                r.viewer_reacted = false;
                                r.count = r.count.saturating_sub(1);
                            } else {
                                r.viewer_reacted = true;
                                r.count += 1;
                            }
                            iss.reactions.retain(|r| r.count > 0);
                        } else {
                            iss.reactions.push(MockReaction {
                                emoji,
                                count: 1,
                                viewer_reacted: true,
                            });
                        }
                        state.set_toast(format!("Toggled {emoji}"));
                    }
                    keep = false;
                }
                _ => {}
            }
        }
        Overlay::EditIssue {
            title,
            body,
            editing_body,
        } => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Tab => *editing_body = !*editing_body,
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(iss) = state.selected_issue_mut() {
                    iss.title = title.clone();
                    iss.body = body.clone();
                    state.set_toast("Saved issue changes");
                }
                keep = false;
            }
            KeyCode::Enter if *editing_body => body.push('\n'),
            KeyCode::Backspace => {
                if *editing_body {
                    body.pop();
                } else {
                    title.pop();
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if *editing_body {
                    body.push(c);
                } else {
                    title.push(c);
                }
            }
            _ => {}
        },
        Overlay::CommentComposer { draft } => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Enter => {
                let text = draft.trim().to_owned();
                if !text.is_empty()
                    && let Some(iss) = state.selected_issue_mut()
                {
                    iss.comments.push(MockComment {
                        author: CURRENT_USER.to_owned(),
                        created_at: "just now".to_owned(),
                        body: text,
                        media_link: None,
                        reactions: vec![],
                    });
                    state.set_toast("Posted comment");
                }
                keep = false;
            }
            KeyCode::Backspace => {
                draft.pop();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                draft.push(c);
            }
            _ => {}
        },
        Overlay::CreateIssue(create) => {
            if create.step_picker {
                match key.code {
                    KeyCode::Esc => keep = false,
                    KeyCode::Tab | KeyCode::Char('w') => {
                        create.workspace_idx = (create.workspace_idx + 1) % state.workspaces.len();
                        create.external_notice = None;
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        create.template_idx = (create.template_idx + 1) % state.templates.len();
                        create.external_notice = None;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        create.template_idx = (create.template_idx + state.templates.len() - 1)
                            % state.templates.len();
                        create.external_notice = None;
                    }
                    KeyCode::Enter => {
                        let ws = &state.workspaces[create.workspace_idx];
                        if !ws.has_issues_enabled {
                            create.external_notice = Some(
                                "Issues are disabled on this fork — pick another Workspace (Tab)."
                                    .to_owned(),
                            );
                        } else {
                            let tpl = state.templates[create.template_idx].clone();
                            if tpl.kind == TemplateKind::ExternalContactLink {
                                create.external_notice = Some(format!(
                                    "Opened external contact_links template in browser: {}",
                                    tpl.external_url.unwrap_or("")
                                ));
                            } else {
                                create.step_picker = false;
                                create.chosen_template = tpl.name.to_owned();
                                create.body = tpl.body_draft.to_owned();
                                create.labels =
                                    tpl.default_labels.iter().map(|s| (*s).to_owned()).collect();
                            }
                        }
                    }
                    _ => {}
                }
            } else {
                match key.code {
                    KeyCode::Esc => create.step_picker = true,
                    KeyCode::Tab => create.field_cursor = (create.field_cursor + 1) % 3,
                    KeyCode::Char(' ') if create.field_cursor == 2 => {
                        create.auto_link_active_session = !create.auto_link_active_session;
                    }
                    KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        let title = if create.title.trim().is_empty() {
                            format!("New {} draft", create.chosen_template)
                        } else {
                            create.title.trim().to_owned()
                        };
                        let ws = state.workspaces[create.workspace_idx].clone();
                        let num = state.next_issue_number;
                        state.next_issue_number += 1;
                        let new_id = format!("iss-{num}");
                        let linked_sessions = if create.auto_link_active_session {
                            vec![MockLinkedSession {
                                id: state.active_session_id.clone(),
                                title: state.active_session_title.clone(),
                                origin: "This machine".to_owned(),
                                standing: "Idle",
                                source: "created",
                            }]
                        } else {
                            vec![]
                        };
                        state.issues.insert(
                            0,
                            MockIssue {
                                id: new_id.clone(),
                                display_key: format!("#{num}"),
                                tracker_host: ws.host,
                                scope: ws.scope,
                                workspace_id: Some(ws.id),
                                workspace_name: ws.name,
                                origin: ws.origin,
                                writable: true,
                                supports_planning_statuses: true,
                                title,
                                state_name: "Open".to_owned(),
                                state_category: StateCategory::Open,
                                author: CURRENT_USER.to_owned(),
                                assignees: create.assignees.clone(),
                                mentioned_me: false,
                                labels: create.labels.clone(),
                                updated_label: "just now".to_owned(),
                                created_order: 0,
                                updated_order: 0,
                                body: create.body.clone(),
                                media_links: vec![],
                                reactions: vec![],
                                comments: vec![],
                                older_comments: vec![],
                                timeline: vec![],
                                linked_prs: vec![],
                                linked_sessions,
                            },
                        );
                        state.selected_issue_id = new_id;
                        state.set_toast(format!("Created issue #{num}"));
                        keep = false;
                    }
                    KeyCode::Enter if create.field_cursor == 1 => create.body.push('\n'),
                    KeyCode::Backspace => {
                        if create.field_cursor == 0 {
                            create.title.pop();
                        } else if create.field_cursor == 1 {
                            create.body.pop();
                        }
                    }
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if create.field_cursor == 0 {
                            create.title.push(c);
                        } else if create.field_cursor == 1 {
                            create.body.push(c);
                        }
                    }
                    _ => {}
                }
            }
        }
        Overlay::StartSession(start) => {
            let fields = if start.resolved_workspace.is_some() {
                2
            } else {
                3
            };
            let prompt_idx = fields - 1;
            let wt_idx = if start.resolved_workspace.is_some() {
                0
            } else {
                1
            };
            match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Tab => start.cursor = (start.cursor + 1) % fields,
                KeyCode::Char(' ') if start.cursor != prompt_idx => {
                    if start.resolved_workspace.is_none() && start.cursor == 0 {
                        start.workspace_picker_idx =
                            (start.workspace_picker_idx + 1) % state.workspaces.len();
                    } else if start.cursor == wt_idx {
                        start.new_managed_worktree = !start.new_managed_worktree;
                    }
                }
                KeyCode::Enter => {
                    let new_sess_id = format!("sess-{}", state.sessions.len() + 1);
                    let new_title = format!("{} {}", start.issue_key, start.issue_title);
                    if let Some(iss) = state.issues.iter_mut().find(|i| i.id == start.issue_id) {
                        iss.linked_sessions.push(MockLinkedSession {
                            id: new_sess_id.clone(),
                            title: new_title.clone(),
                            origin: "This machine".to_owned(),
                            standing: "Working",
                            source: "created",
                        });
                    }
                    state.active_session_id = new_sess_id;
                    state.active_session_title = new_title;
                    state.surface = HostSurface::Session;
                    state.set_toast(if start.new_managed_worktree {
                        format!(
                            "Started session in new managed worktree linked to {}",
                            start.issue_key
                        )
                    } else {
                        format!("Started session linked to {}", start.issue_key)
                    });
                    keep = false;
                }
                KeyCode::Backspace if start.cursor == prompt_idx => {
                    start.prompt.pop();
                }
                KeyCode::Char(c)
                    if start.cursor == prompt_idx
                        && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    start.prompt.push(c);
                }
                _ => {}
            }
        }
    }

    if keep {
        state.overlay = Some(overlay);
    }
}
