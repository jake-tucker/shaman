//! The Issues browser, drawn from the shared [`IssuesBrowser`] in the place
//! of the Sidebar, the main view and the Aside: the inbox, the reader and the
//! inspector side by side, and the sheet standing over them. Every part
//! records what it drew that a pointer may act on, so a press resolves
//! against the frame the reader saw.
//!
//! What an issue says was made plain as the model took it in; the names its
//! tracker keeps — labels, logins, states, scopes — are made plain here, where
//! they are shown.

use std::{borrow::Cow, collections::HashMap, rc::Rc};

use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Block,
};
use shaman_client_model::{
    forge_guidance::{Guidance, GuidanceAction},
    issues::{
        ChoicesSheet, CreateField, CreateSheet, CreateStep, InboxStanding, InspectorItem,
        IssueChange, IssueReading, IssueStanding, IssuesBrowser, IssuesFocus, IssuesSheet,
        LINK_TO_SESSION, PickerKind, READING, READING_ISSUE, START_A_SESSION, TemplateRow,
        TextField, ThreadItem, event_words, guidance_words, plain::drawn, plain::drawn_lines,
        plain::web_url, reaction_glyph, tracker_name,
    },
    sidebar::words::compact_age,
};
use unicode_width::UnicodeWidthStr;

use super::{centered_rect, clear_over, feedback_style, titled_overlay_block};
use crate::{
    protocol::{
        IssueCommentAudience, IssueLinkSource, IssueReactionGroup, IssueState, IssueStateCategory,
        Outlook, PullRequestState, SessionTimestamp,
    },
    theme::Theme,
    tui::{
        event_loop::frame_backend::register_hyperlink,
        issues::{INBOX_ROW_HEIGHT, IssuesKey, IssuesTarget, first_shown},
        markdown,
        selection::{SelectionFrame, SelectionSurface},
        side_column::SideColumn,
        slots::truncate_to_width,
        state::{ComposerMode, TuiState},
        text_layout::{StyledLayout, StyledLine, TextLayout, draw_row},
        transcript::hyperlink_ranges,
        wrapped_text::WrappedText,
    },
};

/// What joins the facts of one line.
const DOT: &str = " · ";
/// The most rows what could not be read takes above the reader.
const MOST_BANNER_ROWS: usize = 4;
/// The widest a sheet stands.
const SHEET_WIDTH: u16 = 76;

/// The lines of one body laid out as Markdown.
type RenderedBody = Rc<Vec<StyledLine>>;

/// Bodies laid out as Markdown, for the width and Theme they were drawn at:
/// those the last frame's issue holds, and no others.
#[derive(Clone, Debug, Default)]
pub(in crate::tui) struct RenderedBodies {
    theme: Option<Theme>,
    /// By the width each is laid out at, a comment's standing in from a
    /// body's, with whether the frame being drawn has read it.
    bodies: HashMap<(u16, String), (bool, RenderedBody)>,
}

impl RenderedBodies {
    fn body(&mut self, body: &str, theme: &Theme, width: u16) -> RenderedBody {
        if self.theme != Some(*theme) {
            self.bodies.clear();
            self.theme = Some(*theme);
        }
        let (read, lines) = self
            .bodies
            .entry((width, body.to_owned()))
            .or_insert_with(|| {
                let mut lines = markdown::render_issue(body, theme, width);
                for span in lines.iter_mut().flat_map(|line| &mut line.spans) {
                    if let Cow::Owned(content) = drawn(&span.content) {
                        span.content = content;
                    }
                }
                (true, Rc::new(lines))
            });
        *read = true;
        Rc::clone(lines)
    }

    /// Lets go of what the frame just drawn did not read.
    fn keep_read(&mut self) {
        self.bodies
            .retain(|_, (read, _)| std::mem::replace(read, false));
    }
}

/// One drawn row, and the columns of it a pointer may act on.
#[derive(Clone, Debug, Default)]
struct Row {
    line: Line<'static>,
    targets: Vec<(usize, usize, IssuesTarget)>,
    /// The web pages its columns link to.
    links: Vec<(usize, usize, String)>,
}

impl Row {
    fn styled(text: impl AsRef<str>, style: Style) -> Self {
        Self {
            line: Line::styled(drawn(text.as_ref()).into_owned(), style),
            ..Self::default()
        }
    }

    /// The row, all of it acting as `target`.
    fn acting(mut self, target: IssuesTarget) -> Self {
        self.targets = vec![(0, usize::MAX, target)];
        self
    }
}

/// One piece of a line, and what pressing it does.
struct Chip {
    text: String,
    style: Style,
    target: Option<IssuesTarget>,
}

fn chip(text: impl AsRef<str>, style: Style) -> Chip {
    Chip {
        text: drawn(text.as_ref()).into_owned(),
        style,
        target: None,
    }
}

impl Chip {
    fn acting(mut self, target: IssuesTarget) -> Self {
        self.target = Some(target);
        self
    }
}

/// `chips` laid out left to right with `between` them, a chip that does not
/// fit beginning the next row.
fn chip_rows(chips: Vec<Chip>, between: &str, style: Style, width: usize) -> Vec<Row> {
    let mut rows = vec![Row::default()];
    let mut column = 0;
    for chip in chips {
        let text = truncate_to_width(&chip.text, width);
        let wide = text.width();
        if column > 0 && column + between.width() + wide > width {
            rows.push(Row::default());
            column = 0;
        }
        let row = rows.last_mut().expect("a row is always begun");
        if column > 0 {
            row.line.push_span(Span::styled(between.to_owned(), style));
            column += between.width();
        }
        row.line.push_span(Span::styled(text, chip.style));
        if let Some(target) = chip.target {
            row.targets.push((column, column + wide, target));
        }
        column += wide;
    }
    rows
}

/// `text` wrapped over rows of `width`, each acting as `target` where one is
/// named.
fn wrapped(text: &str, style: Style, width: usize, target: Option<&IssuesTarget>) -> Vec<Row> {
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    WrappedText::new(&drawn_lines(text), "", width)
        .lines(style)
        .map(|line| Row {
            line,
            targets: target
                .map(|target| (0, usize::MAX, target.clone()))
                .into_iter()
                .collect(),
            links: Vec::new(),
        })
        .collect()
}

/// `lines` of Markdown wrapped over rows of `width`, behind `lead`.
fn prose(lines: &[StyledLine], lead: &str, lead_style: Style, width: usize) -> Vec<Row> {
    let room = u16::try_from(width.saturating_sub(lead.width())).unwrap_or(u16::MAX);
    let mut rows = Vec::new();
    for line in lines {
        for drawn in StyledLayout::new(line, room).rows() {
            let links = hyperlink_ranges(line, drawn, 0, usize::from(room))
                .into_iter()
                .map(|link| {
                    let from = lead.width() + link.column;
                    (from, from + link.width, link.target)
                })
                .collect();
            let mut spans = vec![Span::styled(lead.to_owned(), lead_style)];
            spans.extend(drawn.line.spans.iter().cloned());
            rows.push(Row {
                line: Line::from(spans),
                targets: Vec::new(),
                links,
            });
        }
    }
    rows
}

/// `line` with every character that acts on a terminal, reorders the text
/// around it or draws nothing taken out: what each row passes through on its
/// way to a cell, whoever wrote what is in it. What is laid out to columns
/// was cleaned before it was, so this moves none of it.
fn cleaned(line: &Line<'static>) -> Line<'static> {
    let mut cleaned = line.clone();
    for span in &mut cleaned.spans {
        if let Cow::Owned(content) = drawn(&span.content) {
            span.content = content.into();
        }
    }
    cleaned
}

/// Draws `rows` from the top of `area`, recording what they may be pressed
/// for. Nothing of the browser's reaches a cell but through here, so nothing
/// an issue, its tracker or its Server says reaches the terminal as anything
/// but words.
fn draw(frame: &mut Frame<'_>, state: &TuiState, area: Rect, rows: &[Row]) {
    let surface = &state.issues;
    let cells = |y: u16, from: usize, to: usize| {
        let left = area
            .x
            .saturating_add(u16::try_from(from).unwrap_or(u16::MAX))
            .min(area.right());
        let right = area
            .x
            .saturating_add(u16::try_from(to).unwrap_or(u16::MAX))
            .min(area.right());
        Rect::new(left, y, right - left, 1)
    };
    for (place, row) in rows.iter().take(usize::from(area.height)).enumerate() {
        let y = area.y + u16::try_from(place).unwrap_or(u16::MAX);
        draw_row(
            frame.buffer_mut(),
            area.x,
            y,
            area.width,
            &cleaned(&row.line),
        );
        for (from, to, url) in &row.links {
            let drawn = cells(y, *from, *to);
            register_hyperlink(frame.buffer_mut(), drawn.x, y, drawn.width, url);
            surface
                .targets
                .record(drawn, IssuesTarget::Link(url.clone()));
            surface.links.borrow_mut().push(url.clone());
        }
        for (from, to, target) in &row.targets {
            surface.targets.record(cells(y, *from, *to), target.clone());
        }
    }
}

/// Draws the browser across `area`, answering where a sheet, or anything
/// opened over the browser, stands.
pub(in crate::tui) fn render_issues(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    theme: &Theme,
) {
    let browser = state.model.issues();
    let columns = state.issues.columns(area);
    // The sheet's own places are recorded first, since it stands over the
    // rest and a press on it is its alone.
    if browser.sheet().is_some() {
        let sheet = sheet_area(browser, area);
        let drawn = render_sheet_rows(state, browser, sheet, theme);
        render_parts(frame, state, browser, &columns, theme);
        state.issues.targets.forget();
        draw_sheet(frame, state, sheet, drawn, theme);
    } else {
        render_parts(frame, state, browser, &columns, theme);
    }
    record_selection(frame, state, &columns, browser);
}

/// Records the text a selection may mark: the part that holds the keys, or
/// the sheet's.
fn record_selection(
    frame: &mut Frame<'_>,
    state: &TuiState,
    columns: &super::side_column::FrameColumns,
    browser: &IssuesBrowser,
) {
    if browser.sheet().is_some() {
        return;
    }
    let mut frames = state.selection_frames.borrow_mut();
    frames.clear();
    for part in [columns.left, Some(columns.main), columns.right]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
    {
        frames.push(SelectionFrame::painted(
            SelectionSurface::Issues,
            frame.buffer_mut(),
            part,
        ));
    }
}

fn render_parts(
    frame: &mut Frame<'_>,
    state: &TuiState,
    browser: &IssuesBrowser,
    columns: &super::side_column::FrameColumns,
    theme: &Theme,
) {
    if state.issues.is_single() && !browser.is_drilled() {
        render_inbox(frame, state, browser, columns.main, theme);
        return;
    }
    if let Some(area) = columns.left {
        let inner = render_column(
            frame,
            area,
            &state.issues.inbox,
            state.issues.focus(browser) == IssuesFocus::Inbox,
            theme,
        );
        render_inbox(frame, state, browser, inner, theme);
        state
            .issues
            .targets
            .record(area, IssuesTarget::Part(IssuesFocus::Inbox));
    }
    if let Some(area) = columns.right {
        let inner = render_column(
            frame,
            area,
            &state.issues.inspector,
            state.issues.focus(browser) == IssuesFocus::Inspector,
            theme,
        );
        render_inspector(frame, state, browser, inner, theme);
        state
            .issues
            .targets
            .record(area, IssuesTarget::Part(IssuesFocus::Inspector));
    }
    render_main(frame, state, browser, columns, theme);
    state.issues.rendered.borrow_mut().keep_read();
    state
        .issues
        .targets
        .record(columns.main, IssuesTarget::Part(IssuesFocus::Reader));
}

/// Draws a column's rule, lit while the column holds the keys, answering the
/// room inside it.
fn render_column(
    frame: &mut Frame<'_>,
    area: Rect,
    column: &SideColumn,
    focused: bool,
    theme: &Theme,
) -> Rect {
    let block = Block::default()
        .borders(column.side().rule())
        .border_style(if focused {
            theme.accent.primary
        } else {
            theme.border.subdued
        });
    let inner = block.inner(area);
    frame.render_widget(block, area);
    Rect {
        x: inner.x.saturating_add(1),
        width: inner.width.saturating_sub(2),
        ..inner
    }
}

const fn state_glyph(category: IssueStateCategory) -> &'static str {
    match category {
        IssueStateCategory::Open => "●",
        IssueStateCategory::Closed => "✓",
        IssueStateCategory::Unknown => "○",
    }
}

const fn state_style(category: IssueStateCategory, theme: &Theme) -> Style {
    match category {
        IssueStateCategory::Open => theme.feedback.success,
        IssueStateCategory::Closed | IssueStateCategory::Unknown => theme.text.subdued,
    }
}

/// How `state` reads: its tracker's name for it, and why it was closed where
/// the name does not say.
fn state_words(state: &IssueState) -> String {
    let name = state.name.trim();
    match state
        .close_reason
        .as_deref()
        .map(|reason| reason.to_lowercase().replace('_', " "))
        .filter(|reason| !reason.is_empty() && *reason != name.to_lowercase())
    {
        Some(reason) => format!("{name} as {reason}"),
        None => name.to_owned(),
    }
}

fn age(at: SessionTimestamp, now: SessionTimestamp) -> String {
    compact_age(at, now.0).to_string()
}

const fn bold(style: Style) -> Style {
    style.add_modifier(Modifier::BOLD)
}

fn render_inbox(
    frame: &mut Frame<'_>,
    state: &TuiState,
    browser: &IssuesBrowser,
    area: Rect,
    theme: &Theme,
) {
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let mut head = vec![inbox_head(width, theme)];
    head.push(search_row(browser, width, theme));
    let (view, changed) = browser.view_label();
    let filters = match browser.filter().active() {
        0 => "Filters".to_owned(),
        active => format!("Filters({active})"),
    };
    head.extend(chip_rows(
        vec![
            chip(
                format!("{view}{} ▾", if changed { "*" } else { "" }),
                theme.accent.primary,
            )
            .acting(IssuesTarget::Views),
            chip(browser.scope().label(), theme.text.primary).acting(IssuesTarget::Origin),
            chip(filters, theme.text.subdued).acting(IssuesTarget::Filters),
        ],
        DOT,
        theme.text.subdued,
        width,
    ));
    head.push(Row::styled("─".repeat(width), theme.border.subdued));
    if browser.is_searching() {
        place_caret_in_search(frame, state, browser, area, width);
    }
    draw(frame, state, area, &head);
    let used = u16::try_from(head.len()).unwrap_or(u16::MAX);
    let list = Rect {
        y: area.y.saturating_add(used).min(area.bottom()),
        height: area.height.saturating_sub(used),
        ..area
    };
    render_rows(frame, state, browser, list, theme);
}

fn inbox_head(width: usize, theme: &Theme) -> Row {
    const BACK: &str = "← Sessions";
    const NEW: &str = "[+]";
    let refresh_hint = IssuesKey::Refresh.hint();
    let acts = refresh_hint.width() + 1 + NEW.width();
    let gap = width.saturating_sub(BACK.width() + acts).max(1);
    let refresh = BACK.width() + gap;
    Row {
        line: Line::from(vec![
            Span::styled(BACK, bold(theme.accent.primary)),
            Span::raw(" ".repeat(gap)),
            Span::styled(refresh_hint.clone(), theme.text.subdued),
            Span::raw(" "),
            Span::styled(NEW, theme.accent.primary),
        ]),
        targets: vec![
            (0, BACK.width(), IssuesTarget::Back),
            (
                refresh,
                refresh + refresh_hint.width(),
                IssuesTarget::Act(IssuesKey::Refresh),
            ),
            (
                refresh + refresh_hint.width() + 1,
                width,
                IssuesTarget::Act(IssuesKey::New),
            ),
        ],
        links: Vec::new(),
    }
}

fn search_row(browser: &IssuesBrowser, width: usize, theme: &Theme) -> Row {
    let words = browser.search();
    let (text, style) = if words.is_empty() && !browser.is_searching() {
        (
            "/ Search issues or paste a link".to_owned(),
            theme.text.subdued,
        )
    } else {
        (
            format!("/ {}", tail(words, width.saturating_sub(3))),
            theme.text.primary,
        )
    };
    Row::styled(truncate_to_width(&text, width), style).acting(IssuesTarget::Search)
}

/// The end of `text` that fits `width`, so what is typed last is seen.
fn tail(text: &str, width: usize) -> &str {
    let mut from = 0;
    while text[from..].width() > width {
        from += text[from..].chars().next().map_or(1, char::len_utf8);
    }
    &text[from..]
}

/// Puts the caret in the search line, which shows its end alone once it is
/// longer than its row.
fn place_caret_in_search(
    frame: &mut Frame<'_>,
    state: &TuiState,
    browser: &IssuesBrowser,
    area: Rect,
    width: usize,
) {
    let text = browser.search();
    let shown = tail(text, width.saturating_sub(3));
    let hidden = text.len() - shown.len();
    let at = state.issues.caret_in(TextField::Search, text).max(hidden);
    let column = "/ ".width() + text[hidden..at].width();
    place_caret(
        frame,
        state,
        Position::new(
            area.x + u16::try_from(column).unwrap_or(0),
            area.y.saturating_add(1),
        ),
    );
}

/// Shows the caret at `position`, where nothing stands over the browser.
fn place_caret(frame: &mut Frame<'_>, state: &TuiState, position: Position) {
    if state.issues_hold_keys() {
        frame.set_cursor_position(position);
        state.caret.place(position);
    }
}

fn render_rows(
    frame: &mut Frame<'_>,
    state: &TuiState,
    browser: &IssuesBrowser,
    area: Rect,
    theme: &Theme,
) {
    let width = usize::from(area.width);
    let rows = browser.rows();
    if rows.is_empty() {
        let (words, style) = match browser.standing() {
            InboxStanding::Reading => ("Reading issues…", theme.text.subdued),
            InboxStanding::Blocked => ("No issues could be read", theme.text.subdued),
            InboxStanding::Empty(words) => (words, theme.text.subdued),
            InboxStanding::Rows => return,
        };
        draw(frame, state, area, &wrapped(words, style, width, None));
        return;
    }
    let foot = if browser.is_reading_more() {
        Some(Row::styled("Reading more issues…", theme.text.subdued))
    } else if browser.offers_more() {
        Some(
            Row::styled(
                format!("{} Load more issues…", IssuesKey::LoadMore.hint()),
                theme.accent.primary,
            )
            .acting(IssuesTarget::LoadMore),
        )
    } else {
        None
    };
    let height = usize::from(area.height).saturating_sub(usize::from(foot.is_some()));
    let room = height / INBOX_ROW_HEIGHT;
    let selected = rows.iter().position(|row| row.selected);
    let first = first_shown(state.issues.first_row.get(), selected, rows.len(), room);
    state.issues.first_row.set(first);
    let held = state.issues.focus(browser) == IssuesFocus::Inbox;
    let mut lines = Vec::new();
    for row in rows.iter().skip(first).take(room.max(1)) {
        let summary = &row.summary;
        let style = if row.selected {
            bold(if held {
                theme.accent.primary
            } else {
                theme.text.primary
            })
        } else {
            theme.text.primary
        };
        let mut spans = vec![
            Span::styled(if row.selected { "›" } else { " " }, theme.accent.primary),
            Span::styled(
                state_glyph(summary.state.category),
                state_style(summary.state.category, theme),
            ),
            Span::styled(format!(" {}", summary.display_key), style),
        ];
        // The age and what marks the row off the rest stand whatever the
        // Workspace's name leaves them.
        let mut marks = String::new();
        if let Some(remote) = row.at.origin.remote_name() {
            marks.push_str(&format!(" [{}]", drawn(remote)));
        }
        if !summary.writable {
            marks.push_str(" read-only");
        }
        let aged = format!("{DOT}{}", age(summary.updated_at, browser.now()));
        let taken = 2 + spans[2].width() + 1 + marks.width() + aged.width();
        spans.push(Span::styled(
            format!(
                " {}",
                truncate_to_width(&drawn(&row.place), width.saturating_sub(taken))
            ),
            theme.text.subdued,
        ));
        spans.push(Span::styled(marks, theme.accent.primary));
        spans.push(Span::styled(aged, theme.text.subdued));
        let target = IssuesTarget::Issue(row.at.clone());
        lines.push(
            Row {
                line: Line::from(spans),
                ..Row::default()
            }
            .acting(target.clone()),
        );
        lines.push(
            Row::styled(
                format!(
                    "   {}",
                    truncate_to_width(&summary.title, width.saturating_sub(3))
                ),
                style,
            )
            .acting(target),
        );
    }
    lines.extend(foot);
    draw(frame, state, area, &lines);
}

fn render_main(
    frame: &mut Frame<'_>,
    state: &TuiState,
    browser: &IssuesBrowser,
    columns: &super::side_column::FrameColumns,
    theme: &Theme,
) {
    let area = Rect {
        x: columns.main.x.saturating_add(1),
        width: columns.main.width.saturating_sub(2),
        ..columns.main
    };
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let mut head = Vec::new();
    if columns.left.is_none() {
        let (back, target) = if state.issues.is_single() {
            ("← Inbox (Esc)", IssuesTarget::Inbox)
        } else {
            ("← Sessions (Esc)", IssuesTarget::Back)
        };
        head.extend(chip_rows(
            vec![
                chip(back, bold(theme.accent.primary)).acting(target),
                chip(
                    format!("{} New issue", IssuesKey::New.hint()),
                    theme.text.subdued,
                )
                .acting(IssuesTarget::Act(IssuesKey::New)),
                chip("[v] Views", theme.text.subdued).acting(IssuesTarget::Views),
                chip("[f] Filters", theme.text.subdued).acting(IssuesTarget::Filters),
            ],
            "   ",
            theme.text.subdued,
            width,
        ));
    }
    let blocked = browser.standing() == InboxStanding::Blocked && browser.reading().is_none();
    if !blocked {
        let mut banners = Vec::new();
        for banner in browser.banners() {
            banners.extend(guidance_rows(state, &banner.guidance, width, theme));
        }
        banners.truncate(MOST_BANNER_ROWS);
        head.extend(banners);
    }
    let foot = if matches!(state.model.composer_mode(), ComposerMode::Leader) {
        Row::styled(
            truncate_to_width(
                "Ctrl+X … b inbox · a inspector · i sessions · Esc cancel",
                width,
            ),
            theme.accent.primary,
        )
    } else {
        foot_row(state, browser, width, theme)
    };
    let body = Rect {
        y: area
            .y
            .saturating_add(u16::try_from(head.len()).unwrap_or(u16::MAX))
            .min(area.bottom()),
        height: area
            .height
            .saturating_sub(u16::try_from(head.len() + 1).unwrap_or(u16::MAX)),
        ..area
    };
    draw(frame, state, area, &head);
    draw(
        frame,
        state,
        Rect {
            y: area.bottom().saturating_sub(1),
            height: 1,
            ..area
        },
        &[foot],
    );
    let Some(reading) = browser.reading() else {
        let rows = if blocked {
            browser
                .banners()
                .iter()
                .flat_map(|banner| guidance_rows(state, &banner.guidance, width, theme))
                .collect()
        } else {
            let words = match browser.standing() {
                InboxStanding::Reading => "Reading issues…",
                InboxStanding::Empty(words) => words,
                _ => "Select an issue to read it",
            };
            wrapped(words, theme.text.subdued, width, None)
        };
        draw(frame, state, body, &rows);
        return;
    };
    let rows = reader_rows(
        state,
        browser,
        &reading,
        columns.right.is_none(),
        width,
        theme,
    );
    let surface = &state.issues;
    if surface.scrolled.borrow().as_ref() != Some(&reading.at) {
        surface.scroll.set(0);
        *surface.scrolled.borrow_mut() = Some(reading.at.clone());
    }
    let room = usize::from(body.height);
    let furthest = rows.len().saturating_sub(room);
    surface.furthest.set(furthest);
    surface.page.set(room);
    let first = surface.scroll.get().min(furthest);
    surface.scroll.set(first);
    draw(frame, state, body, &rows[first..]);
}

/// The last line: what the last act came to, or the keys that act here.
fn foot_row(state: &TuiState, browser: &IssuesBrowser, width: usize, theme: &Theme) -> Row {
    if let Some(notice) = browser.notice() {
        return Row::styled(
            truncate_to_width(&notice.text, width),
            feedback_style(notice.role, theme),
        );
    }
    let keys = match state.issues.focus(browser) {
        IssuesFocus::Inbox if browser.is_searching() => "Enter search · Esc clear",
        IssuesFocus::Inbox => "j/k move · Enter read · / search · [ ] view · Tab next part",
        IssuesFocus::Reader if state.issues.is_single() => {
            "j/k scroll · t timeline · g open link · Esc inbox"
        }
        IssuesFocus::Reader => "j/k scroll · t timeline · g open link · h inbox · Esc sessions",
        IssuesFocus::Inspector => "j/k move · Enter open · x unlink · h inbox · Esc sessions",
    };
    Row::styled(truncate_to_width(keys, width), theme.text.subdued)
}

/// What could not be read, or not be read again, and what may be done about
/// it, noting where it counts down.
fn guidance_rows(state: &TuiState, guidance: &Guidance, width: usize, theme: &Theme) -> Vec<Row> {
    if guidance.resumes_at.is_some() {
        state.issues.countdown_drawn.set(true);
    }
    let target = guidance.action.map(IssuesTarget::Guidance);
    let mut rows = wrapped(
        &guidance_words(guidance, &IssuesKey::Settings.hint()),
        feedback_style(guidance.role, theme),
        width,
        target.as_ref(),
    );
    if guidance.action == Some(GuidanceAction::OpenIntegrationsSettings)
        && let Some(row) = rows.last_mut()
    {
        row.line.style = row.line.style.add_modifier(Modifier::UNDERLINED);
    }
    rows
}

fn reader_rows(
    state: &TuiState,
    browser: &IssuesBrowser,
    reading: &IssueReading<'_>,
    without_inspector: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Row> {
    let now = browser.now();
    let mut rows = Vec::new();
    let Some(summary) = reading.summary else {
        match &reading.problem {
            Some(problem) => rows.extend(guidance_rows(state, problem, width, theme)),
            None => rows.push(Row::styled(READING_ISSUE, theme.text.subdued)),
        }
        return rows;
    };
    rows.extend(wrapped(
        &summary.title,
        bold(theme.text.primary),
        width,
        None,
    ));
    let category = summary.state.category;
    let mut facts = vec![
        chip(
            format!("{} {}", state_glyph(category), state_words(&summary.state)),
            state_style(category, theme),
        ),
        chip(
            format!("{} {}", summary.issue.scope, summary.display_key),
            theme.text.subdued,
        ),
    ];
    if let Some(author) = &summary.author {
        facts.push(chip(format!("by {}", author.login), theme.text.subdued));
    }
    facts.push(chip(age(summary.updated_at, now), theme.text.subdued));
    if let Some(remote) = reading.at.origin.remote_name() {
        facts.push(chip(format!("[{}]", remote), theme.accent.primary));
    }
    if let Some(badge) = reading.badge {
        facts.push(chip(badge, theme.feedback.warning));
    }
    rows.extend(chip_rows(facts, DOT, theme.text.subdued, width));
    let offered = |change: &IssueChange| browser.withheld(change).is_none();
    if without_inspector {
        rows.extend(head_acts(
            tracker_name(reading.at.issue.tracker),
            width,
            theme,
            &offered,
        ));
        rows.push(Row::styled(
            truncate_to_width(&metadata_words(browser, reading), width),
            theme.text.subdued,
        ));
    }
    rows.push(Row::styled("─".repeat(width), theme.border.subdued));
    if let Some(problem) = &reading.problem {
        rows.extend(guidance_rows(state, problem, width, theme));
        rows.push(Row::default());
    }
    if let Some(change) = reading.changing {
        rows.push(Row::styled(change.doing(), theme.feedback.info));
    }
    let Some(detail) = reading.detail else {
        if reading.standing == IssueStanding::Reading {
            rows.push(Row::styled(READING_ISSUE, theme.text.subdued));
        }
        return rows;
    };
    let mut bodies = state.issues.rendered.borrow_mut();
    let mut body = |body: &str, lead: &str, rows: &mut Vec<Row>| {
        let room = width.saturating_sub(lead.width());
        let lines = bodies.body(body, theme, u16::try_from(room).unwrap_or(u16::MAX));
        rows.extend(prose(&lines, lead, theme.border.subdued, width));
    };
    if detail.body.trim().is_empty() {
        rows.push(Row::styled("No description", theme.text.subdued));
    } else {
        body(&detail.body, "", &mut rows);
    }
    let mut reactions = reaction_chips(&detail.reactions, theme);
    if offered(&IssueChange::Reaction(None)) {
        reactions.push(
            chip(
                format!("{} React", IssuesKey::React.hint()),
                theme.text.subdued,
            )
            .acting(IssuesTarget::Act(IssuesKey::React)),
        );
    }
    if !reactions.is_empty() {
        rows.push(Row::default());
        rows.extend(chip_rows(reactions, "  ", theme.text.subdued, width));
    }
    rows.push(Row::default());
    let comments = summary.comment_count.max(detail.comments.len() as u64);
    rows.extend(chip_rows(
        vec![
            chip(
                match comments {
                    1 => "1 comment".to_owned(),
                    comments => format!("{comments} comments"),
                },
                bold(theme.text.primary),
            ),
            chip(
                format!(
                    "{} {} timeline",
                    IssuesKey::Timeline.hint(),
                    if browser.shows_timeline() {
                        "Hide"
                    } else {
                        "Show"
                    }
                ),
                theme.accent.primary,
            )
            .acting(IssuesTarget::Act(IssuesKey::Timeline)),
        ],
        "  ",
        theme.text.subdued,
        width,
    ));
    if let Some(problem) = &reading.older_problem {
        rows.extend(wrapped(problem, theme.feedback.error, width, None));
    }
    if reading.reading_older {
        rows.push(Row::styled("Reading older comments…", theme.text.subdued));
    } else if detail.comments_cursor.is_some() {
        let unread = comments.saturating_sub(detail.comments.len() as u64);
        rows.push(
            Row::styled(
                format!(
                    "{} Load older comments…{}",
                    IssuesKey::LoadMore.hint(),
                    match unread {
                        0 => String::new(),
                        unread => format!(" ({unread})"),
                    }
                ),
                theme.accent.primary,
            )
            .acting(IssuesTarget::LoadOlder),
        );
    }
    for item in browser.thread() {
        match item {
            ThreadItem::Event(event) => {
                let actor = event
                    .actor
                    .as_ref()
                    .map_or_else(|| "Someone".to_owned(), |actor| actor.login.clone());
                let words = format!(
                    "· {actor} {}{DOT}{}",
                    event_words(event),
                    age(event.at, now)
                );
                let mut lines = wrapped(&words, theme.text.subdued, width, None);
                if let Some(url) = event.source_url.as_deref().and_then(web_url) {
                    for row in &mut lines {
                        row.links = vec![(0, row.line.width(), url.to_owned())];
                    }
                }
                rows.extend(lines);
            }
            ThreadItem::Comment(comment) => {
                rows.push(Row::default());
                let mut facts = vec![
                    chip(
                        comment
                            .author
                            .as_ref()
                            .map_or_else(|| "Someone".to_owned(), |author| author.login.clone()),
                        bold(theme.text.primary),
                    ),
                    chip(age(comment.created_at, now), theme.text.subdued),
                ];
                if comment.internal {
                    facts.push(chip("internal", theme.feedback.warning));
                }
                let mut head = chip_rows(facts, DOT, theme.text.subdued, width.saturating_sub(2));
                for row in &mut head {
                    row.line
                        .spans
                        .insert(0, Span::styled("▎ ", theme.border.subdued));
                }
                rows.extend(head);
                body(&comment.body, "▎ ", &mut rows);
                let reactions = reaction_chips(&comment.reactions, theme);
                if !reactions.is_empty() {
                    let mut lines =
                        chip_rows(reactions, "  ", theme.text.subdued, width.saturating_sub(2));
                    for row in &mut lines {
                        row.line
                            .spans
                            .insert(0, Span::styled("▎ ", theme.border.subdued));
                    }
                    rows.extend(lines);
                }
            }
        }
    }
    rows.push(Row::default());
    match browser.withheld(&IssueChange::Comment) {
        None => {
            let mut acts = vec![
                chip(
                    format!("{} Add comment", IssuesKey::Comment.hint()),
                    bold(theme.accent.primary),
                )
                .acting(IssuesTarget::Act(IssuesKey::Comment)),
            ];
            if offered(&IssueChange::Edit) {
                acts.push(
                    chip(
                        format!("{} Edit issue", IssuesKey::Edit.hint()),
                        theme.text.subdued,
                    )
                    .acting(IssuesTarget::Act(IssuesKey::Edit)),
                );
            }
            rows.extend(chip_rows(acts, "   ", theme.text.subdued, width));
        }
        Some(why) => rows.extend(wrapped(&why, theme.text.subdued, width, None)),
    }
    rows
}

/// What the inspector offers, where the frame has no room for it.
fn head_acts(
    tracker: &str,
    width: usize,
    theme: &Theme,
    offered: &dyn Fn(&IssueChange) -> bool,
) -> Vec<Row> {
    let act = |text: &str, key: IssuesKey, style| {
        chip(format!("{} {text}", key.hint()), style).acting(IssuesTarget::Act(key))
    };
    let quiet = theme.text.subdued;
    let mut acts = vec![
        act(
            START_A_SESSION,
            IssuesKey::Start,
            bold(theme.accent.primary),
        ),
        act(LINK_TO_SESSION, IssuesKey::LinkSession, quiet),
    ];
    for (text, key, change) in [
        ("State", IssuesKey::State, IssueChange::State),
        ("Labels", IssuesKey::Labels, IssueChange::Labels),
        ("Assignees", IssuesKey::Assignees, IssueChange::Assignees),
        ("Edit", IssuesKey::Edit, IssueChange::Edit),
    ] {
        if offered(&change) {
            acts.push(act(text, key, quiet));
        }
    }
    acts.push(act(
        &format!("Open on {tracker}"),
        IssuesKey::OpenOnTracker,
        quiet,
    ));
    chip_rows(acts, "  ", theme.text.subdued, width)
}

/// What the inspector shows, in one line.
fn metadata_words(browser: &IssuesBrowser, reading: &IssueReading<'_>) -> String {
    let names = |names: Vec<String>, none: &str| {
        if names.is_empty() {
            none.to_owned()
        } else {
            names.join(", ")
        }
    };
    let (labels, assignees) = reading.summary.map_or_else(Default::default, |summary| {
        (
            summary
                .labels
                .iter()
                .map(|label| label.name.clone())
                .collect(),
            summary
                .assignees
                .iter()
                .map(|person| person.login.clone())
                .collect(),
        )
    });
    format!(
        "Labels: {}{DOT}Assignees: {}{DOT}Pull requests: {}{DOT}Sessions: {}",
        names(labels, "none"),
        names(assignees, "none"),
        browser.pull_requests().len(),
        browser.linked_sessions().len()
    )
}

fn reaction_chips(groups: &[IssueReactionGroup], theme: &Theme) -> Vec<Chip> {
    groups
        .iter()
        .filter(|group| group.count > 0)
        .filter_map(|group| {
            let glyph = reaction_glyph(group.kind)?;
            Some(chip(
                format!("{glyph} {}", group.count),
                if group.viewer_reacted {
                    bold(theme.accent.primary)
                } else {
                    theme.text.subdued
                },
            ))
        })
        .collect()
}

fn render_inspector(
    frame: &mut Frame<'_>,
    state: &TuiState,
    browser: &IssuesBrowser,
    area: Rect,
    theme: &Theme,
) {
    let Some(reading) = browser.reading().filter(|_| !area.is_empty()) else {
        return;
    };
    let width = usize::from(area.width);
    let held = state.issues.focus(browser) == IssuesFocus::Inspector;
    let inspected = browser.inspected();
    let mut rows: Vec<Row> = Vec::new();
    let mut focused_at = 0;
    let mut item = |rows: &mut Vec<Row>, item: InspectorItem, text: &str, style: Style| {
        let focused = held && inspected == item;
        if focused {
            focused_at = rows.len();
        }
        rows.push(
            Row::styled(
                truncate_to_width(&format!("{}{text}", if focused { "›" } else { " " }), width),
                if focused {
                    bold(theme.accent.primary)
                } else {
                    style
                },
            )
            .acting(IssuesTarget::Inspector(item)),
        );
    };
    let heading = |rows: &mut Vec<Row>, text: &str| {
        rows.push(Row::default());
        rows.push(Row::styled(
            truncate_to_width(text, width),
            bold(theme.text.primary),
        ));
    };
    item(
        &mut rows,
        InspectorItem::Start,
        &format!("{} {START_A_SESSION}", IssuesKey::Start.hint()),
        bold(theme.accent.primary),
    );
    item(
        &mut rows,
        InspectorItem::Link,
        &format!("{} {LINK_TO_SESSION}", IssuesKey::LinkSession.hint()),
        theme.accent.primary,
    );
    let offered = |change: &IssueChange| browser.withheld(change).is_none();
    if let Some(summary) = reading.summary {
        let names = |names: Vec<String>| {
            if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(", ")
            }
        };
        let sections = [
            (
                "State",
                IssuesKey::State.hint(),
                format!(
                    "{} {}",
                    state_glyph(summary.state.category),
                    state_words(&summary.state)
                ),
                state_style(summary.state.category, theme),
                InspectorItem::State,
                IssueChange::State,
            ),
            (
                "Labels",
                IssuesKey::Labels.hint(),
                names(
                    summary
                        .labels
                        .iter()
                        .map(|label| label.name.clone())
                        .collect(),
                ),
                theme.text.subdued,
                InspectorItem::Labels,
                IssueChange::Labels,
            ),
            (
                "Assignees",
                IssuesKey::Assignees.hint(),
                names(
                    summary
                        .assignees
                        .iter()
                        .map(|person| format!("@{}", person.login))
                        .collect(),
                ),
                theme.text.subdued,
                InspectorItem::Assignees,
                IssueChange::Assignees,
            ),
        ];
        for (name, key, value, style, of, change) in sections {
            // What may not be changed is shown with no key to change it by.
            if offered(&change) {
                heading(&mut rows, &format!("{name} {key}"));
                item(&mut rows, of, &value, style);
            } else {
                heading(&mut rows, name);
                rows.push(Row::styled(
                    truncate_to_width(&format!(" {value}"), width),
                    style,
                ));
            }
        }
    }
    let model = &state.model;
    let pull_requests = browser.pull_requests();
    heading(
        &mut rows,
        &format!("Linked pull requests ({})", pull_requests.len()),
    );
    if pull_requests.is_empty() {
        rows.push(Row::styled(" none", theme.text.subdued));
    }
    for pull_request in pull_requests {
        let (state, style) = match pull_request.state {
            PullRequestState::Open => ("open", theme.feedback.success),
            PullRequestState::Merged => ("merged", theme.accent.primary),
            PullRequestState::Closed => ("closed", theme.text.subdued),
            PullRequestState::Unknown => ("unknown", theme.text.subdued),
        };
        let role = if pull_request.closes_issue {
            "closes this"
        } else {
            "mentions this"
        };
        let text = format!("{}{DOT}{state}{DOT}{role}", pull_request.display_key);
        if pull_request.url.is_empty() {
            rows.push(Row::styled(
                truncate_to_width(&format!(" {text}"), width),
                style,
            ));
        } else {
            item(
                &mut rows,
                InspectorItem::PullRequest(pull_request.url.clone()),
                &text,
                style,
            );
        }
        rows.push(Row::styled(
            truncate_to_width(&format!("   {}", pull_request.title), width),
            theme.text.subdued,
        ));
        if let Some((checks, role)) = model.linked_checks(&reading.at.origin, pull_request) {
            rows.push(Row::styled(
                truncate_to_width(&format!("   {checks}"), width),
                super::feedback_style(role, theme),
            ));
        }
    }
    let linked = browser.linked_sessions();
    heading(&mut rows, &format!("Linked sessions ({})", linked.len()));
    if linked.is_empty() {
        rows.push(Row::styled(" none", theme.text.subdued));
    }
    for session in linked {
        item(
            &mut rows,
            InspectorItem::Session(session.session.clone()),
            &format!("↗ {}", session.title),
            theme.accent.primary,
        );
        let place = match &session.session.origin {
            Outlook::Local => String::new(),
            Outlook::Remote(remote) => format!("[{}] ", remote),
        };
        let source = match session.source {
            IssueLinkSource::Manual => "linked by you",
            IssueLinkSource::Created => "started here",
            IssueLinkSource::Agent => "linked by agent",
            IssueLinkSource::Unknown => "linked",
        };
        const LEAD: &str = "  ";
        let act = if session.changing {
            "Changing…"
        } else {
            "[x] Unlink"
        };
        // What may be done stands first, whatever room is left for the rest.
        let mut row = Row::styled(
            truncate_to_width(&format!("{LEAD}{act}{DOT}{place}{source}"), width),
            theme.text.subdued,
        );
        if !session.changing {
            row.targets.push((
                LEAD.width(),
                LEAD.width() + act.width(),
                IssuesTarget::Unlink(session.session),
            ));
        }
        rows.push(row);
    }
    heading(&mut rows, "Scope");
    let issue = &reading.at.issue;
    rows.push(Row::styled(
        truncate_to_width(&format!(" {}", issue.scope), width),
        theme.text.subdued,
    ));
    let machine = reading.at.origin.remote_name().unwrap_or("this machine");
    rows.push(Row::styled(
        truncate_to_width(&format!(" {}{DOT}{machine}", issue.host), width),
        theme.text.subdued,
    ));
    item(
        &mut rows,
        InspectorItem::Open,
        &format!(
            "{} Open on {} ↗",
            IssuesKey::OpenOnTracker.hint(),
            tracker_name(issue.tracker)
        ),
        theme.accent.primary,
    );
    // Focus is kept in view where there is more than the column holds.
    let room = usize::from(area.height).max(1);
    let first = if held {
        first_shown(
            0,
            Some((focused_at + 1).min(rows.len() - 1)),
            rows.len(),
            room,
        )
    } else {
        0
    };
    draw(frame, state, area, &rows[first..]);
}

/// What a sheet draws: its title, its rows, the row the window follows, and
/// the keys it answers to at its foot.
struct DrawnSheet {
    title: String,
    /// Rows that stay put above the rest.
    head: Vec<Row>,
    rows: Vec<Row>,
    /// The first and last row kept in view.
    focus: Option<(usize, usize)>,
    /// The field typed into: the row it begins on, whether among `head`, and
    /// how many columns stand before it.
    field: Option<Field>,
    foot: Vec<Row>,
}

struct Field {
    in_head: bool,
    row: usize,
    indent: usize,
    caret: (usize, usize),
}

fn sheet_area(browser: &IssuesBrowser, area: Rect) -> Rect {
    let tall = matches!(
        browser.sheet(),
        Some(IssuesSheet::Comment(_) | IssuesSheet::Edit(_) | IssuesSheet::Create(_))
    );
    centered_rect(
        area,
        area.width.saturating_sub(4).min(SHEET_WIDTH),
        area.height
            .saturating_sub(2)
            .min(if tall { 28 } else { 20 }),
    )
}

fn draw_sheet(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    sheet: DrawnSheet,
    theme: &Theme,
) {
    clear_over(frame, state, area);
    let block = titled_overlay_block(cleaned(&Line::raw(format!(" {} ", sheet.title))), theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let foot = u16::try_from(sheet.foot.len()).unwrap_or(u16::MAX);
    let head = u16::try_from(sheet.head.len()).unwrap_or(u16::MAX);
    let foot_area = Rect {
        y: inner.bottom().saturating_sub(foot).max(inner.y),
        height: foot.min(inner.height),
        ..inner
    };
    let head_area = Rect {
        height: head.min(inner.height.saturating_sub(foot)),
        ..inner
    };
    let body = Rect {
        y: head_area.bottom(),
        height: foot_area.y.saturating_sub(head_area.bottom()),
        ..inner
    };
    let room = usize::from(body.height).max(1);
    let (from, to) = sheet
        .focus
        .map_or((None, None), |(from, to)| (Some(from), Some(to)));
    let mut first = first_shown(state.issues.sheet_first.get(), to, sheet.rows.len(), room);
    // A row taller than the room shows its beginning.
    first = first_shown(first, from, sheet.rows.len(), room);
    state.issues.sheet_first.set(first);
    draw(frame, state, head_area, &sheet.head);
    draw(
        frame,
        state,
        body,
        &sheet.rows[first.min(sheet.rows.len())..],
    );
    draw(frame, state, foot_area, &sheet.foot);
    if let Some(field) = sheet.field {
        let (column, row) = field.caret;
        let row = field.row + row;
        let place = if field.in_head {
            Some(usize::from(head_area.y) + row)
        } else {
            row.checked_sub(first)
                .filter(|row| *row < room)
                .map(|row| usize::from(body.y) + row)
        };
        if let Some(y) = place.and_then(|y| u16::try_from(y).ok()) {
            let x = usize::from(inner.x) + field.indent + column;
            place_caret(
                frame,
                state,
                Position::new(
                    u16::try_from(x)
                        .unwrap_or(u16::MAX)
                        .min(inner.right().saturating_sub(1)),
                    y,
                ),
            );
        }
    }
    state.issues.targets.record(area, IssuesTarget::Sheet);
    super::record_overlay_selection(frame, state, area, SelectionSurface::Issues, true);
}

/// A row of a list one of whose rows focus stands on.
fn list_row(text: &str, focused: bool, width: usize, place: usize, theme: &Theme) -> Row {
    Row::styled(
        truncate_to_width(
            &format!("{}{text}", if focused { "› " } else { "  " }),
            width,
        ),
        if focused {
            bold(theme.accent.primary)
        } else {
            theme.text.primary
        },
    )
    .acting(IssuesTarget::SheetRow(place))
}

/// The field that takes what is typed, laid out over `width` behind `lead`.
fn field_rows(
    state: &TuiState,
    field: TextField,
    text: &str,
    lead: &str,
    width: usize,
    theme: &Theme,
) -> (Vec<Row>, (usize, usize)) {
    let room = u16::try_from(width.saturating_sub(lead.width() + 1))
        .unwrap_or(u16::MAX)
        .max(1);
    state.issues.field_width.set(room);
    let layout = TextLayout::new(text, room);
    let rows = layout
        .rows()
        .enumerate()
        .map(|(place, row)| {
            let lead = if place == 0 {
                lead.to_owned()
            } else {
                " ".repeat(lead.width())
            };
            Row::styled(format!("{lead}{}", row.text), theme.form_field.text)
        })
        .collect::<Vec<_>>();
    let (row, column) = layout.cursor_position(state.issues.caret_in(field, text));
    (rows, (usize::from(column), usize::from(row)))
}

fn foot(
    failure: Option<&str>,
    working: Option<&str>,
    keys: &str,
    width: usize,
    theme: &Theme,
) -> Vec<Row> {
    let mut rows = vec![Row::default()];
    if let Some(failure) = failure {
        rows.extend(wrapped(failure, theme.feedback.error, width, None));
    } else if let Some(working) = working {
        rows.push(Row::styled(
            truncate_to_width(working, width),
            theme.feedback.info,
        ));
    }
    rows.push(Row::styled(
        truncate_to_width(keys, width),
        theme.text.subdued,
    ));
    rows
}

fn render_sheet_rows(
    state: &TuiState,
    browser: &IssuesBrowser,
    area: Rect,
    theme: &Theme,
) -> DrawnSheet {
    let width = usize::from(area.width.saturating_sub(2));
    if let Some(choices) = browser.choices() {
        return choices_sheet(state, choices, width, theme);
    }
    match browser.sheet().expect("a sheet stands open") {
        IssuesSheet::Views(sheet) => {
            let rows = browser.view_rows();
            if let Some(naming) = &sheet.naming {
                let (field, caret) =
                    field_rows(state, TextField::ViewName, &naming.name, "› ", width, theme);
                return DrawnSheet {
                    title: if naming.view.is_some() {
                        "Rename view".to_owned()
                    } else {
                        "Save filters as a view".to_owned()
                    },
                    head: Vec::new(),
                    focus: None,
                    field: (!naming.saving).then_some(Field {
                        in_head: false,
                        row: 0,
                        indent: 2,
                        caret,
                    }),
                    rows: field,
                    foot: foot(
                        sheet.failure.as_deref(),
                        naming.saving.then_some("Saving…"),
                        "Enter save · Esc cancel",
                        width,
                        theme,
                    ),
                };
            }
            let mut drawn = Vec::new();
            let mut focus = None;
            for (place, row) in rows.iter().enumerate() {
                if place == shaman_client_model::issues::Preset::ALL.len() {
                    drawn.push(Row::default());
                    drawn.push(Row::styled("Saved views", theme.text.subdued));
                }
                if row.focused {
                    focus = Some((drawn.len(), drawn.len()));
                }
                let text = row.confirming.clone().unwrap_or_else(|| {
                    format!(
                        "{} {}",
                        if row.view.active { "●" } else { " " },
                        row.view.name
                    )
                });
                drawn.push(list_row(&text, row.focused, width, place, theme));
            }
            DrawnSheet {
                title: "Views".to_owned(),
                head: Vec::new(),
                rows: drawn,
                focus,
                field: None,
                foot: foot(
                    sheet.failure.as_deref().or(browser.views_problem()),
                    browser.is_changing_views().then_some("Saving…"),
                    "Enter show · n save filters as a view · r rename · d remove · Esc close",
                    width,
                    theme,
                ),
            }
        }
        IssuesSheet::Filters(sheet) => {
            let rows = browser.filter_rows();
            let label = rows
                .iter()
                .map(|row| row.label.width())
                .max()
                .unwrap_or(0)
                .min(width / 2);
            let mut field = None;
            let drawn = rows
                .iter()
                .enumerate()
                .map(|(place, row)| {
                    let name = truncate_to_width(&row.label, label);
                    let pad = " ".repeat(label.saturating_sub(name.width()));
                    if row.focused
                        && let Some(typing) = &sheet.typing
                    {
                        let shown = tail(typing, width.saturating_sub(label + 5));
                        let at = state.issues.caret_in(TextField::FilterValue, typing);
                        let hidden = typing.len() - shown.len();
                        field = Some(Field {
                            in_head: false,
                            row: place,
                            indent: label + 4,
                            caret: (typing[hidden..at.max(hidden)].width(), 0),
                        });
                        return list_row(
                            &format!("{name}{pad}  {shown}"),
                            true,
                            width,
                            place,
                            theme,
                        );
                    }
                    list_row(
                        &format!("{name}{pad}  {}", row.value),
                        row.focused,
                        width,
                        place,
                        theme,
                    )
                })
                .collect::<Vec<_>>();
            let focused = rows.iter().position(|row| row.focused);
            DrawnSheet {
                title: "Filters".to_owned(),
                head: Vec::new(),
                rows: drawn,
                focus: focused.map(|at| (at, at)),
                field,
                foot: foot(
                    None,
                    None,
                    if sheet.typing.is_some() {
                        "Enter keep · Esc cancel"
                    } else {
                        "Space change · Enter type a label or assignee · c clear all · Esc done"
                    },
                    width,
                    theme,
                ),
            }
        }
        IssuesSheet::State(sheet) => {
            let rows = sheet
                .states
                .iter()
                .enumerate()
                .map(|(place, state)| {
                    let words = state_words(&IssueState {
                        category: state.category,
                        name: state.name.clone(),
                        close_reason: state.close_reason.clone(),
                    });
                    list_row(
                        &format!(
                            "{} {words}{}",
                            state_glyph(state.category),
                            if state.current { " (now)" } else { "" }
                        ),
                        place == sheet.cursor,
                        width,
                        place,
                        theme,
                    )
                })
                .collect();
            DrawnSheet {
                title: "State".to_owned(),
                head: Vec::new(),
                rows,
                focus: Some((sheet.cursor, sheet.cursor)),
                field: None,
                foot: foot(
                    sheet.failure.as_deref(),
                    sheet.is_saving().then_some("Changing the state…"),
                    "Enter change · Esc cancel",
                    width,
                    theme,
                ),
            }
        }
        IssuesSheet::Reactions(sheet) => {
            let rows = browser
                .reaction_rows()
                .into_iter()
                .enumerate()
                .map(|(place, (kind, given, focused))| {
                    list_row(
                        &format!(
                            "{}{}",
                            reaction_glyph(kind).unwrap_or_default(),
                            if given { "  you reacted" } else { "" }
                        ),
                        focused,
                        width,
                        place,
                        theme,
                    )
                })
                .collect();
            DrawnSheet {
                title: "React".to_owned(),
                head: vec![
                    Row::styled(
                        truncate_to_width(
                            &format!("To: {}", browser.reacting_to().unwrap_or_default()),
                            width,
                        ),
                        theme.text.subdued,
                    ),
                    Row::default(),
                ],
                rows,
                focus: Some((sheet.cursor, sheet.cursor)),
                field: None,
                foot: foot(
                    sheet.failure.as_deref(),
                    sheet.is_saving().then_some("Changing the reaction…"),
                    "Enter add or remove · Tab next comment · Esc close",
                    width,
                    theme,
                ),
            }
        }
        IssuesSheet::Comment(sheet) => {
            let (rows, caret) =
                field_rows(state, TextField::Comment, &sheet.draft, "", width, theme);
            let head = sheet
                .audience
                .map(|audience| {
                    vec![
                        Row::styled(
                            match audience {
                                IssueCommentAudience::Internal => "For: your team only",
                                IssueCommentAudience::Public => "For: everyone who sees the issue",
                                IssueCommentAudience::Unknown => {
                                    "For: an audience Shaman can't name"
                                }
                            },
                            theme.feedback.warning,
                        ),
                        Row::default(),
                    ]
                })
                .unwrap_or_default();
            DrawnSheet {
                title: "Add comment".to_owned(),
                head,
                focus: Some((caret.1, caret.1)),
                field: (!sheet.is_saving()).then_some(Field {
                    in_head: false,
                    row: 0,
                    indent: 0,
                    caret,
                }),
                rows,
                foot: foot(
                    sheet.failure.as_deref(),
                    sheet.is_saving().then_some("Adding the comment…"),
                    if sheet.audiences.len() > 1 {
                        "Ctrl+S add comment · Tab change audience · Esc cancel"
                    } else {
                        "Ctrl+S add comment · Esc cancel"
                    },
                    width,
                    theme,
                ),
            }
        }
        IssuesSheet::Edit(sheet) => {
            let (title, title_caret) =
                field_rows(state, TextField::EditTitle, &sheet.title, "", width, theme);
            let mut rows = vec![field_label("Title", !sheet.on_body, theme)];
            let title_at = rows.len();
            rows.extend(title);
            rows.push(Row::default());
            rows.push(field_label("Description", sheet.on_body, theme));
            let body_at = rows.len();
            let mut caret = (title_at, title_caret);
            if let Some(why) = &sheet.body_withheld {
                rows.extend(wrapped(why, theme.feedback.warning, width, None));
            } else {
                let (body, body_caret) =
                    field_rows(state, TextField::EditBody, &sheet.body, "", width, theme);
                rows.extend(body);
                if sheet.on_body {
                    caret = (body_at, body_caret);
                }
            }
            let shows = !(sheet.is_saving() || sheet.on_body && sheet.body_withheld.is_some());
            let at = caret.0 + caret.1.1;
            DrawnSheet {
                title: "Edit issue".to_owned(),
                head: Vec::new(),
                focus: Some((at, at)),
                field: shows.then_some(Field {
                    in_head: false,
                    row: caret.0,
                    indent: 0,
                    caret: caret.1,
                }),
                rows,
                foot: foot(
                    sheet.failure.as_deref(),
                    sheet.is_saving().then_some("Saving the edit…"),
                    "Ctrl+S save · Tab title or description · Esc cancel",
                    width,
                    theme,
                ),
            }
        }
        IssuesSheet::Link(sheet) => {
            let (head, caret) = field_rows(
                state,
                TextField::LinkQuery,
                &sheet.query,
                "/ ",
                width,
                theme,
            );
            let rows = browser.link_rows();
            let focused = rows.iter().position(|row| row.focused);
            let mut drawn = rows
                .iter()
                .enumerate()
                .map(|(place, row)| {
                    let place_of = row
                        .session
                        .origin
                        .remote_name()
                        .map(|remote| format!(" [{}]", remote))
                        .unwrap_or_default();
                    list_row(
                        &format!(
                            "{} {}{place_of}{}",
                            if row.linked { "[x]" } else { "[ ]" },
                            row.title,
                            if row.changing { " changing…" } else { "" }
                        ),
                        row.focused,
                        width,
                        place,
                        theme,
                    )
                })
                .collect::<Vec<_>>();
            if drawn.is_empty() {
                drawn.push(Row::styled(
                    if browser.is_reading_sessions() {
                        "Reading sessions…"
                    } else {
                        "No sessions match"
                    },
                    theme.text.subdued,
                ));
            }
            for problem in browser.session_problems() {
                drawn.extend(wrapped(&problem, theme.feedback.error, width, None));
            }
            DrawnSheet {
                title: "Link to session".to_owned(),
                head: head.into_iter().chain([Row::default()]).collect(),
                rows: drawn,
                focus: focused.map(|at| (at, at)),
                field: Some(Field {
                    in_head: true,
                    row: 0,
                    indent: 2,
                    caret,
                }),
                foot: foot(
                    sheet.failure.as_deref(),
                    None,
                    "Enter link or unlink · type to narrow · Esc close",
                    width,
                    theme,
                ),
            }
        }
        IssuesSheet::Create(sheet) => create_sheet(state, browser, sheet, width, theme),
        IssuesSheet::Choices(_) => unreachable!("the choices were drawn above"),
    }
}

fn field_label(name: &str, focused: bool, theme: &Theme) -> Row {
    Row::styled(
        name,
        if focused {
            bold(theme.accent.primary)
        } else {
            theme.text.subdued
        },
    )
}

fn choices_sheet(
    state: &TuiState,
    sheet: &ChoicesSheet,
    width: usize,
    theme: &Theme,
) -> DrawnSheet {
    let (head, caret) = field_rows(
        state,
        TextField::ChoicesQuery,
        &sheet.query,
        "/ ",
        width,
        theme,
    );
    let rows = sheet.rows();
    let focused = rows.iter().position(|row| row.focused);
    let mut drawn = rows
        .iter()
        .enumerate()
        .map(|(place, row)| {
            let about = row
                .about
                .as_ref()
                .map(|about| format!("{DOT}{about}"))
                .unwrap_or_default();
            list_row(
                &format!(
                    "{} {}{}{about}",
                    if row.chosen { "[x]" } else { "[ ]" },
                    if sheet.kind == PickerKind::Assignees {
                        "@"
                    } else {
                        ""
                    },
                    row.name
                ),
                row.focused,
                width,
                place,
                theme,
            )
        })
        .collect::<Vec<_>>();
    if drawn.is_empty() {
        drawn.push(Row::styled(
            if sheet.is_reading() {
                READING
            } else {
                "Nothing matches"
            },
            theme.text.subdued,
        ));
    }
    DrawnSheet {
        title: sheet.kind.title().to_owned(),
        head: head.into_iter().chain([Row::default()]).collect(),
        rows: drawn,
        focus: focused.map(|at| (at, at)),
        field: (!sheet.is_saving()).then_some(Field {
            in_head: true,
            row: 0,
            indent: 2,
            caret,
        }),
        foot: foot(
            sheet.failure.as_deref(),
            if sheet.is_saving() {
                Some("Saving…")
            } else if sheet.is_reading() {
                Some(READING)
            } else {
                None
            },
            "Space choose · Enter save · type to narrow · Esc cancel",
            width,
            theme,
        ),
    }
}

fn create_sheet(
    state: &TuiState,
    browser: &IssuesBrowser,
    sheet: &CreateSheet,
    width: usize,
    theme: &Theme,
) -> DrawnSheet {
    match sheet.step {
        CreateStep::Template => template_sheet(browser, sheet, width, theme),
        CreateStep::Form => create_form(state, sheet, width, theme),
    }
}

fn template_sheet(
    browser: &IssuesBrowser,
    sheet: &CreateSheet,
    width: usize,
    theme: &Theme,
) -> DrawnSheet {
    let mut head = vec![Row::styled("Repository", bold(theme.text.primary))];
    let targets = browser.create_targets();
    if targets.is_empty() {
        head.push(Row::styled(
            "None of your workspaces has a repository to file an issue in",
            theme.text.subdued,
        ));
    }
    // The repository chosen, and those on either side it may be turned to.
    let chosen = targets.iter().position(|target| {
        sheet
            .target
            .as_ref()
            .is_some_and(|stood| stood.origin == target.origin && stood.scope == target.scope)
    });
    let from = chosen
        .unwrap_or(0)
        .saturating_sub(1)
        .min(targets.len().saturating_sub(4));
    for (place, target) in targets.iter().enumerate().skip(from).take(4) {
        let stands = chosen == Some(place);
        // What its templates said of a fork stands over what its scope did.
        let enabled = if stands {
            sheet.target.as_ref().is_some_and(|stood| stood.enabled)
        } else {
            target.enabled
        };
        let machine = target
            .origin
            .remote_name()
            .map(|remote| format!(" [{}]", remote))
            .unwrap_or_default();
        let text = format!(
            "{} {}{}{machine}{}",
            if stands { "●" } else { "○" },
            target.scope.scope,
            if target.workspace.is_empty() {
                String::new()
            } else {
                format!(" in {}", target.workspace)
            },
            if enabled {
                ""
            } else {
                " (issues are turned off)"
            }
        );
        head.push(Row::styled(
            truncate_to_width(&text, width),
            if !enabled {
                theme.text.subdued
            } else if stands {
                bold(theme.accent.primary)
            } else {
                theme.text.primary
            },
        ));
    }
    head.push(Row::default());
    head.push(Row::styled("Begin from", bold(theme.text.primary)));
    let templates = browser.template_rows();
    let cursor = sheet.cursor.min(templates.len().saturating_sub(1));
    let mut rows = Vec::new();
    let mut focus = None;
    for (place, template) in templates.iter().enumerate() {
        let from = rows.len();
        let mark = match template {
            TemplateRow::External(_) => " ↗",
            TemplateRow::Template(_) | TemplateRow::Blank => "",
        };
        rows.push(list_row(
            &format!("{}{mark}", template.name()),
            place == cursor,
            width,
            place,
            theme,
        ));
        let about = template.about();
        if !about.is_empty() {
            rows.push(
                Row::styled(
                    truncate_to_width(&format!("    {about}"), width),
                    theme.text.subdued,
                )
                .acting(IssuesTarget::SheetRow(place)),
            );
        }
        if place == cursor {
            focus = Some((from, rows.len() - 1));
        }
    }
    if sheet.is_reading() {
        rows.push(Row::styled("Reading its templates…", theme.text.subdued));
    }
    DrawnSheet {
        title: "New issue".to_owned(),
        head,
        rows,
        focus,
        field: None,
        foot: foot(
            sheet.failure.as_deref(),
            None,
            "Enter continue · Tab next repository · Esc cancel",
            width,
            theme,
        ),
    }
}

fn create_form(state: &TuiState, sheet: &CreateSheet, width: usize, theme: &Theme) -> DrawnSheet {
    let on = |field| sheet.field == field;
    let mut rows = vec![field_label("Title", on(CreateField::Title), theme)];
    let title_at = rows.len();
    let (title, title_caret) = field_rows(
        state,
        TextField::CreateTitle,
        &sheet.title,
        "",
        width,
        theme,
    );
    rows.extend(title);
    rows.push(Row::default());
    rows.push(field_label("Description", on(CreateField::Body), theme));
    let body_at = rows.len();
    let (body, body_caret) =
        field_rows(state, TextField::CreateBody, &sheet.body, "", width, theme);
    rows.extend(body);
    rows.push(Row::default());
    let mut focus = (0, 0);
    let mut caret = None;
    for (field, name, names) in [
        (CreateField::Labels, "Labels", &sheet.labels),
        (CreateField::Assignees, "Assignees", &sheet.assignees),
    ] {
        if on(field) {
            focus = (rows.len(), rows.len());
        }
        let value = if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        };
        rows.push(field_label(
            &truncate_to_width(
                &format!(
                    "{name}: {value}{}",
                    if on(field) { "  (Enter to choose)" } else { "" }
                ),
                width,
            ),
            on(field),
            theme,
        ));
    }
    if let Some(active) = sheet.linkable() {
        if on(CreateField::Link) {
            focus = (rows.len(), rows.len());
        }
        rows.push(field_label(
            &truncate_to_width(
                &format!(
                    "{} Link to this session: {}",
                    if sheet.link { "[x]" } else { "[ ]" },
                    active.title
                ),
                width,
            ),
            on(CreateField::Link),
            theme,
        ));
    }
    match sheet.field {
        CreateField::Title => {
            focus = (title_at + title_caret.1, title_at + title_caret.1);
            caret = Some((title_at, title_caret));
        }
        CreateField::Body => {
            focus = (body_at + body_caret.1, body_at + body_caret.1);
            caret = Some((body_at, body_caret));
        }
        _ => {}
    }
    DrawnSheet {
        title: match &sheet.target {
            Some(target) => format!("New issue in {}", target.scope.scope),
            None => "New issue".to_owned(),
        },
        head: Vec::new(),
        focus: Some(focus),
        field: caret
            .filter(|_| !sheet.is_filing())
            .map(|(row, caret)| Field {
                in_head: false,
                row,
                indent: 0,
                caret,
            }),
        rows,
        foot: foot(
            sheet.failure.as_deref(),
            sheet.is_filing().then_some("Filing the issue…"),
            "Ctrl+S file issue · Tab next field · Esc back",
            width,
            theme,
        ),
    }
}

/// The issue the next Session begins from, as it stands above the Landing's
/// composer: whole, over as many rows as it takes, since with nothing written
/// it is what the Session is asked.
pub(in crate::tui) struct LandingIssueRows {
    pub(in crate::tui) rows: Vec<Line<'static>>,
    /// The columns of the last row a press takes it off by.
    pub(in crate::tui) detach: std::ops::Range<usize>,
}

pub(in crate::tui) fn landing_issue_rows(
    state: &TuiState,
    width: usize,
    theme: &Theme,
) -> Option<LandingIssueRows> {
    const DETACH: &str = "[×]";
    let issue = state.model.landing().issue()?;
    let words = format!("{} {}", issue.key, issue.title);
    let mut rows = WrappedText::new(
        words.trim_end(),
        "",
        u16::try_from(width).unwrap_or(u16::MAX),
    )
    .lines(bold(theme.accent.primary))
    .collect::<Vec<_>>();
    let mut from = rows.last().map_or(0, |row| row.width() + 1);
    if from + DETACH.width() > width {
        rows.push(Line::default());
        from = 0;
    }
    if let Some(last) = rows.last_mut() {
        if from > 0 {
            last.push_span(Span::raw(" "));
        }
        last.push_span(Span::styled(DETACH, theme.text.subdued));
    }
    Some(LandingIssueRows {
        rows,
        detach: from..from + DETACH.width(),
    })
}
