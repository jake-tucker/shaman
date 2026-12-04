//! Visually distinct floating bottom switcher bar for the TUI update prototype.
//!
//! Deliberately high-contrast (magenta/yellow prototype chrome) so it is unmistakably NOT part of
//! the Shaman UI being evaluated, per `prototype/UI.md`.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

use super::shared::{ClickAction, MainView, ProtoOutlook, ProtoState, truncate};

/// Height reserved at the bottom of the terminal for the floating prototype switcher bar.
pub(super) const SWITCHER_HEIGHT: u16 = 2;

pub(super) fn render(frame: &mut Frame<'_>, state: &mut ProtoState, bar_area: Rect) {
    let bg = Style::default().bg(Color::Rgb(36, 20, 48)).fg(Color::Rgb(235, 226, 245));
    let badge = Style::default()
        .bg(Color::Rgb(168, 85, 247))
        .fg(Color::Black)
        .add_modifier(Modifier::BOLD);
    let arrow = Style::default()
        .bg(Color::Rgb(68, 42, 92))
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);
    let active = Style::default()
        .bg(Color::Rgb(88, 52, 120))
        .fg(Color::Rgb(254, 240, 138))
        .add_modifier(Modifier::BOLD);
    let pill = Style::default()
        .bg(Color::Rgb(54, 34, 72))
        .fg(Color::Rgb(220, 210, 235));
    let hint = Style::default().bg(Color::Rgb(24, 14, 34)).fg(Color::Rgb(185, 170, 205));

    let row1 = Rect::new(bar_area.x, bar_area.y, bar_area.width, 1);
    let row2 = Rect::new(bar_area.x, bar_area.y + 1, bar_area.width, 1);

    let variant_label = state.variant.label();
    let scenario_label = state.scenario.label();
    let view_label = match state.view {
        MainView::Session => "Session",
        MainView::Landing => "Landing",
    };
    let outlook_label = match state.outlook {
        ProtoOutlook::Local => "Local",
        ProtoOutlook::Remote(r) => r,
    };
    let working_sessions = state.working_sessions;
    let os_label = state.os_target.label();
    let theme_label = state.theme_preset.label();

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = row1.x;

    let mut push_hit = |text: String, style: Style, action: Option<ClickAction>| {
        let w = text.width() as u16;
        if x < row1.right() {
            if let Some(act) = action {
                let avail = row1.right().saturating_sub(x);
                state.record_hit(Rect::new(x, row1.y, w.min(avail), 1), act);
            }
            spans.push(Span::styled(text, style));
            x = x.saturating_add(w);
        }
    };

    push_hit(" PROTOTYPE ".to_owned(), badge, None);
    push_hit(" ".to_owned(), bg, None);
    push_hit(" ◄ ".to_owned(), arrow, Some(ClickAction::VariantPrev));
    push_hit(format!(" {variant_label} "), active, Some(ClickAction::VariantNext));
    push_hit(" ► ".to_owned(), arrow, Some(ClickAction::VariantNext));
    push_hit(" ".to_owned(), bg, None);
    push_hit(
        format!(" State: {scenario_label} "),
        pill,
        Some(ClickAction::ScenarioNext),
    );
    push_hit(" ".to_owned(), bg, None);
    push_hit(format!(" {view_label} "), pill, Some(ClickAction::ToggleView));
    push_hit(" ".to_owned(), bg, None);
    push_hit(
        format!(" {outlook_label} "),
        pill,
        Some(ClickAction::ToggleOutlook),
    );
    push_hit(" ".to_owned(), bg, None);
    push_hit(
        format!(" Working:{working_sessions} "),
        pill,
        Some(ClickAction::CycleWorking),
    );
    push_hit(" ".to_owned(), bg, None);
    push_hit(format!(" {os_label} "), pill, Some(ClickAction::CycleOs));
    push_hit(" ".to_owned(), bg, None);
    push_hit(format!(" {theme_label} "), pill, Some(ClickAction::CycleTheme));
    push_hit(" ".to_owned(), bg, None);
    push_hit(" /update ".to_owned(), arrow, Some(ClickAction::OpenUpdate));
    push_hit(" ".to_owned(), bg, None);
    push_hit(" /settings ".to_owned(), pill, Some(ClickAction::OpenSettings));

    if x < row1.right() {
        spans.push(Span::styled(
            " ".repeat(usize::from(row1.right().saturating_sub(x))),
            bg,
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(bg), row1);

    let help = format!(
        " ←/→ or 1-3 or [/]: variant · n/p: scenario · /: slash cmd · u: /update · g: /settings · v: view · o: outlook · w: working · k: OS · b: sidebar · t: theme · r: reset · q: quit"
    );
    frame.render_widget(
        Paragraph::new(Line::styled(
            truncate(&help, usize::from(row2.width)),
            hint,
        ))
        .style(hint),
        row2,
    );
}
