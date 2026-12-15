//! Rows of words a surface draws with places in them a pointer may act on,
//! and the sheet several of them stand in over a view: the Issues browser's,
//! and those of the work on pull requests.
//!
//! What such rows say was written by anyone, so every row passes through
//! [`cleaned`] on its way to a cell, whatever was made plain before it.

use std::{borrow::Cow, cell::Cell, collections::HashMap, ops::Range, rc::Rc};

use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
};
use shaman_client_model::issues::plain::{drawn, drawn_lines};
use unicode_width::UnicodeWidthStr;

use super::{clear_over, titled_overlay_block};
use crate::{
    theme::Theme,
    tui::{
        event_loop::frame_backend::register_hyperlink,
        issues::first_shown,
        markdown,
        pointer_targets::PointerTargets,
        selection::SelectionSurface,
        slots::truncate_to_width,
        state::TuiState,
        text_layout::{StyledLayout, StyledLine, TextLayout, draw_row},
        transcript::hyperlink_ranges,
        wrapped_text::WrappedText,
    },
};

/// The lines of one body laid out as Markdown.
pub(super) type RenderedBody = Rc<Vec<StyledLine>>;

/// Bodies laid out as Markdown, for the width and Theme they were drawn at:
/// those the last frame read, and no others.
#[derive(Clone, Debug, Default)]
pub(in crate::tui) struct RenderedBodies {
    theme: Option<Theme>,
    /// By the width each is laid out at, with whether the frame being drawn has read it.
    bodies: HashMap<(u16, String), (bool, RenderedBody)>,
}

impl RenderedBodies {
    pub(super) fn body(&mut self, body: &str, theme: &Theme, width: u16) -> RenderedBody {
        if self.theme != Some(*theme) {
            self.bodies.clear();
            self.theme = Some(*theme);
        }
        let (read, lines) = self
            .bodies
            .entry((width, body.to_owned()))
            .or_insert_with(|| {
                let mut lines = markdown::render_web_markdown(body, theme, width);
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
    pub(super) fn keep_read(&mut self) {
        self.bodies
            .retain(|_, (read, _)| std::mem::replace(read, false));
    }
}

/// `lines` of Markdown wrapped over rows of `width`, behind `lead`.
pub(super) fn prose<T>(
    lines: &[StyledLine],
    lead: &str,
    lead_style: Style,
    width: usize,
) -> Vec<Row<T>> {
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
            let mut spans = if lead.is_empty() {
                Vec::new()
            } else {
                vec![Span::styled(lead.to_owned(), lead_style)]
            };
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

/// One drawn row, and the columns of it a pointer may act on.
#[derive(Clone, Debug)]
pub(super) struct Row<T> {
    pub(super) line: Line<'static>,
    pub(super) targets: Vec<(usize, usize, T)>,
    /// The web pages its columns link to.
    pub(super) links: Vec<(usize, usize, String)>,
}

impl<T> Default for Row<T> {
    fn default() -> Self {
        Self {
            line: Line::default(),
            targets: Vec::new(),
            links: Vec::new(),
        }
    }
}

impl<T> Row<T> {
    pub(super) fn styled(text: impl AsRef<str>, style: Style) -> Self {
        Self {
            line: Line::styled(drawn(text.as_ref()).into_owned(), style),
            ..Self::default()
        }
    }

    /// The row, all of it acting as `target`.
    pub(super) fn acting(mut self, target: T) -> Self {
        self.targets = vec![(0, usize::MAX, target)];
        self
    }
}

/// One piece of a line, and what pressing it does.
pub(super) struct Chip<T> {
    pub(super) text: String,
    pub(super) style: Style,
    pub(super) target: Option<T>,
}

pub(super) fn chip<T>(text: impl AsRef<str>, style: Style) -> Chip<T> {
    Chip {
        text: drawn(text.as_ref()).into_owned(),
        style,
        target: None,
    }
}

impl<T> Chip<T> {
    pub(super) fn acting(mut self, target: T) -> Self {
        self.target = Some(target);
        self
    }
}

/// `chips` laid out left to right with `between` them, a chip that does not
/// fit beginning the next row.
pub(super) fn chip_rows<T>(
    chips: Vec<Chip<T>>,
    between: &str,
    style: Style,
    width: usize,
) -> Vec<Row<T>> {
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
pub(super) fn wrapped<T: Clone>(
    text: &str,
    style: Style,
    width: usize,
    target: Option<&T>,
) -> Vec<Row<T>> {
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

/// `line` with every character that acts on a terminal, reorders the text
/// around it or draws nothing taken out: what each row passes through on its
/// way to a cell, whoever wrote what is in it. What is laid out to columns
/// was cleaned before it was, so this moves none of it.
pub(super) fn cleaned(line: &Line<'static>) -> Line<'static> {
    let mut cleaned = line.clone();
    for span in &mut cleaned.spans {
        if let Cow::Owned(content) = drawn(&span.content) {
            span.content = content.into();
        }
    }
    cleaned
}

/// Draws `rows` from the top of `area`, recording in `targets` what they may
/// be pressed for, and handing `link` each web page drawn and where. Nothing
/// of such a surface reaches a cell but through here, so nothing anyone wrote
/// reaches the terminal as anything but words.
pub(super) fn draw<T: Clone>(
    frame: &mut Frame<'_>,
    targets: &PointerTargets<T>,
    area: Rect,
    rows: &[Row<T>],
    mut link: impl FnMut(Rect, &str),
) {
    let cells = |y: u16, columns: Range<usize>| {
        let at = |column: usize| {
            area.x
                .saturating_add(u16::try_from(column).unwrap_or(u16::MAX))
                .min(area.right())
        };
        let (left, right) = (at(columns.start), at(columns.end));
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
            let drawn = cells(y, *from..*to);
            register_hyperlink(frame.buffer_mut(), drawn.x, y, drawn.width, url);
            link(drawn, url);
        }
        for (from, to, target) in &row.targets {
            targets.record(cells(y, *from..*to), target.clone());
        }
    }
}

/// What a sheet draws: its title, its rows, the row the window follows, and
/// the keys it answers to at its foot.
pub(super) struct DrawnSheet<T> {
    pub(super) title: String,
    /// Rows that stay put above the rest.
    pub(super) head: Vec<Row<T>>,
    pub(super) rows: Vec<Row<T>>,
    /// The first and last row kept in view.
    pub(super) focus: Option<(usize, usize)>,
    /// The field typed into: the row it begins on, whether among `head`, and
    /// how many columns stand before it.
    pub(super) field: Option<Field>,
    pub(super) foot: Vec<Row<T>>,
}

pub(super) struct Field {
    pub(super) in_head: bool,
    pub(super) row: usize,
    pub(super) indent: usize,
    pub(super) caret: (usize, usize),
}

/// The surface a sheet stands open on: what its last frame drew, and how a
/// press and a selection know it.
pub(super) struct SheetSurface<'a, T> {
    pub(super) targets: &'a PointerTargets<T>,
    /// Where the sheet's rows stand drawn from.
    pub(super) first: &'a Cell<usize>,
    /// What a press on the sheet that falls on nothing else does.
    pub(super) itself: T,
    pub(super) selection: SelectionSurface,
    /// Whether the keys are the sheet's, whose caret is then shown.
    pub(super) holds_keys: bool,
}

pub(super) fn draw_sheet<T: Clone>(
    frame: &mut Frame<'_>,
    state: &TuiState,
    surface: &SheetSurface<'_, T>,
    area: Rect,
    sheet: DrawnSheet<T>,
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
    let mut first = first_shown(surface.first.get(), to, sheet.rows.len(), room);
    // A row taller than the room shows its beginning.
    first = first_shown(first, from, sheet.rows.len(), room);
    surface.first.set(first);
    let shown = &sheet.rows[first.min(sheet.rows.len())..];
    for (area, rows) in [
        (head_area, sheet.head.as_slice()),
        (body, shown),
        (foot_area, sheet.foot.as_slice()),
    ] {
        draw(frame, surface.targets, area, rows, |_, _| {});
    }
    if let Some(field) = sheet.field {
        let (column, row) = field.caret;
        let row = field.row + row;
        let place = if field.in_head {
            Some(usize::from(head_area.y) + row).filter(|y| *y < usize::from(head_area.bottom()))
        } else {
            row.checked_sub(first)
                .filter(|row| *row < room)
                .map(|row| usize::from(body.y) + row)
        };
        if let Some(y) = place.and_then(|y| u16::try_from(y).ok()) {
            let x = usize::from(inner.x) + field.indent + column;
            let x = u16::try_from(x)
                .unwrap_or(u16::MAX)
                .min(inner.right().saturating_sub(1));
            place_caret(frame, state, surface.holds_keys, Position::new(x, y));
        }
    }
    surface.targets.record(area, surface.itself.clone());
    super::record_overlay_selection(frame, state, area, surface.selection, true);
}

/// Shows the caret at `position`, where the keys go there.
pub(super) fn place_caret(
    frame: &mut Frame<'_>,
    state: &TuiState,
    holds_keys: bool,
    position: Position,
) {
    if holds_keys {
        frame.set_cursor_position(position);
        state.caret.place(position);
    }
}

/// `text`, typed into with its caret at `caret`, laid out over `width` behind
/// `lead`, and where the caret falls among the rows. `room` is told how wide
/// the text was laid out, by which the caret is moved from row to row.
pub(super) fn field_rows<T>(
    text: &str,
    caret: usize,
    lead: &str,
    width: usize,
    room: &Cell<u16>,
    theme: &Theme,
) -> (Vec<Row<T>>, (usize, usize)) {
    let wide = u16::try_from(width.saturating_sub(lead.width() + 1))
        .unwrap_or(u16::MAX)
        .max(1);
    room.set(wide);
    let layout = TextLayout::new(text, wide);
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
    let (row, column) = layout.cursor_position(caret);
    (rows, (usize::from(column), usize::from(row)))
}

pub(super) const fn bold(style: Style) -> Style {
    style.add_modifier(Modifier::BOLD)
}

pub(super) fn foot<T: Clone>(
    failure: Option<&str>,
    working: Option<&str>,
    keys: &str,
    width: usize,
    theme: &Theme,
) -> Vec<Row<T>> {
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
