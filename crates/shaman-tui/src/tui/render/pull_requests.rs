//! A Session's work on pull requests, drawn from the shared
//! [`PullRequestWork`]: the marks its header and its Sidebar row say it by,
//! the pull request a Landing begins from, and the sheets over the main view:
//! its links, its git actions, and a pull request being checked out.

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use shaman_client_model::{
    client::{GitPill, LinksPill, RowBadge},
    issues::guidance_words,
    pull_request_work::{
        ACTIONS, ActionPlan, ActionRun, ActionsReading, CHECK_OUT_PULL_REQUEST, ChangedFile,
        CheckoutSheet, ChecksReading, GIT_ACTIONS, LINKS_AND_WATCHES, LinkAct, LinkForm, LinkKey,
        LinkKind, NOTHING_LINKED, NextTry, OutputKind, OutputLine, PhaseStanding, PullRequestCard,
        PullRequestLook, PullRequestWork, REFERENCE_PLACEHOLDER, RunStanding, SessionLinks,
        WRITING, WRITTEN_AS_IT_RUNS, WorkField, WorkSheet, action_label, action_verb, phase_label,
        until_word,
    },
    status::StatusRole,
};
use unicode_width::UnicodeWidthStr;

use super::{
    centered_rect, feedback_style,
    rows::{self, Field, SheetSurface, bold, chip, chip_rows, foot, wrapped},
};
use crate::{
    protocol::{GitActionErrorKind, PullRequestWatchUntil, WorkingTreeChange},
    theme::Theme,
    tui::{
        commands::SemanticCommandId,
        pull_requests::{WorkOption, WorkTarget},
        selection::SelectionSurface,
        slots::truncate_to_width,
        spinner,
        state::TuiState,
    },
};

type Row = rows::Row<WorkTarget>;
type Chip = rows::Chip<WorkTarget>;
type DrawnSheet = rows::DrawnSheet<WorkTarget>;

/// What joins the facts of one line.
const DOT: &str = " · ";
/// The narrowest header that says until when a pull request is watched.
const WATCH_WORD_FROM: usize = 96;
/// The narrowest header that says what the branch most wants done.
const ACTION_WORD_FROM: usize = 84;
/// How tall the card beneath a Sidebar of one-line rows stands, and the least
/// the column must be to leave its list room above it.
pub(super) const CARD_ROWS: u16 = 5;
const CARD_FROM: u16 = 14;
/// The most rows a sheet's foot gives what it last had to say.
const NOTICE_ROWS: usize = 2;
/// What stands at the foot of the git actions where there is no room to show
/// what they would do, without which no press confirms it.
const TOO_SMALL: &str = "Make the terminal taller to confirm";
/// The most it gives why a git action stopped, the whole of which is read by
/// scrolling, and what it did before it.
const ERROR_ROWS: usize = 3;
const OUTCOME_ROWS: usize = 5;
/// The fewest rows left to what is scrolled.
const BODY_LEAST: usize = 2;
/// How a check still running is marked: still, since nothing here knows more
/// of it from one moment to the next.
const RUNNING: &str = "⠸";

/// The mark a pull request stands by.
pub(super) const fn look_mark(look: PullRequestLook) -> &'static str {
    match look {
        PullRequestLook::Open => "●",
        PullRequestLook::Draft => "◌",
        PullRequestLook::Merged => "◈",
        PullRequestLook::Closed => "×",
        PullRequestLook::Unknown => "○",
    }
}

pub(super) fn look_style(look: PullRequestLook, theme: &Theme) -> Style {
    match look {
        PullRequestLook::Open => theme.feedback.success,
        PullRequestLook::Merged => Style::default().fg(theme.ansi.normal.magenta),
        PullRequestLook::Closed => theme.feedback.error,
        PullRequestLook::Draft | PullRequestLook::Unknown => theme.text.subdued,
    }
}

const fn checks_mark(role: StatusRole) -> &'static str {
    match role {
        StatusRole::Success => "✓",
        StatusRole::Error => "✗",
        StatusRole::Warning | StatusRole::Info => RUNNING,
    }
}

/// One piece of what the header says beside the Checkout State, and what
/// pressing it opens.
pub(super) struct HeaderPiece {
    pub(super) text: String,
    pub(super) style: Style,
    pub(super) press: Option<SemanticCommandId>,
}

/// What the open Session's header says of its work, in a header `width`
/// columns wide: what it links, and what its branch wants done. It gives up
/// its words before its marks, and the action before the link, and takes no
/// more than half the header.
pub(super) fn header_pieces(state: &TuiState, width: usize, theme: &Theme) -> Vec<HeaderPiece> {
    let links = state
        .model
        .links_pill()
        .map(|pill| links_pieces(&pill, width, theme))
        .unwrap_or_default();
    let git = state
        .model
        .git_pill()
        .map(|pill| git_piece(state, &pill, width, theme));
    let wide =
        |pieces: &[HeaderPiece]| -> usize { pieces.iter().map(|piece| piece.text.width()).sum() };
    let room = width / 2;
    let mut pieces = links;
    if wide(&pieces) > room {
        // The mark and the number alone, which say the most in the least.
        pieces.truncate(1);
        if wide(&pieces) > room {
            return Vec::new();
        }
    }
    if let Some(git) = git {
        let between = if pieces.is_empty() { 0 } else { 2 };
        if wide(&pieces) + between + git.text.width() <= room {
            if between > 0 {
                pieces.push(HeaderPiece {
                    text: " ".repeat(between),
                    style: theme.text.subdued,
                    press: None,
                });
            }
            if matches!(state.model.git_pill(), Some(GitPill::Running(_))) {
                state.session_animation_on_screen.set(true);
            }
            pieces.push(git);
        }
    }
    pieces
}

fn links_pieces(pill: &LinksPill, width: usize, theme: &Theme) -> Vec<HeaderPiece> {
    let piece = |text: String, style| HeaderPiece {
        text,
        style,
        press: Some(SemanticCommandId::LinksToggle),
    };
    let more = |more: usize| {
        let more = if more > 0 {
            format!(" +{more} ▾")
        } else {
            " ▾".to_owned()
        };
        piece(more, theme.text.subdued)
    };
    match pill {
        LinksPill::PullRequest {
            number,
            look,
            checks,
            watch,
            more: rest,
        } => {
            let mut pieces = vec![piece(
                format!("{} #{number}", look_mark(*look)),
                bold(look_style(*look, theme)),
            )];
            if let Some((_, role)) = checks {
                pieces.push(piece(
                    format!(" {}", checks_mark(*role)),
                    feedback_style(*role, theme),
                ));
            }
            if let Some((until, holding)) = watch
                && width >= WATCH_WORD_FROM
            {
                pieces.push(piece(
                    format!("{DOT}{}", until_word(*until)),
                    if *holding {
                        theme.feedback.info
                    } else {
                        theme.text.subdued
                    },
                ));
            }
            pieces.push(more(*rest));
            pieces
        }
        LinksPill::Issue { key, more: rest } => vec![
            piece(format!("⊙ {key}"), theme.feedback.success),
            more(*rest),
        ],
    }
}

fn git_piece(state: &TuiState, pill: &GitPill, width: usize, theme: &Theme) -> HeaderPiece {
    let (text, style) = match pill {
        GitPill::Running(phase) => (
            format!("[{} {phase}…]", spinner::frame(state.spinner_frame)),
            bold(theme.feedback.info),
        ),
        GitPill::Offer(Some(_)) if width >= ACTION_WORD_FROM => {
            (format!("[{} ▾]", pill.label()), bold(theme.accent.primary))
        }
        GitPill::Offer(Some(_)) => ("[git ▾]".to_owned(), bold(theme.accent.primary)),
        // Nothing waits to be done: it stands as a way in alone.
        GitPill::Offer(None) => ("[git ▾]".to_owned(), theme.text.subdued),
    };
    HeaderPiece {
        text,
        style,
        press: Some(SemanticCommandId::GitActionsToggle),
    }
}

/// What a Sidebar row says of its Session's work: `marked` where it has room
/// for the mark beside the number. A row the keys are on is drawn whole in
/// `highlight`.
pub(super) fn row_badge(
    badge: RowBadge,
    marked: bool,
    highlight: Option<Style>,
    theme: &Theme,
) -> Span<'static> {
    match badge {
        RowBadge::PullRequest { number, look, .. } => Span::styled(
            if marked {
                format!("{} #{number}", look_mark(look))
            } else {
                format!("#{number}")
            },
            highlight.unwrap_or_else(|| look_style(look, theme)),
        ),
        RowBadge::Unpushed(commits) => Span::styled(
            format!("↑{commits}"),
            highlight.unwrap_or(theme.text.subdued),
        ),
    }
}

/// How many rows the card beneath a Sidebar of one-line rows takes of a
/// column `height` tall: none where the open Session links no pull request.
pub(super) fn card_height(state: &TuiState, height: u16) -> u16 {
    let shown = state.settings().sidebar.row_density == crate::protocol::SidebarRowDensity::Compact
        && height >= CARD_FROM
        && state.model.open_row_pull_request().is_some();
    if shown { CARD_ROWS } else { 0 }
}

/// Draws what a one-line row has no room for of the open Session's pull
/// request, across the foot of the Sidebar.
pub(super) fn render_card(frame: &mut Frame<'_>, state: &TuiState, area: Rect, theme: &Theme) {
    let Some(card) = state.model.open_row_pull_request() else {
        return;
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.border.subdued)
        .title(Span::styled(" Pull request ", theme.text.subdued))
        .style(theme.surface.elevated);
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let width = usize::from(inner.width);
    let mark = format!("{} #{} ", look_mark(card.look), card.number);
    let title = truncate_to_width(&card.title, width.saturating_sub(mark.width()));
    let lines = vec![
        rows::cleaned(&Line::from(vec![
            Span::styled(mark, look_style(card.look, theme)),
            Span::styled(title, theme.text.primary),
        ])),
        match card.checks {
            Some((words, role)) => Line::styled(
                truncate_to_width(&format!("{} {words}", checks_mark(role)), width),
                feedback_style(role, theme),
            ),
            None => Line::styled("No checks", theme.text.subdued),
        },
        Line::styled(
            truncate_to_width(&card.watch, width),
            if card.holding {
                theme.feedback.info
            } else {
                theme.text.subdued
            },
        ),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The pull request the next Session begins from, as it stands above the
/// Landing's composer: whole, over as many rows as it takes, since with
/// nothing written it is what the Session is asked.
pub(super) struct LandingPullRequestRows {
    pub(super) rows: Vec<Line<'static>>,
    /// The row and the columns of it a press takes it off by.
    pub(super) detach: (usize, std::ops::Range<usize>),
}

pub(super) fn landing_rows(
    state: &TuiState,
    width: usize,
    theme: &Theme,
) -> Option<LandingPullRequestRows> {
    const DETACH: &str = "[×]";
    let pull_request = state.model.landing().pull_request()?;
    let look = pull_request.look;
    let words = format!(
        "{} #{}{DOT}checkout  {}",
        look_mark(look),
        pull_request.number,
        pull_request.title
    );
    let mut rows =
        wrapped::<WorkTarget>(words.trim_end(), bold(look_style(look, theme)), width, None)
            .into_iter()
            .map(|row| row.line)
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
    let detach = (rows.len() - 1, from..from + DETACH.width());
    if let Some(note) = pull_request.note {
        rows.extend(
            wrapped::<WorkTarget>(note, theme.feedback.warning, width, None)
                .into_iter()
                .map(|row| row.line),
        );
    }
    Some(LandingPullRequestRows { rows, detach })
}

/// Draws whichever sheet stands open over the main view.
pub(super) fn render_work(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let work = state.model.work();
    let Some(sheet) = work.sheet() else {
        return;
    };
    let (wide, tall) = match sheet {
        WorkSheet::Links(_) | WorkSheet::Watches(_) => (88, 26),
        WorkSheet::Actions(_) => (96, 32),
        WorkSheet::CheckOut(_) => (80, 22),
    };
    let area = centered_rect(
        main,
        main.width.saturating_sub(2).min(wide),
        main.height.saturating_sub(2).min(tall),
    );
    let width = usize::from(area.width.saturating_sub(2));
    let drawn = match sheet {
        WorkSheet::Watches(sheet) => watches_sheet(work, sheet, width, theme),
        WorkSheet::Links(sheet) => {
            let Some(links) = state.model.shown_links() else {
                return;
            };
            match &sheet.form {
                Some(form) => link_form(state, form, width, theme),
                None => links_sheet(work, &links, width, theme),
            }
        }
        WorkSheet::Actions(sheet) => {
            let Some(reading) = work.actions_reading() else {
                return;
            };
            match work.run(&sheet.place.at) {
                Some(run) => {
                    let height = usize::from(area.height.saturating_sub(2));
                    run_sheet(state, run, &reading, (width, height), theme)
                }
                None => actions_sheet(state, &reading, width, theme),
            }
        }
        WorkSheet::CheckOut(sheet) => checkout_sheet(state, sheet, width, theme),
    };
    // What a key pressed now would do is told to the model once a frame has
    // drawn it whole, with nothing standing over it. What a press is answered
    // with has its room whether or not anything is said there, or saying it
    // would be what keeps the next from confirming.
    let mut drawn = drawn;
    if let Some(plan) = work.action_plan() {
        let said = notice_rows(work, width, theme).len();
        let needs = drawn.head.len() + drawn.foot.len() - said + NOTICE_ROWS;
        if usize::from(area.height.saturating_sub(2)) > needs {
            if state.work_holds_keys() {
                state.work.drew_plan(plan, state.session_now());
            }
        } else if work.text_field().is_none() {
            drawn.foot = vec![
                Row::styled(
                    truncate_to_width(TOO_SMALL, width),
                    bold(theme.feedback.warning),
                ),
                Row::styled("Esc close", theme.text.subdued),
            ];
        }
    }
    state.work.drawn.set(true);
    let surface = SheetSurface {
        targets: &state.work.targets,
        first: &state.work.first,
        itself: WorkTarget::Sheet,
        selection: SelectionSurface::Work,
        holds_keys: state.work_holds_keys(),
    };
    rows::draw_sheet(frame, state, &surface, area, drawn, theme);
}

/// What the sheet last had to say, above the keys it answers to.
fn noticed_foot(
    work: &PullRequestWork,
    said: Vec<Row>,
    keys: &str,
    width: usize,
    theme: &Theme,
) -> Vec<Row> {
    let mut rows = vec![Row::default()];
    rows.extend(said);
    rows.extend(notice_rows(work, width, theme));
    rows.extend(wrapped(keys, theme.text.subdued, width, None));
    rows
}

fn notice_rows(work: &PullRequestWork, width: usize, theme: &Theme) -> Vec<Row> {
    work.notice().map_or_else(Vec::new, |notice| {
        let style = feedback_style(notice.role, theme);
        let said = wrapped(&notice.text, style, width, None);
        bounded(said, NOTICE_ROWS, width).0
    })
}

/// What `plan` does, a row for each step of it, one too long for its row
/// ending in an ellipsis; and whether any was, the whole of it then being for
/// [`whole_plan`] to say.
fn plan_rows(plan: &ActionPlan, width: usize, theme: &Theme) -> (Vec<Row>, bool) {
    let steps = plan.steps();
    let cut = steps.iter().any(|step| step.width() > width);
    let rows = steps
        .iter()
        .map(|step| Row::styled(truncate_to_width(step, width), theme.text.primary))
        .collect();
    (rows, cut)
}

/// The whole of what `plan` does, over as many rows as it takes.
fn whole_plan(plan: &ActionPlan, width: usize, theme: &Theme) -> Vec<Row> {
    let mut rows = plan
        .steps()
        .iter()
        .flat_map(|step| wrapped(step, theme.text.primary, width, None))
        .collect::<Vec<_>>();
    rows.push(Row::default());
    rows
}

/// Every file `files` names, under how many there are.
fn file_list(files: &[ChangedFile], width: usize, theme: &Theme) -> Vec<Row> {
    let mut rows = vec![Row::styled(
        format!("Everything to commit ({})", files.len()),
        bold(theme.text.primary),
    )];
    rows.extend(files.iter().flat_map(|file| {
        let words = format!("  {} {}", change_letter(file.change), file.shown());
        wrapped(&words, theme.text.subdued, width, None)
    }));
    rows
}

/// The first `most` of `rows`, each `width` wide, the last of them saying that
/// there are more where there are; and whether any were cut.
fn bounded(mut rows: Vec<Row>, most: usize, width: usize) -> (Vec<Row>, bool) {
    let cut = rows.len() > most;
    if cut {
        rows.truncate(most);
        if let Some(last) = rows.last_mut() {
            let style = last
                .line
                .spans
                .first()
                .map_or(last.line.style, |span| span.style);
            let words = truncate_to_width(&last.line.to_string(), width.saturating_sub(2));
            last.line = Line::styled(format!("{} …", words.trim_end_matches('…')), style);
        }
    }
    (rows, cut)
}

/// A key and what it does, pressed for it.
fn key_chip(key: &str, words: &str, style: Style, target: WorkTarget) -> Chip {
    chip(format!("[{key}] {words}"), style).acting(target)
}

fn lead(focused: bool) -> &'static str {
    if focused { "› " } else { "  " }
}

fn watches_sheet(
    work: &PullRequestWork,
    sheet: &shaman_client_model::pull_request_work::WatchesSheet,
    width: usize,
    theme: &Theme,
) -> DrawnSheet {
    let mut rows = Vec::new();
    let mut focus = None;
    if let Some(message) = sheet.empty_message() {
        rows.extend(wrapped(message, theme.text.subdued, width, None));
    }
    for (index, watch) in sheet.rows.iter().enumerate() {
        let from = rows.len();
        let selected = sheet.selected == index;
        let style = if selected {
            bold(theme.accent.primary)
        } else {
            theme.text.primary
        };
        let target = WorkTarget::FocusWatch(watch.id.clone());
        rows.extend(wrapped(
            &format!("{}{}", lead(selected), watch.description),
            style,
            width,
            Some(&target),
        ));
        let mut actions =
            vec![chip(format!("  {}", watch.status), theme.text.subdued).acting(target)];
        if watch.url.is_some() {
            actions.push(key_chip(
                "o",
                "Open",
                theme.accent.primary,
                WorkTarget::OpenWatch(watch.id.clone()),
            ));
        }
        if sheet.can_stop && !sheet.busy() {
            actions.push(key_chip(
                "x",
                "Stop watching",
                theme.accent.primary,
                WorkTarget::StopWatch(watch.id.clone()),
            ));
        }
        rows.extend(chip_rows(actions, "  ", theme.text.subdued, width));
        if selected {
            focus = Some((from, rows.len().saturating_sub(1)));
        }
        rows.push(Row::default());
    }
    let refresh = if sheet.busy() {
        chip("Updating…", theme.text.subdued)
    } else {
        key_chip(
            "r",
            "Refresh",
            theme.accent.primary,
            WorkTarget::RefreshWatches,
        )
    };
    DrawnSheet {
        title: "Watches".to_owned(),
        head: chip_rows(
            vec![chip(sheet.hint(), theme.text.subdued), refresh],
            "  ",
            theme.text.subdued,
            width,
        ),
        rows,
        focus,
        field: None,
        foot: noticed_foot(
            work,
            Vec::new(),
            if sheet.can_stop {
                "j/k move · o open · x stop watching · r refresh · Esc close"
            } else {
                "j/k move · o open · r refresh · Esc close"
            },
            width,
            theme,
        ),
    }
}

fn links_sheet(
    work: &PullRequestWork,
    links: &SessionLinks,
    width: usize,
    theme: &Theme,
) -> DrawnSheet {
    let mut drawn = Vec::new();
    let mut focus = None;
    if links.is_empty() {
        drawn.extend(wrapped(
            &format!("{NOTHING_LINKED}. Press a to link one, or Ctrl+X C to open a pull request."),
            theme.text.subdued,
            width,
            None,
        ));
    }
    for card in work.pull_request_cards(links) {
        let from = drawn.len();
        card_rows(&card, width, theme, &mut drawn);
        if card.focused {
            focus = Some((from, drawn.len() - 1));
        }
    }
    let issues = work.issue_cards(links);
    if !issues.is_empty() && !links.pull_requests.is_empty() {
        drawn.push(Row::default());
    }
    for card in issues {
        if card.focused {
            focus = Some((drawn.len(), drawn.len()));
        }
        let key = LinkKey::Issue(card.issue.clone());
        let style = if card.focused {
            bold(theme.accent.primary)
        } else {
            theme.text.primary
        };
        let tail = match (&card.state, card.changing) {
            (_, true) => format!("{DOT}Unlinking…"),
            (Some((name, _)), false) => format!("{DOT}{name}"),
            (None, false) => String::new(),
        };
        let mark = format!("{}⊙ {} ", lead(card.focused), card.key);
        let title = truncate_to_width(
            &card.title,
            width.saturating_sub(mark.width() + tail.width()),
        );
        let open = card.state.as_ref().is_none_or(|(_, open)| *open);
        drawn.push(
            Row {
                line: Line::from(vec![
                    Span::styled(
                        mark,
                        if open {
                            theme.feedback.success
                        } else {
                            theme.text.subdued
                        },
                    ),
                    Span::styled(title, style),
                    Span::styled(tail, theme.text.subdued),
                ]),
                ..Row::default()
            }
            .acting(WorkTarget::Link(key)),
        );
    }
    DrawnSheet {
        title: LINKS_AND_WATCHES.to_owned(),
        head: {
            let mut head = chip_rows(
                vec![
                    chip(
                        format!(
                            "Pull requests ({}){DOT}Issues ({})",
                            links.pull_requests.len(),
                            links.issues.len()
                        ),
                        theme.text.subdued,
                    ),
                    key_chip("a", "+ Link…", theme.accent.primary, WorkTarget::AddLink),
                ],
                "  ",
                theme.text.subdued,
                width,
            );
            head.push(Row::default());
            head
        },
        rows: drawn,
        focus,
        field: None,
        foot: noticed_foot(
            work,
            Vec::new(),
            "j/k move · w watch · u until · e checks · o open · x unlink · a link · r refresh · \
             Esc close",
            width,
            theme,
        ),
    }
}

/// A linked pull request: what it is, how it stands, and how it is watched.
fn card_rows(card: &PullRequestCard, width: usize, theme: &Theme, drawn: &mut Vec<Row>) {
    let key = LinkKey::PullRequest(card.pull_request.clone());
    let mark = format!(
        "{}{} #{} ",
        lead(card.focused),
        look_mark(card.look),
        card.pull_request.number
    );
    let tail = format!("{DOT}{}{DOT}{}", card.look.word(), card.source);
    let tail = if mark.width() + tail.width() + 12 <= width {
        tail
    } else {
        String::new()
    };
    let title = truncate_to_width(
        &card.title,
        width.saturating_sub(mark.width() + tail.width()),
    );
    drawn.push(
        Row {
            line: Line::from(vec![
                Span::styled(mark, bold(look_style(card.look, theme))),
                Span::styled(
                    title,
                    if card.focused {
                        bold(theme.accent.primary)
                    } else {
                        theme.text.primary
                    },
                ),
                Span::styled(tail, theme.text.subdued),
            ]),
            ..Row::default()
        }
        .acting(WorkTarget::Link(key.clone())),
    );
    const INDENT: usize = 4;
    let room = width.saturating_sub(INDENT);
    let indented = |rows: Vec<Row>, drawn: &mut Vec<Row>| {
        for mut row in rows {
            row.line.spans.insert(0, Span::raw(" ".repeat(INDENT)));
            for (from, to, _) in &mut row.targets {
                *from = from.saturating_add(INDENT);
                *to = to.saturating_add(INDENT);
            }
            drawn.push(row);
        }
    };
    let mut facts: Vec<Chip> = Vec::new();
    if let Some((head, base)) = &card.branches {
        let half = room.saturating_sub(3) / 2;
        facts.push(chip(
            format!(
                "{} → {}",
                truncate_to_width(head, half),
                truncate_to_width(base, half)
            ),
            theme.text.subdued,
        ));
    }
    match card.checks {
        Some((words, role)) => facts.push(chip(
            format!("{} {words}", checks_mark(role)),
            feedback_style(role, theme),
        )),
        None => facts.push(chip("no checks", theme.text.subdued)),
    }
    for (words, role) in [card.review, card.mergeability].into_iter().flatten() {
        facts.push(chip(words, feedback_style(role, theme)));
    }
    indented(chip_rows(facts, DOT, theme.text.subdued, room), drawn);

    let act = |act: LinkAct| WorkTarget::LinkAct(key.clone(), act);
    let mut watch: Vec<Chip> = vec![chip(
        &card.watch.words,
        if card.watch.holding {
            bold(theme.feedback.info)
        } else {
            theme.text.subdued
        },
    )];
    if let Some(until) = card.watch.until {
        let word = |each: PullRequestWatchUntil| {
            let words = if each == PullRequestWatchUntil::Checks {
                format!("until: {}", until_word(each))
            } else {
                format!("| {}", until_word(each))
            };
            chip(
                words,
                if each == until {
                    bold(theme.accent.primary)
                } else {
                    theme.text.subdued
                },
            )
            .acting(act(LinkAct::Until))
        };
        watch.push(word(PullRequestWatchUntil::Checks));
        watch.push(word(PullRequestWatchUntil::Merged));
    }
    if card.changing {
        watch.push(chip("Changing…", theme.feedback.info));
    } else {
        watch.push(key_chip(
            "w",
            if card.watch.until.is_some() {
                "Stop watching"
            } else {
                "Watch"
            },
            theme.accent.primary,
            act(LinkAct::Watch),
        ));
    }
    watch.push(key_chip(
        "e",
        if card.expanded.is_some() {
            "Hide checks"
        } else {
            "Checks"
        },
        theme.text.subdued,
        act(LinkAct::Checks),
    ));
    indented(chip_rows(watch, " ", theme.text.subdued, room), drawn);

    match &card.expanded {
        None => {}
        Some(ChecksReading::Reading) => indented(
            vec![Row::styled("Reading its checks…", theme.text.subdued)],
            drawn,
        ),
        Some(ChecksReading::Unknown(why)) => {
            indented(wrapped(why, theme.feedback.warning, room, None), drawn);
        }
        Some(ChecksReading::Checks(checks)) if checks.is_empty() => indented(
            vec![Row::styled("No checks are listed", theme.text.subdued)],
            drawn,
        ),
        Some(ChecksReading::Checks(checks)) => {
            let rows = checks
                .iter()
                .map(|check| {
                    let style = check
                        .role
                        .map_or(theme.text.subdued, |role| feedback_style(role, theme));
                    let mark = check.role.map_or("–", checks_mark);
                    let tail = if check.required {
                        format!("  {}{DOT}required", check.word)
                    } else {
                        format!("  {}", check.word)
                    };
                    let name =
                        truncate_to_width(&check.name, room.saturating_sub(2 + tail.width()));
                    Row {
                        line: Line::from(vec![
                            Span::styled(format!("{mark} "), style),
                            Span::styled(name, theme.text.primary),
                            Span::styled(tail, theme.text.subdued),
                        ]),
                        ..Row::default()
                    }
                })
                .collect();
            indented(rows, drawn);
        }
    }
}

/// A field of one line, what it shows while nothing is written in it, and
/// where its caret falls.
fn line_field(
    state: &TuiState,
    field: WorkField,
    text: &str,
    placeholder: &str,
    label: &str,
    width: usize,
    theme: &Theme,
) -> (Vec<Row>, (usize, usize)) {
    let caret = state.work.caret_in(field, text);
    let (mut rows, at) =
        rows::field_rows(text, caret, label, width, &state.work.field_width, theme);
    if text.is_empty()
        && let Some(row) = rows.first_mut()
    {
        let room = width.saturating_sub(label.width());
        row.line.push_span(Span::styled(
            truncate_to_width(placeholder, room),
            theme.form_field.placeholder,
        ));
    }
    (rows, at)
}

fn link_form(state: &TuiState, form: &LinkForm, width: usize, theme: &Theme) -> DrawnSheet {
    const LABEL: &str = "Reference: ";
    let (field, caret) = line_field(
        state,
        WorkField::LinkReference,
        &form.reference,
        form.kind.placeholder(),
        LABEL,
        width,
        theme,
    );
    let mut head = chip_rows(
        [LinkKind::PullRequest, LinkKind::Issue]
            .into_iter()
            .map(|kind| {
                let chosen = kind == form.kind;
                let marked = format!("({}) {}", if chosen { "●" } else { " " }, kind.label());
                let chip = chip(
                    marked,
                    if chosen {
                        bold(theme.accent.primary)
                    } else {
                        theme.text.subdued
                    },
                );
                if chosen {
                    chip
                } else {
                    chip.acting(WorkTarget::LinkKind)
                }
            })
            .collect(),
        "   ",
        theme.text.subdued,
        width,
    );
    head.push(Row::default());
    let problem = form
        .problem
        .as_ref()
        .map(|problem| guidance_words(problem, ""));
    DrawnSheet {
        title: "Link to this session".to_owned(),
        head,
        rows: field,
        focus: None,
        field: Some(Field {
            in_head: false,
            row: 0,
            indent: LABEL.width(),
            caret,
        }),
        foot: foot(
            problem.as_deref(),
            form.is_under_way().then_some("Linking…"),
            "Enter link · Tab pull request or issue · Esc back",
            width,
            theme,
        ),
    }
}

/// What an action goes through, each phase by how it stands.
fn phase_row(steps: Vec<(String, Style)>, theme: &Theme) -> Row {
    let mut spans = vec![Span::styled("Phases: ", theme.text.subdued)];
    for (place, (words, style)) in steps.into_iter().enumerate() {
        if place > 0 {
            spans.push(Span::styled(" → ", theme.text.subdued));
        }
        spans.push(Span::styled(words, style));
    }
    Row {
        line: Line::from(spans),
        ..Row::default()
    }
}

const fn change_letter(change: WorkingTreeChange) -> &'static str {
    match change {
        WorkingTreeChange::Added => "A",
        WorkingTreeChange::Modified => "M",
        WorkingTreeChange::Deleted => "D",
        WorkingTreeChange::Renamed => "R",
        WorkingTreeChange::Copied => "C",
        WorkingTreeChange::TypeChanged => "T",
        WorkingTreeChange::Unmerged => "U",
        WorkingTreeChange::Unknown => "?",
    }
}

fn actions_sheet(
    state: &TuiState,
    reading: &ActionsReading<'_>,
    width: usize,
    theme: &Theme,
) -> DrawnSheet {
    let work = state.model.work();
    let mut head = chip_rows(
        ACTIONS
            .into_iter()
            .enumerate()
            .map(|(place, action)| {
                key_chip(
                    &(place + 1).to_string(),
                    action_label(action),
                    if action == reading.action {
                        theme.selection.focused
                    } else {
                        theme.text.subdued
                    },
                    WorkTarget::Action(action),
                )
            })
            .collect(),
        " ",
        theme.text.subdued,
        width,
    );
    head.push(Row::default());
    let commits = reading.action.commits();
    let opens = reading.action.creates_pull_request();
    let toggle = |key: &str, words: &str, on: bool, option| {
        key_chip(
            key,
            &format!("[{}] {words}", if on { "x" } else { " " }),
            if on {
                theme.accent.primary
            } else {
                theme.text.subdued
            },
            WorkTarget::Option(option),
        )
    };
    let mut options: Vec<Chip> = Vec::new();
    if commits {
        options.push(toggle(
            "b",
            "New branch",
            reading.makes_branch,
            WorkOption::FeatureBranch,
        ));
    }
    if opens {
        options.push(toggle("d", "Draft", reading.draft, WorkOption::Draft));
        options.push(key_chip(
            "B",
            &format!("Base: {}", reading.base),
            theme.text.primary,
            WorkTarget::Option(WorkOption::Base),
        ));
    }
    if let Some(files) = &reading.files {
        let (words, style) = match &files.chosen {
            Some(chosen) => (
                format!("Files: selected ({}/{})", chosen.count, files.total),
                theme.feedback.info,
            ),
            None => (
                format!("Files: all changes ({})", files.total),
                theme.text.subdued,
            ),
        };
        options.push(key_chip(
            "f",
            &words,
            style,
            WorkTarget::Option(WorkOption::Files),
        ));
    }
    if !options.is_empty() {
        head.extend(chip_rows(options, "  ", theme.text.subdued, width));
    }
    head.push(phase_row(
        reading
            .phases
            .iter()
            .map(|phase| (format!("○ {}", phase_label(*phase)), theme.text.primary))
            .collect(),
        theme,
    ));
    let plan = work.action_plan();
    let mut drawn = Vec::new();
    if let Some(plan) = &plan {
        let (rows, cut) = plan_rows(plan, width, theme);
        head.extend(rows);
        if cut {
            drawn.extend(whole_plan(plan, width, theme));
        }
    }
    head.push(Row::default());

    let mut focus = None;
    let mut field = None;
    if let Some((words, role)) = &reading.standing {
        drawn.extend(wrapped(words, feedback_style(*role, theme), width, None));
    }
    if let Some(base) = reading.editing_base {
        const LABEL: &str = "Merge into: ";
        let (rows, caret) = line_field(
            state,
            WorkField::BaseBranch,
            base,
            "blank for the branch this one was made from",
            LABEL,
            width,
            theme,
        );
        field = Some((drawn.len(), LABEL.width(), caret));
        drawn.extend(rows);
        drawn.extend(suggested_bases(reading, width, theme));
        drawn.push(Row::default());
    }
    if let Some(files) = reading
        .files
        .as_ref()
        .and_then(|files| files.chosen.as_ref())
    {
        for file in files.rows() {
            if file.focused && field.is_none() {
                focus = Some((drawn.len(), drawn.len()));
            }
            let words = format!(
                "{}[{}] {} {}",
                lead(file.focused),
                if file.selected { "x" } else { " " },
                change_letter(file.change),
                file.shown
            );
            drawn.push(
                Row::styled(
                    truncate_to_width(&words, width),
                    if file.focused {
                        bold(theme.accent.primary)
                    } else if file.selected {
                        theme.text.primary
                    } else {
                        theme.text.subdued
                    },
                )
                .acting(WorkTarget::File(file.path.clone())),
            );
        }
        drawn.push(Row::default());
    }
    let mut written =
        |drawn: &mut Vec<Row>, which: WorkField, text: &str, editing: bool, writing: bool| {
            const INDENT: &str = "  ";
            if editing {
                let caret = state.work.caret_in(which, text);
                let (rows, caret) =
                    rows::field_rows(text, caret, INDENT, width, &state.work.field_width, theme);
                field = Some((drawn.len(), INDENT.width(), caret));
                drawn.extend(rows);
                return;
            }
            let (words, style) = match (text.trim().is_empty(), writing) {
                (true, true) => (WRITING, theme.text.subdued),
                (true, false) => (WRITTEN_AS_IT_RUNS, theme.form_field.placeholder),
                (false, _) => (text, theme.text.primary),
            };
            let target = WorkTarget::Field(which);
            drawn.extend(
                wrapped(words, style, width.saturating_sub(2), Some(&target))
                    .into_iter()
                    .map(|mut row| {
                        row.line.spans.insert(0, Span::raw(INDENT));
                        row
                    }),
            );
        };
    let heading =
        |drawn: &mut Vec<Row>,
         words: &str,
         key: &str,
         which: WorkField,
         standing: &shaman_client_model::pull_request_work::CopyStanding| {
            let mut chips = vec![chip(words, bold(theme.text.primary))];
            if let Some(follows) = standing.follows {
                chips.push(chip(format!("({follows})"), theme.text.subdued));
            }
            chips.extend([
                key_chip(key, "edit", theme.text.subdued, WorkTarget::Field(which)),
                key_chip(
                    "r",
                    "Regenerate",
                    theme.text.subdued,
                    WorkTarget::Option(WorkOption::WriteAgain),
                ),
            ]);
            if standing.writing {
                chips.push(chip(WRITING, theme.feedback.info));
            }
            drawn.extend(chip_rows(chips, "  ", theme.text.subdued, width));
            if let Some(note) = &standing.note {
                drawn.extend(wrapped(note, theme.feedback.warning, width, None));
            }
        };
    if let Some((message, standing)) = &reading.message {
        heading(
            &mut drawn,
            "Commit message",
            "e",
            WorkField::CommitMessage,
            standing,
        );
        written(
            &mut drawn,
            WorkField::CommitMessage,
            message.text,
            message.editing,
            standing.writing,
        );
        drawn.push(Row::default());
    }
    if let Some((title, body, standing)) = &reading.pull_request {
        heading(
            &mut drawn,
            "Pull request",
            "p",
            WorkField::PullRequestTitle,
            standing,
        );
        if let Some(template) = &reading.template {
            drawn.push(Row::styled(
                truncate_to_width(&format!("Follows {template}"), width),
                theme.text.subdued,
            ));
        }
        for (label, which, copy) in [
            ("Title", WorkField::PullRequestTitle, title),
            ("Description", WorkField::PullRequestBody, body),
        ] {
            drawn.push(Row::styled(label, theme.text.subdued));
            written(&mut drawn, which, copy.text, copy.editing, standing.writing);
        }
    }
    if !commits && !opens {
        let branch = reading.branch.as_deref().unwrap_or("this branch");
        drawn.extend(wrapped(
            &match reading.unpushed {
                0 => format!("Pushes {branch}"),
                1 => format!("Pushes 1 commit on {branch}"),
                commits => format!("Pushes {commits} commits on {branch}"),
            },
            theme.text.primary,
            width,
            None,
        ));
    }
    if let Some(files) = reading
        .files
        .as_ref()
        .filter(|files| files.chosen.is_none() && files.total > 0)
    {
        drawn.push(Row::default());
        drawn.extend(file_list(&files.changed, width, theme));
    }
    let mut said = Vec::new();
    if let Some(refusal) = &reading.refusal
        && work.notice().is_none_or(|notice| notice.text != *refusal)
    {
        said.extend(wrapped(refusal, theme.feedback.warning, width, None));
    }
    let run = format!("Enter {}", action_verb(reading.action));
    said.push(
        Row::styled(
            run,
            if plan.is_none() {
                theme.text.subdued
            } else {
                bold(theme.accent.primary)
            },
        )
        .acting(WorkTarget::Submit),
    );
    let keys = if reading.editing_base.is_some() {
        "Enter or Esc done"
    } else if field.is_some() {
        "Tab next field · Ctrl+S or Esc done"
    } else if reading
        .files
        .as_ref()
        .is_some_and(|files| files.chosen.is_some())
    {
        "j/k file · Space choose · f all changes · PgDn scroll · Esc close"
    } else {
        "1-5 or ←/→ action · e/p edit · r regenerate · j/k scroll · Esc close"
    };
    DrawnSheet {
        title: titled(reading),
        head,
        rows: drawn,
        focus: field
            .map(|(row, _, caret): (usize, usize, (usize, usize))| (row + caret.1, row + caret.1))
            .or(focus.filter(|_| state.work.follows_file.get())),
        field: field.map(|(row, indent, caret)| Field {
            in_head: false,
            row,
            indent,
            caret,
        }),
        foot: noticed_foot(work, said, keys, width, theme),
    }
}

/// The branches known to be there to merge into, beneath the field one is
/// written in: Tab takes the first.
fn suggested_bases(reading: &ActionsReading<'_>, width: usize, theme: &Theme) -> Vec<Row> {
    if reading.base_suggestions.is_empty() {
        return Vec::new();
    }
    let mut chips = vec![chip("Tab takes the first:", theme.text.subdued)];
    chips.extend(reading.base_suggestions.iter().map(|branch| {
        chip(truncate_to_width(branch, width), theme.accent.primary)
            .acting(WorkTarget::Base(branch.clone()))
    }));
    chip_rows(chips, "  ", theme.text.subdued, width)
}

fn titled(reading: &ActionsReading<'_>) -> String {
    match &reading.branch {
        Some(branch) => format!("{GIT_ACTIONS}{DOT}{}", truncate_to_width(branch, 48)),
        None => GIT_ACTIONS.to_owned(),
    }
}

/// How a line of an action's output is led and drawn.
fn output_look(kind: OutputKind, theme: &Theme) -> (&'static str, Style) {
    match kind {
        OutputKind::Said => ("", theme.feedback.info),
        OutputKind::Failed => ("", theme.feedback.error),
        OutputKind::Stdout | OutputKind::Stderr => ("  ", theme.text.primary),
    }
}

/// An action as it runs, and what it came to: its phases, what its hooks
/// write, and what may be done of it now.
fn run_sheet(
    state: &TuiState,
    run: &ActionRun,
    reading: &ActionsReading<'_>,
    (width, height): (usize, usize),
    theme: &Theme,
) -> DrawnSheet {
    let work = state.model.work();
    let plan = work.action_plan();
    let mut head = vec![
        Row::styled(action_label(run.action()), bold(theme.text.primary)),
        phase_row(
            run.phases()
                .iter()
                .map(|step| {
                    let (mark, style) = match step.standing {
                        PhaseStanding::Waiting => ("○", theme.text.subdued),
                        PhaseStanding::Running => {
                            state.session_animation_on_screen.set(true);
                            (
                                spinner::frame(state.spinner_frame),
                                bold(theme.feedback.info),
                            )
                        }
                        PhaseStanding::Done => ("✓", theme.feedback.success),
                        PhaseStanding::Failed => ("✗", bold(theme.feedback.error)),
                        PhaseStanding::Cancelled => ("×", bold(theme.feedback.warning)),
                    };
                    (format!("{mark} {}", phase_label(step.phase)), style)
                })
                .collect(),
            theme,
        ),
    ];
    // What trying again does, the whole of it atop what is scrolled where it
    // is cut here, and the files it commits.
    let mut above = Vec::new();
    if let Some(plan) = &plan {
        let (rows, cut) = plan_rows(plan, width, theme);
        head.extend(rows);
        if cut {
            above.extend(whole_plan(plan, width, theme));
        }
        if plan.action().commits() {
            above.extend(file_list(&plan.files(), width, theme));
            above.push(Row::default());
        }
    }
    head.push(Row::default());
    let outcome = run
        .outcome_lines()
        .into_iter()
        .flat_map(|(words, role)| wrapped(&words, feedback_style(role, theme), width, None))
        .collect::<Vec<_>>();
    let mut why = Vec::new();
    let mut said = Vec::new();
    let mut chips: Vec<Chip> = Vec::new();
    let words_again = |chips: &mut Vec<Chip>| {
        if reading.message.is_some() {
            chips.push(key_chip(
                "e",
                "edit the message",
                theme.text.subdued,
                WorkTarget::Field(WorkField::CommitMessage),
            ));
        }
        if reading.pull_request.is_some() {
            chips.push(key_chip(
                "p",
                "edit the pull request",
                theme.text.subdued,
                WorkTarget::Field(WorkField::PullRequestTitle),
            ));
            chips.push(key_chip(
                "B",
                &format!("Base: {}", reading.base),
                theme.text.subdued,
                WorkTarget::Option(WorkOption::Base),
            ));
        }
    };
    let keys = match run.standing() {
        RunStanding::Starting | RunStanding::Running { stopping: false } => {
            chips.push(key_chip(
                "Esc",
                "Cancel",
                bold(theme.feedback.warning),
                WorkTarget::Cancel,
            ));
            "What's done already stays done · j/k scroll · Ctrl+X C hide"
        }
        RunStanding::Running { stopping: true } => {
            said.push(Row::styled("Stopping…", theme.feedback.warning));
            "j/k scroll · Esc hide"
        }
        RunStanding::Finished => {
            if run.opened().is_some() {
                chips.push(key_chip(
                    "o",
                    "Open on GitHub",
                    bold(theme.accent.primary),
                    WorkTarget::OpenCreated,
                ));
            }
            chips.push(key_chip(
                "Esc",
                "Close",
                theme.text.subdued,
                WorkTarget::Close,
            ));
            "j/k scroll"
        }
        standing @ (RunStanding::Failed(_) | RunStanding::Lost(_)) => {
            let (words, role) = match standing {
                RunStanding::Failed(error) if error.kind == GitActionErrorKind::Cancelled => {
                    ("Cancelled".to_owned(), StatusRole::Warning)
                }
                RunStanding::Failed(error) => {
                    let mut words = error.message.clone();
                    if let Some(first) = words.get(..1) {
                        let first = first.to_uppercase();
                        words.replace_range(..1, &first);
                    }
                    (words, StatusRole::Error)
                }
                RunStanding::Lost(why) => (why.clone(), StatusRole::Warning),
                _ => unreachable!("only one that stopped is here"),
            };
            // The whole of it stands at the end of what is scrolled.
            why = wrapped(&words, feedback_style(role, theme), width, None);
            let at = run.place_at();
            if plan.is_none()
                && let Some(refusal) = work.retry_refusal(at)
            {
                let refusal = wrapped(&refusal, theme.feedback.warning, width, None);
                said.extend(bounded(refusal, NOTICE_ROWS, width).0);
            }
            match work.next_try(at) {
                Some(NextTry::From(phase)) => chips.push(key_chip(
                    "r",
                    &format!("Retry from {}", phase_label(phase)),
                    if plan.is_some() {
                        bold(theme.accent.primary)
                    } else {
                        theme.text.subdued
                    },
                    WorkTarget::Retry,
                )),
                Some(NextTry::AskAgain) => chips.push(key_chip(
                    "r",
                    "Ask again what became of it",
                    bold(theme.accent.primary),
                    WorkTarget::Retry,
                )),
                None => {}
            }
            chips.push(key_chip(
                "n",
                "Set out another",
                theme.text.subdued,
                WorkTarget::SetOutAgain,
            ));
            words_again(&mut chips);
            "What's done already stays done · j/k scroll · Esc close"
        }
    };
    if !chips.is_empty() {
        said.extend(chip_rows(chips, "  ", theme.text.subdued, width));
    }
    // What it did and why it stopped share what room the rest leaves, so that
    // what may be done of it now is always there to be read.
    let keys_rows = wrapped::<WorkTarget>(keys, theme.text.subdued, width, None).len();
    let taken = head.len() + 1 + said.len() + NOTICE_ROWS + keys_rows + BODY_LEAST;
    let room = height.saturating_sub(taken);
    let (why, _) = bounded(why, ERROR_ROWS.min(room.div_ceil(2)).max(1), width);
    let most = OUTCOME_ROWS.min(room.saturating_sub(why.len())).max(1);
    let (mut told, outcome_cut) = bounded(outcome.clone(), most, width);
    told.extend(why);
    told.extend(said);
    let foot = noticed_foot(work, told, keys, width, theme);

    // Its words are put right in the output's place.
    let editing = [
        reading
            .message
            .as_ref()
            .map(|(message, _)| ("Commit message", WorkField::CommitMessage, message)),
        reading
            .pull_request
            .as_ref()
            .map(|(title, _, _)| ("Title", WorkField::PullRequestTitle, title)),
        reading
            .pull_request
            .as_ref()
            .map(|(_, body, _)| ("Description", WorkField::PullRequestBody, body)),
    ]
    .into_iter()
    .flatten()
    .find(|(_, _, copy)| copy.editing)
    .map(|(label, which, copy)| (label, which, copy.text))
    .or(reading
        .editing_base
        .map(|base| ("Merge into", WorkField::BaseBranch, base)));
    if let Some((label, which, text)) = editing {
        let caret = state.work.caret_in(which, text);
        let (field, caret) =
            rows::field_rows(text, caret, "  ", width, &state.work.field_width, theme);
        let mut rows = vec![Row::styled(label, theme.text.subdued)];
        rows.extend(field);
        if which == WorkField::BaseBranch {
            rows.extend(suggested_bases(reading, width, theme));
        }
        return DrawnSheet {
            title: titled(reading),
            head,
            rows,
            focus: Some((1 + caret.1, 1 + caret.1)),
            field: Some(Field {
                in_head: false,
                row: 1,
                indent: 2,
                caret,
            }),
            foot: noticed_foot(
                work,
                Vec::new(),
                if which == WorkField::BaseBranch {
                    "Enter or Esc done"
                } else {
                    "Tab next field · Ctrl+S or Esc done"
                },
                width,
                theme,
            ),
        };
    }

    let room = height.saturating_sub(head.len() + foot.len()).max(1);
    let surface = &state.work;
    let output = run.output();
    let begins = output.let_go();
    surface.page.set(room);
    surface.first.set(0);
    let rows = if run.is_under_way() {
        // A line is a row, so that a reader part way up stays on theirs as
        // more is written.
        if surface.output_wrapped.replace(false) {
            surface.output_from.set(None);
        }
        let last = (begins + output.len()).saturating_sub(room).max(begins);
        let from = surface
            .output_from
            .get()
            .map_or(last, |from| from.clamp(begins, last));
        surface.output_span.set((begins, last));
        output
            .lines()
            .skip(from - begins)
            .take(room)
            .map(|line| {
                let (lead, style) = output_look(line.kind, theme);
                Row::styled(
                    truncate_to_width(&format!("{lead}{}", line.text), width),
                    style,
                )
            })
            .collect()
    } else {
        // Nothing more is written, so all of it may be read, however long a
        // line of it is.
        let wrapped_line = |line: &OutputLine| {
            let (lead, style) = output_look(line.kind, theme);
            let mut rows =
                wrapped::<WorkTarget>(&line.text, style, width.saturating_sub(lead.width()), None);
            for row in &mut rows {
                row.line.spans.insert(0, Span::raw(lead));
            }
            rows
        };
        if !surface.output_wrapped.replace(true)
            && let Some(from) = surface.output_from.get()
        {
            let before: usize = output
                .lines()
                .take(from.saturating_sub(begins))
                .map(|line| wrapped_line(line).len())
                .sum();
            surface.output_from.set(Some(before));
        }
        let mut rows = above;
        rows.extend(output.lines().flat_map(wrapped_line));
        if outcome_cut {
            rows.extend(outcome);
        }
        let last = rows.len().saturating_sub(room);
        let from = surface
            .output_from
            .get()
            .map_or(last, |from| from.min(last));
        surface.output_span.set((0, last));
        rows.into_iter().skip(from).take(room).collect()
    };
    DrawnSheet {
        title: titled(reading),
        head,
        rows,
        focus: None,
        field: None,
        foot,
    }
}

fn checkout_sheet(
    state: &TuiState,
    sheet: &CheckoutSheet,
    width: usize,
    theme: &Theme,
) -> DrawnSheet {
    const LABEL: &str = "Pull request: ";
    let work = state.model.work();
    let (field, caret) = line_field(
        state,
        WorkField::CheckoutReference,
        sheet.reference(),
        REFERENCE_PLACEHOLDER,
        LABEL,
        width,
        theme,
    );
    let mut head = field;
    head.push(Row::default());
    let mut rows = Vec::new();
    let mut keys = "Enter find · Esc close";
    if let Some(found) = sheet.found() {
        keys = "Enter check out · Tab destination · Esc close";
        let mark = format!("{} #{} ", look_mark(found.look), found.pull_request.number);
        rows.push(Row {
            line: Line::from(vec![
                Span::styled(mark.clone(), bold(look_style(found.look, theme))),
                Span::styled(
                    truncate_to_width(&found.title, width.saturating_sub(mark.width())),
                    bold(theme.text.primary),
                ),
            ]),
            ..Row::default()
        });
        let half = width.saturating_sub(3) / 2;
        let mut facts: Vec<Chip> = vec![
            chip(found.look.word(), look_style(found.look, theme)),
            chip(
                format!(
                    "{} → {}",
                    truncate_to_width(&found.head, half),
                    truncate_to_width(&found.base, half)
                ),
                theme.text.subdued,
            ),
        ];
        if let Some(author) = &found.author {
            facts.push(chip(format!("by {author}"), theme.text.subdued));
        }
        facts.push(match found.checks {
            Some((words, role)) => chip(
                format!("{} {words}", checks_mark(role)),
                feedback_style(role, theme),
            ),
            None => chip("no checks", theme.text.subdued),
        });
        rows.extend(chip_rows(facts, DOT, theme.text.subdued, width));
        if let Some(fork) = &found.fork {
            rows.extend(wrapped(
                &fork.words(),
                if fork.pushable {
                    theme.feedback.info
                } else {
                    theme.feedback.warning
                },
                width,
                None,
            ));
        }
        rows.push(Row::default());
        rows.push(Row::styled("Check out into", theme.text.subdued));
        for row in work.destinations() {
            let target = WorkTarget::Destination(row.destination);
            rows.push(
                Row::styled(
                    truncate_to_width(
                        &format!("  ({}) {}", if row.chosen { "●" } else { " " }, row.label),
                        width,
                    ),
                    if row.chosen {
                        bold(theme.accent.primary)
                    } else {
                        theme.text.primary
                    },
                )
                .acting(target.clone()),
            );
            if let Some(caution) = row.caution {
                rows.extend(
                    wrapped(
                        caution,
                        theme.feedback.warning,
                        width.saturating_sub(6),
                        Some(&target),
                    )
                    .into_iter()
                    .map(|mut row| {
                        row.line.spans.insert(0, Span::raw("      "));
                        row
                    }),
                );
            }
        }
    }
    let working = if sheet.is_checking_out() {
        Some("Checking it out…")
    } else if sheet.is_finding() {
        Some("Finding it…")
    } else {
        None
    };
    let problem = sheet.problem().map(|problem| guidance_words(problem, ""));
    DrawnSheet {
        title: CHECK_OUT_PULL_REQUEST.to_owned(),
        head,
        rows,
        focus: None,
        field: (!sheet.is_checking_out()).then_some(Field {
            in_head: true,
            row: 0,
            indent: LABEL.width(),
            caret,
        }),
        foot: foot(problem.as_deref(), working, keys, width, theme),
    }
}
