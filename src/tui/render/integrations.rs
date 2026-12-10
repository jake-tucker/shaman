//! Settings → Integrations, drawn from the shared
//! [`IntegrationsSettings`]: the GitHub hosts down the left of a wide panel
//! and the focused host, or the subview stepped into, in the pane beside
//! them; a narrow panel, with no pane to spare, draws whichever the keys
//! stand on in the hosts' place, as the Providers tab draws a Provider's own
//! Settings.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use shaman_client_model::integrations::{
    ADD_GITHUB_HOST, BACK_TO_GITHUB_HOSTS, HostItemReading, HostReading, HostStanding,
    IntegrationsEntry, IntegrationsLevel, IntegrationsRow, IntegrationsSettings, IntegrationsSheet,
    SAVING, TOKEN_SCOPES, TokenCheck, TokenFocus, TokenSheet,
};
use shaman_client_model::status::StatusRole;
use unicode_width::UnicodeWidthStr;

use super::{
    SETTINGS_HINT_GAP, SETTINGS_PANEL_SPLIT_HEIGHT, SETTINGS_PANEL_SPLIT_LIST, SplitBox,
    SplitWrapped, centered_rect, clear_over, draw_overlay_box, feedback_style,
    record_overlay_selection_around, settings_tab_bar, titled_overlay_block,
};
use crate::{
    theme::Theme,
    tui::{
        integrations::IntegrationsTarget, selection::SelectionSurface, settings_panel::PanelLayout,
        slots::truncate_to_width, state::TuiState, wrapped_text::WrappedText,
    },
};

/// How wide an item's label column is, so its values line up.
const ITEM_LABEL_WIDTH: usize = 20;

/// What the pane says while focus stands on the row adding a host.
const ADD_HOST_ABOUT: &str = "Add a GitHub Enterprise host this machine reaches — a *.ghe.com \
                              host or your own server — by its name. github.com needs no adding.";

/// Draws the panel on the Integrations tab.
pub(super) fn render_integrations_panel(
    frame: &mut Frame<'_>,
    state: &TuiState,
    main: Rect,
    theme: &Theme,
) {
    let tab = state.model.integrations();
    state.integrations_targets.forget();
    state.integrations_countdown_drawn.set(false);
    if SplitBox::fits(main) {
        render_split(frame, state, tab, main, theme);
    } else {
        render_narrow(frame, state, tab, main, theme);
    }
}

fn render_split(
    frame: &mut Frame<'_>,
    state: &TuiState,
    tab: &IntegrationsSettings,
    main: Rect,
    theme: &Theme,
) {
    let area = SplitBox::area(main, SETTINGS_PANEL_SPLIT_HEIGHT);
    let inner = SplitBox::inner(area);
    let content_columns = inner.x..area.right().saturating_sub(1).max(inner.x);
    let tabs = (inner.height >= 4)
        .then(|| settings_tab_bar(state, inner.x, inner.y, usize::from(inner.width), theme));
    let footer = (inner.height >= 3).then(|| footer(tab, usize::from(inner.width), theme));
    let tab_rows = u16::from(tabs.is_some());
    let footer_rows = u16::from(footer.is_some());
    let body = Rect {
        y: inner.y.saturating_add(tab_rows),
        height: inner.height.saturating_sub(tab_rows + footer_rows),
        ..inner
    };
    let split = SplitBox::new(area, body, SETTINGS_PANEL_SPLIT_LIST);
    let level = tab.level();
    let (list, list_targets) = host_list(tab, usize::from(split.list.width), level, theme);
    record(state, split.list, &list_targets);
    let pane_content = split.pane_content();
    let width = usize::from(pane_content.width);
    let pane = match tab.sheet() {
        Some(sheet) => sheet_lines(tab, sheet, width, theme),
        None => match tab.selected_host() {
            Some(host) => {
                let (lines, targets) = host_lines(tab, &host, width, level, theme);
                record(state, pane_content, &targets);
                state
                    .integrations_countdown_drawn
                    .set(host.problem.is_some());
                lines
            }
            None => add_host_lines(tab, width, theme),
        },
    };
    clear_over(frame, state, area);
    frame.render_widget(titled_overlay_block(" Settings ", theme), area);
    let (tab_line, tab_bar) = tabs.unzip();
    if let Some(tab_line) = tab_line {
        frame.render_widget(Paragraph::new(tab_line), Rect { height: 1, ..inner });
    }
    frame.render_widget(Paragraph::new(list), split.list);
    split.draw_pane(frame, pane, level != IntegrationsLevel::Hosts, theme);
    let footer_area = footer.map(|footer| {
        let footer_area = Rect {
            y: inner.bottom().saturating_sub(1),
            height: 1,
            ..inner
        };
        frame.render_widget(Paragraph::new(footer), footer_area);
        footer_area
    });
    state
        .settings_panel
        .record_layout(PanelLayout::new(content_columns, tab_bar));
    split.record_selection(
        frame,
        state,
        SelectionSurface::Settings,
        SplitWrapped {
            list: &[],
            pane: &[],
        },
        footer_area.as_slice(),
    );
}

fn render_narrow(
    frame: &mut Frame<'_>,
    state: &TuiState,
    tab: &IntegrationsSettings,
    main: Rect,
    theme: &Theme,
) {
    let width = main.width.saturating_sub(4).min(76);
    let content_width = usize::from(width.saturating_sub(2));
    let level = tab.level();
    let (body, targets) = match (tab.sheet(), tab.selected_host()) {
        (Some(sheet), _) => (sheet_lines(tab, sheet, content_width, theme), Vec::new()),
        (None, Some(host)) if level == IntegrationsLevel::Host => {
            let mut lines = vec![Line::styled(
                truncate_to_width(BACK_TO_GITHUB_HOSTS, content_width),
                theme.text.subdued,
            )];
            let (host_lines, targets) = host_lines(tab, &host, content_width, level, theme);
            lines.extend(host_lines);
            state
                .integrations_countdown_drawn
                .set(host.problem.is_some());
            (lines, shifted(targets, 1))
        }
        _ => {
            let (mut lines, mut targets) = host_list(tab, content_width, level, theme);
            if let Some((said, role)) = headline(tab) {
                lines.insert(
                    0,
                    Line::styled(
                        truncate_to_width(&said, content_width),
                        feedback_style(role, theme),
                    ),
                );
                targets = shifted(targets, 1);
            }
            (lines, targets)
        }
    };
    // Two borders around the tab bar, the body and the controls.
    let wanted = u16::try_from(body.len().saturating_add(4)).unwrap_or(u16::MAX);
    let area = centered_rect(main, width, main.height.saturating_sub(2).min(wanted));
    let inner = area.inner(ratatui::layout::Margin::new(1, 1));
    let content_height = usize::from(inner.height);
    let content_columns = inner.x..area.right().saturating_sub(1).max(inner.x);
    let mut lines = Vec::with_capacity(content_height);
    let tab_bar = (content_height >= 4).then(|| {
        let (line, bar) = settings_tab_bar(state, inner.x, inner.y, content_width, theme);
        lines.push(line);
        bar
    });
    let footer_rows = usize::from(content_height >= 3);
    let room = content_height.saturating_sub(lines.len() + footer_rows);
    let body_area = Rect {
        y: inner
            .y
            .saturating_add(u16::try_from(lines.len()).unwrap_or(u16::MAX)),
        height: u16::try_from(room).unwrap_or(u16::MAX),
        ..inner
    };
    record(state, body_area, &targets);
    lines.extend(body.into_iter().take(room));
    if footer_rows > 0 && lines.len() < content_height {
        lines.push(footer(tab, content_width, theme));
    }
    state
        .settings_panel
        .record_layout(PanelLayout::new(content_columns, tab_bar));
    draw_overlay_box(frame, state, area, lines, " Settings ", theme);
    record_overlay_selection_around(frame, state, area, SelectionSurface::Settings, true, &[]);
}

/// What a narrow panel says above the hosts, where there is anything to say:
/// why they could not be read, or what the last act came to.
fn headline(tab: &IntegrationsSettings) -> Option<(String, StatusRole)> {
    if let Some(failure) = tab.read_failure() {
        return Some((failure, StatusRole::Error));
    }
    tab.notice()
        .map(|notice| (notice.text.clone(), notice.role))
}

/// The mark a host's row and pane show how it stands by.
fn standing_mark(standing: HostStanding, theme: &Theme) -> Span<'static> {
    match standing.role() {
        Some(role) => Span::styled("●", feedback_style(role, theme)),
        None => Span::styled("○", theme.text.subdued),
    }
}

/// The hosts, under their heading, and the row adding one: the focused row
/// marked, brightly while the list holds the keys.
fn host_list(
    tab: &IntegrationsSettings,
    width: usize,
    level: IntegrationsLevel,
    theme: &Theme,
) -> (Vec<Line<'static>>, Targets) {
    let selection = tab.selection();
    let holds_keys = level == IntegrationsLevel::Hosts;
    let focused_style = if holds_keys {
        theme.selection.focused
    } else {
        theme.text.primary.add_modifier(Modifier::DIM)
    };
    let entries = tab.entries();
    let targets = entries
        .iter()
        .enumerate()
        .filter_map(|(row, entry)| match entry {
            IntegrationsEntry::Host(host) => {
                Some((row, IntegrationsTarget::Host(host.host.clone())))
            }
            IntegrationsEntry::AddHost => Some((row, IntegrationsTarget::AddHost)),
            IntegrationsEntry::Heading(_) => None,
        })
        .collect();
    let lines = entries
        .into_iter()
        .map(|entry| match entry {
            IntegrationsEntry::Heading(heading) => Line::styled(
                truncate_to_width(heading, width),
                theme.text.subdued.add_modifier(Modifier::BOLD),
            ),
            IntegrationsEntry::Host(host) => {
                let selected = selection == IntegrationsRow::Host(host.host.clone());
                let marker = if selected { "› " } else { "  " };
                let label = host.standing.label();
                // The host's name gives way before its standing does.
                let room = width
                    .saturating_sub(marker.width() + 2)
                    .saturating_sub(label.width() + 1);
                let name = truncate_to_width(&host.host, room);
                let gap = " ".repeat(room.saturating_sub(name.width()) + 1);
                let style = if selected {
                    focused_style
                } else if host.enabled {
                    theme.text.primary
                } else {
                    theme.text.subdued
                };
                Line::from(vec![
                    Span::styled(marker, style),
                    standing_mark(host.standing, theme),
                    Span::styled(format!(" {name}{gap}"), style),
                    Span::styled(label, theme.text.subdued),
                ])
            }
            IntegrationsEntry::AddHost => {
                let selected = selection == IntegrationsRow::AddHost;
                let marker = if selected { "› " } else { "  " };
                Line::styled(
                    truncate_to_width(&format!("{marker}{ADD_GITHUB_HOST}"), width),
                    if selected {
                        focused_style
                    } else {
                        theme.text.subdued
                    },
                )
            }
        })
        .collect();
    (lines, targets)
}

/// What a pointer may focus among lines drawn, by the line each is on.
type Targets = Vec<(usize, IntegrationsTarget)>;

/// `targets` on lines `by` further down.
fn shifted(targets: Targets, by: usize) -> Targets {
    targets
        .into_iter()
        .map(|(row, target)| (row + by, target))
        .collect()
}

/// Records `targets`, drawn from the top of `area` down, where `area` had
/// room for them.
fn record(state: &TuiState, area: Rect, targets: &Targets) {
    for (row, target) in targets {
        if let Ok(row) = u16::try_from(*row)
            && row < area.height
        {
            state
                .integrations_targets
                .record_row(area, area.y + row, target.clone());
        }
    }
}

/// `text` wrapped to `width`, each line in `style`.
fn wrapped(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    WrappedText::new(text, "", u16::try_from(width).unwrap_or(u16::MAX))
        .lines(style)
        .collect()
}

/// The focused host: how it stands and whom it is signed in as, from where,
/// what fixes it, and its items.
fn host_lines(
    tab: &IntegrationsSettings,
    host: &HostReading,
    width: usize,
    level: IntegrationsLevel,
    theme: &Theme,
) -> (Vec<Line<'static>>, Targets) {
    let mut lines = vec![Line::styled(
        truncate_to_width(&host.host, width),
        theme.text.primary.add_modifier(Modifier::BOLD),
    )];
    let mut standing = vec![
        standing_mark(host.standing, theme),
        Span::styled(format!(" {}", host.standing.label()), theme.text.primary),
    ];
    if let Some(identity) = &host.identity {
        standing.push(Span::styled(format!(" · {identity}"), theme.text.primary));
    }
    lines.push(Line::from(standing));
    lines.push(Line::styled(
        truncate_to_width(&host.auth.label(), width),
        theme.text.subdued,
    ));
    if let Some(problem) = &host.problem {
        lines.extend(wrapped(problem, width, theme.feedback.warning));
    }
    if let Some(hint) = tab.gh_hint() {
        lines.extend(wrapped(&hint, width, theme.text.subdued));
    }
    lines.push(Line::default());
    let items = tab.items();
    let mut targets = Vec::new();
    for item in &items {
        targets.push((lines.len(), IntegrationsTarget::Item(item.item)));
        lines.push(item_line(
            item,
            width,
            level == IntegrationsLevel::Host,
            theme,
        ));
    }
    if let Some(confirming) = items
        .iter()
        .find(|item| item.focused)
        .and_then(|item| item.confirming.as_deref())
    {
        lines.extend(wrapped(confirming, width, theme.feedback.warning));
    }
    if let Some(notice) = tab.notice() {
        lines.extend(wrapped(
            &notice.text,
            width,
            feedback_style(notice.role, theme),
        ));
    }
    (lines, targets)
}

fn item_line(
    item: &HostItemReading,
    width: usize,
    holds_keys: bool,
    theme: &Theme,
) -> Line<'static> {
    let focused = item.focused && holds_keys;
    let marker = if focused { "› " } else { "  " };
    let label = format!("{:<ITEM_LABEL_WIDTH$}", item.label);
    let value = item.value.clone().unwrap_or_default();
    let text = truncate_to_width(&format!("{marker}{label}{value}"), width);
    Line::styled(
        text,
        if focused {
            theme.selection.focused
        } else {
            theme.text.primary
        },
    )
}

/// What the pane says while focus stands on the row adding a host.
fn add_host_lines(tab: &IntegrationsSettings, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = wrapped(ADD_HOST_ABOUT, width, theme.text.subdued);
    if let Some(failure) = tab.read_failure() {
        lines.push(Line::default());
        lines.extend(wrapped(&failure, width, theme.feedback.error));
    }
    lines
}

/// The subview stepped into, beneath the way back.
fn sheet_lines(
    tab: &IntegrationsSettings,
    sheet: &IntegrationsSheet,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::styled(
            truncate_to_width(&sheet.breadcrumb(), width),
            theme.text.subdued,
        ),
        Line::default(),
    ];
    match sheet {
        IntegrationsSheet::Token(token) => lines.extend(token_lines(tab, token, width, theme)),
        IntegrationsSheet::AddHost(add) => {
            lines.push(field_line("Host", &add.draft, true, width, theme));
            if let Some(refusal) = add.refusal.as_deref().or(add.failure.as_deref()) {
                lines.extend(wrapped(refusal, width, theme.feedback.error));
            } else if add.adding.is_some() {
                lines.push(Line::styled("Adding…", theme.text.subdued));
            }
            lines.push(Line::default());
            lines.extend(wrapped(ADD_HOST_ABOUT, width, theme.text.subdued));
        }
        IntegrationsSheet::PreferredUser(user) => {
            lines.push(field_line("Account", &user.draft, true, width, theme));
            if let Some(failure) = &user.failure {
                lines.extend(wrapped(failure, width, theme.feedback.error));
            } else if user.saving {
                lines.push(Line::styled(SAVING, theme.text.subdued));
            }
            lines.push(Line::default());
            lines.extend(wrapped(
                "The account gh is asked for a token of, where it's signed in to this host as \
                 more than one. Leave it empty for gh's active account.",
                width,
                theme.text.subdued,
            ));
        }
        IntegrationsSheet::SshAliases(aliases) => {
            let said = aliases
                .refusal
                .as_ref()
                .map(|refusal| refusal.reason.as_str())
                .or(aliases.failure.as_deref());
            if let Some(said) = said {
                lines.extend(wrapped(said, width, theme.feedback.error));
            } else if aliases.saving {
                lines.push(Line::styled(SAVING, theme.text.subdued));
            }
            lines.extend(wrapped(
                "The SSH host aliases a remote may name this host by, as your SSH config's Host \
                 entries name them.",
                width,
                theme.text.subdued,
            ));
        }
    }
    lines
}

/// A field of a subview: its label, what is typed, and a caret where it
/// holds the keys.
fn field_line(
    label: &str,
    text: &str,
    focused: bool,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let marker = if focused { "› " } else { "  " };
    let caret = if focused { "▏" } else { "" };
    Line::from(vec![
        Span::styled(format!("{marker}{label}  "), theme.text.subdued),
        Span::styled(
            truncate_to_width(
                &format!("{text}{caret}"),
                width.saturating_sub(marker.width() + label.width() + 2),
            ),
            if focused {
                theme.selection.focused
            } else {
                theme.text.primary
            },
        ),
    ])
}

fn token_lines(
    tab: &IntegrationsSettings,
    sheet: &TokenSheet,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = vec![field_line(
        "Token",
        &sheet.draft.masked(),
        sheet.focus == TokenFocus::Input,
        width,
        theme,
    )];
    match &sheet.check {
        TokenCheck::Unchecked => {}
        TokenCheck::Checking { .. } => {
            lines.push(Line::styled("Checking the token…", theme.text.subdued))
        }
        TokenCheck::Valid { login } => lines.extend(wrapped(
            &if sheet.saving {
                format!("Signed in as @{login} — saving…")
            } else {
                format!("Signed in as @{login} — press Enter to save it")
            },
            width,
            theme.feedback.success,
        )),
        TokenCheck::Invalid { message } => {
            lines.extend(wrapped(message, width, theme.feedback.error));
        }
    }
    if let Some(failure) = &sheet.failure {
        lines.extend(wrapped(failure, width, theme.feedback.error));
    }
    lines.push(Line::default());
    lines.extend(wrapped(TOKEN_SCOPES, width, theme.text.subdued));
    if tab.offers_token_removal() {
        lines.push(Line::default());
        let focused = sheet.focus == TokenFocus::Remove;
        let marker = if focused { "› " } else { "  " };
        let value = if sheet.removing {
            "Removing…"
        } else if sheet.remove_armed {
            "Enter to confirm"
        } else {
            ""
        };
        let label = format!("{:<ITEM_LABEL_WIDTH$}", "Remove saved token");
        lines.push(Line::styled(
            truncate_to_width(&format!("{marker}{label}{value}"), width),
            if focused {
                theme.selection.focused
            } else {
                theme.text.primary
            },
        ));
    }
    lines
}

/// The controls the tab teaches at its foot, given up from the last but the
/// way out where the box is too narrow for all of them.
fn footer(tab: &IntegrationsSettings, width: usize, theme: &Theme) -> Line<'static> {
    let mut hints: Vec<String> = Vec::new();
    let way_out = match tab.level() {
        IntegrationsLevel::Sheet => {
            match tab.sheet() {
                Some(IntegrationsSheet::Token(sheet)) => {
                    match sheet.focus {
                        TokenFocus::Input => hints.push(format!("Enter {}", sheet.submit_label())),
                        TokenFocus::Remove => hints.push("Enter remove".to_owned()),
                    }
                    if tab.offers_token_removal() {
                        hints.push("Tab switch".to_owned());
                    }
                }
                Some(IntegrationsSheet::AddHost(_)) => hints.push("Enter add".to_owned()),
                Some(IntegrationsSheet::PreferredUser(_)) => hints.push("Enter save".to_owned()),
                Some(IntegrationsSheet::SshAliases(_)) | None => {}
            }
            "Esc back"
        }
        IntegrationsLevel::Host => {
            hints.extend(["Enter do", "Space on/off", "r re-check"].map(str::to_owned));
            "Esc back"
        }
        IntegrationsLevel::Hosts => {
            hints.push(match tab.selection() {
                IntegrationsRow::Host(host) => format!("Enter {host}"),
                IntegrationsRow::AddHost => "Enter add".to_owned(),
            });
            if tab.selected_host().is_some() {
                hints.extend(["Space on/off", "r re-check"].map(str::to_owned));
            }
            hints.push("Left/Right tabs".to_owned());
            "Esc close"
        }
    };
    hints.push(way_out.to_owned());
    while hints.len() > 1 && hints.join(SETTINGS_HINT_GAP).width() > width {
        hints.remove(hints.len() - 2);
    }
    Line::styled(
        truncate_to_width(&hints.join(SETTINGS_HINT_GAP), width),
        theme.text.subdued,
    )
}
