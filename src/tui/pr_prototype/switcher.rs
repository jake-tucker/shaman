//! Visually distinct floating bottom switcher bar for the TUI Session PR prototype (#1063).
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

use super::{
    shared::truncate,
    state::{ClickAction, ProtoState},
};

pub(super) const SWITCHER_HEIGHT: u16 = 2;

pub(super) fn render(frame: &mut Frame<'_>, state: &mut ProtoState, bar_area: Rect) {
    let bg = Style::default()
        .bg(Color::Rgb(36, 20, 48))
        .fg(Color::Rgb(235, 226, 245));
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
    let hint = Style::default()
        .bg(Color::Rgb(24, 14, 34))
        .fg(Color::Rgb(185, 170, 205));
    let toast_style = Style::default()
        .bg(Color::Rgb(58, 42, 18))
        .fg(Color::Rgb(254, 240, 138))
        .add_modifier(Modifier::BOLD);

    let row1 = Rect::new(bar_area.x, bar_area.y, bar_area.width, 1);
    let row2 = Rect::new(bar_area.x, bar_area.y + 1, bar_area.width, 1);

    let variant_label = state.variant.label();
    let density_label = state.density.label();
    let scenario_label = state.scenario.label();
    let width_label = state.width_sim.label();
    let theme_label = state.theme_preset.label();
    let focus_label = state.focus.label();
    let toast_msg = state.toast.as_ref().map(|(m, _)| m.clone());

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
    push_hit(
        format!(" {variant_label} "),
        active,
        Some(ClickAction::VariantNext),
    );
    push_hit(" ► ".to_owned(), arrow, Some(ClickAction::VariantNext));
    push_hit(" ".to_owned(), bg, None);
    push_hit(
        format!(" Row:{density_label} "),
        pill,
        Some(ClickAction::DensityNext),
    );
    push_hit(" ".to_owned(), bg, None);
    push_hit(
        format!(" {scenario_label} "),
        pill,
        Some(ClickAction::ScenarioNext),
    );
    push_hit(" ".to_owned(), bg, None);
    push_hit(
        format!(" Width:{width_label} "),
        pill,
        Some(ClickAction::WidthNext),
    );
    push_hit(" ".to_owned(), bg, None);
    push_hit(
        format!(" {theme_label} "),
        pill,
        Some(ClickAction::ThemeNext),
    );
    push_hit(" ".to_owned(), bg, None);
    push_hit(format!(" Focus:{focus_label} "), pill, None);
    push_hit(" ".to_owned(), bg, None);
    push_hit(" ? Help ".to_owned(), arrow, Some(ClickAction::ToggleHelp));

    if let Some(msg) = toast_msg {
        push_hit(" ".to_owned(), bg, None);
        push_hit(format!(" {msg} "), toast_style, None);
    }

    if x < row1.right() {
        spans.push(Span::styled(
            " ".repeat(usize::from(row1.right().saturating_sub(x))),
            bg,
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(bg), row1);

    let leader_cue = if state.leader_pending {
        " [Ctrl+X … c: git · k: links · w: worktree · a: aside] "
    } else {
        ""
    };
    let help = format!(
        "{leader_cue}F2/F3 or Alt+←/→: variant · F4: row density ({density_label}) · F5: width ({width_label}) · F6: scenario · F7: theme · Ctrl+X C: git · Ctrl+X K: links · Ctrl+X W: worktree · Ctrl+X A: aside · Ctrl+B: sidebar · Ctrl+C: quit"
    );
    frame.render_widget(
        Paragraph::new(Line::styled(truncate(&help, usize::from(row2.width)), hint)).style(hint),
        row2,
    );
}
