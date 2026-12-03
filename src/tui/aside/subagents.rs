//! The Subagents Section: the tree of Sessions the open Session belongs to,
//! its top-level Session first and every Subagent beneath the Session that
//! spawned it — working branches ahead of settled ones, newest spawn first —
//! headed by how many Subagents there are and how many of them work. A
//! Sidekick's Session presents its Subagents as any other Session does.

use crate::tui::commands::InvokeOn as _;
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::protocol::{
    ActivityStatus, ModelId, ProviderId, SessionReference, SessionTimestamp, SubagentTreeEntry,
    Waiting,
};
use crate::theme::Theme;
use shaman_client_model::providers::name_without_catalog;

use super::super::{
    commands::{SemanticCommandId, SemanticInvocation},
    provider_icons::provider_icon,
    render::{shimmered_label_spans, working_duration},
    slots::truncate_to_width,
    spinner,
    transcript::{humanized_duration, subagent_marker},
};
use super::{
    SubagentTreeReading, TreeEntry,
    section::{
        Section, SectionContext, SectionHeader, SectionRow, SectionRowKey, SectionView,
        SubagentTreeView,
    },
};

pub(in crate::tui) struct SubagentsSection;

/// What a settled Subagent's entry says in place of its time while its
/// Session is Monitoring.
const MONITORING: &str = "monitoring";

/// What the entry of a Subagent whose Remote does not answer says in place
/// of its Model and time, which it has nothing current to say of — and in
/// place of its Title, where the Remote never said one.
const NOT_ANSWERING: &str = "not answering";

impl Section for SubagentsSection {
    fn name(&self) -> &'static str {
        "Subagents"
    }

    fn view(&self, context: &SectionContext<'_>) -> Result<SectionView, String> {
        let theme = context.theme;
        let tree = match context.subagent_tree {
            SubagentTreeView::Ready(tree) => tree,
            // A tree not yet in hand is drawn blank, then says Loading in the
            // Working Indicator's shimmer once the quiet period has passed.
            SubagentTreeView::Arriving { loading } => {
                let rows = if loading {
                    vec![unpointable(Line::from(shimmered_label_spans(
                        "Loading",
                        context.shimmer.frame("Loading", context.spinner_frame),
                        theme.text.primary,
                        theme.text.subdued,
                        context.truecolor,
                    )))]
                } else {
                    Vec::new()
                };
                return Ok(self.without_tree(rows, loading));
            }
            // A tree that could not be read says so where it would stand.
            SubagentTreeView::Failed(message) => {
                let rows = wrapped(
                    &format!("Error: Could not load subagents: {message}"),
                    usize::from(context.width),
                )
                .into_iter()
                .map(|line| unpointable(Line::styled(line, theme.feedback.error)))
                .collect();
                return Ok(self.without_tree(rows, false));
            }
            // A deleted tree has nothing left to show, and nothing went wrong.
            SubagentTreeView::Gone => return Ok(self.without_tree(Vec::new(), false)),
            // The client's own top-level entry, standing until the tree
            // replaces it in place: the open Session alone, Working as far as
            // the client can say, with no time because only the Server knows
            // when Working began.
            SubagentTreeView::StandIn {
                title,
                title_pending,
                working,
            } => {
                return Ok(self.stand_in(title, title_pending, working, context));
            }
        };
        let mut rows = Vec::new();
        let mut current = None;
        let mut animates = false;
        let top_level = tree.top_level();
        // The open Session is one by its Origin and identity together.
        let open_top_level =
            tree.reference_to(None, top_level.session_id).as_ref() == Some(context.open);
        if open_top_level {
            current = Some(rows.len());
        }
        let (row, working) = top_level_row(tree, open_top_level, context);
        animates |= working;
        rows.push(row);
        if working && let Some(row) = rows.last_mut() {
            spinner::overlay_frame(&mut row.lines, &[0], context.spinner_frame / 3);
        }
        for entry in tree.depth_first() {
            if tree
                .reference_to(entry.node.origin.as_deref(), entry.node.session_id)
                .as_ref()
                == Some(context.open)
            {
                current = Some(rows.len());
            }
            let (row, working) = subagent_row(tree, &entry, entry.node, context);
            animates |= working;
            rows.push(row);
            if working && let Some(row) = rows.last_mut() {
                // The Spinner turns at the pace the Transcript row's does.
                spinner::overlay_frame(&mut row.lines, &[0], context.spinner_frame / 3);
            }
        }
        Ok(SectionView {
            header: SectionHeader {
                name: self.name(),
                count: Some(tree.entry_count()),
                // Nothing working goes unsaid rather than counted as none.
                working: Some(tree.working_count()).filter(|working| *working > 0),
            },
            rows,
            current,
            animates,
        })
    }
}

/// A Subagent's entry, and whether it works. It takes two lines: its Marker
/// and Title, then its name and time beneath, so the Title has the width to
/// say what the Subagent was asked and the name still says which kind of
/// agent it was.
fn subagent_row(
    tree: &SubagentTreeReading,
    entry: &TreeEntry<'_>,
    subagent: &SubagentTreeEntry,
    context: &SectionContext<'_>,
) -> (SectionRow, bool) {
    let theme = context.theme;
    let width = usize::from(context.width);
    let reference = tree.reference_to(subagent.origin.as_deref(), subagent.session_id);
    let open = reference.as_ref() == Some(context.open);
    let (marker, marker_style) = subagent_marker(subagent.status, theme);
    // One whose Remote does not answer names itself, dimmed, and says nothing
    // of its work: no Marker, outcome, time or Intervention.
    let working = !subagent.unanswered && subagent.status == ActivityStatus::Active;
    let time = work_time(
        working,
        subagent.worked_ms,
        subagent.working_since,
        subagent.monitoring_since.is_some(),
        context.now,
    );
    let title = if subagent.unanswered {
        unanswered_title_line(
            entry.guides(),
            &subagent.title,
            NOT_ANSWERING,
            open,
            width,
            context,
        )
    } else {
        title_line(
            TitleParts {
                guides: entry.guides(),
                marker: Some((marker.to_owned(), marker_style)),
                title: &subagent.title,
                subdued: false,
            },
            open,
            width,
            context,
        )
    };
    let row = SectionRow {
        lines: vec![
            title,
            detail_line(
                DetailParts {
                    guides: entry.continuation_guides(),
                    name: &subagent.name,
                    model: if subagent.unanswered {
                        Some(NOT_ANSWERING)
                    } else {
                        // Named as its own Server's catalog names it, where
                        // the client has heard that catalog.
                        subagent.model.as_ref().map(|model| {
                            reference
                                .as_ref()
                                .and_then(|reference| {
                                    context.catalog_names.model(&reference.origin, None, model)
                                })
                                .unwrap_or(model.as_str())
                        })
                    },
                    outcome: (!subagent.unanswered)
                        .then(|| outcome_word(subagent.status).map(|word| (word, marker_style)))
                        .flatten(),
                    right: (!subagent.unanswered)
                        .then(|| right_slot(subagent.waits(), time, theme))
                        .flatten(),
                },
                width,
                context,
            ),
        ],
        // One on a Remote is opened there, turning the Outlook toward it.
        invocation: reference
            .as_ref()
            .filter(|reference| *reference != context.open)
            .map(|reference| SemanticCommandId::SubagentOpen.on_session(reference.clone())),
        key: Some(SectionRowKey::Session(reference.unwrap_or_else(|| {
            SessionReference::new(tree.origin().clone(), subagent.session_id)
        }))),
    };
    (row, working)
}

/// The top-level Session's entry, and whether it works: its own Marker and
/// Title, and the Provider and Model its Agent Selection names, with the
/// time its own Turns took. The rule the entries beneath it hang from begins
/// beneath its Marker.
fn top_level_row(
    tree: &SubagentTreeReading,
    open: bool,
    context: &SectionContext<'_>,
) -> (SectionRow, bool) {
    let top_level = tree.top_level();
    let reference = tree.reference_to(None, top_level.session_id);
    let (lines, working) = session_lines(
        &SessionParts {
            title: if top_level.title_pending {
                shaman_client_model::header::INITIALISING_TITLE
            } else {
                &top_level.title
            },
            title_pending: top_level.title_pending,
            provider: top_level.provider.as_ref(),
            model: top_level.model.as_ref(),
            status: top_level.status,
            worked_ms: top_level.worked_ms,
            working_since: top_level.own_working_since,
            monitoring: top_level.monitoring_since.is_some(),
            waiting: top_level.waits(),
        },
        tree.top_level_continuation_guides(),
        reference.as_ref(),
        open,
        context,
    );
    let row = SectionRow {
        lines,
        invocation: open_invocation(
            SemanticCommandId::SubagentOpen,
            tree,
            top_level.session_id,
            context.open,
        ),
        key: Some(entry_key(tree, top_level.session_id)),
    };
    (row, working)
}

/// What the top-level Session's entry says of it.
struct SessionParts<'a> {
    title: &'a str,
    title_pending: bool,
    provider: Option<&'a ProviderId>,
    model: Option<&'a ModelId>,
    status: Option<ActivityStatus>,
    worked_ms: Option<u64>,
    /// When the work the Session itself does now began, while it does any.
    working_since: Option<SessionTimestamp>,
    monitoring: bool,
    /// What waits on the reader in the Session's own Transcript, where
    /// anything does.
    waiting: Option<Waiting>,
}

/// The lines of the top-level Session's entry, and whether it works: its
/// Marker and Title, and the Provider and Model of its Agent Selection, with
/// its outcome where the Marker would not tell, and the time a Subagent's
/// entry carries. `beneath` leads its second line.
fn session_lines(
    parts: &SessionParts<'_>,
    beneath: String,
    reference: Option<&SessionReference>,
    open: bool,
    context: &SectionContext<'_>,
) -> (Vec<Line<'static>>, bool) {
    let theme = context.theme;
    let width = usize::from(context.width);
    let marker = parts.status.map(|status| subagent_marker(status, theme));
    let working = parts.status == Some(ActivityStatus::Active);
    let time = work_time(
        working,
        parts.worked_ms,
        parts.working_since,
        parts.monitoring,
        context.now,
    );
    // Its Provider and Model are named as its own Server's catalog names
    // them, where the client has heard that catalog.
    let origin = reference.map(|reference| &reference.origin);
    let provider = parts.provider.map(|provider| ProviderPart {
        glyph: context
            .show_icons
            .then(|| {
                let kind = origin.and_then(|origin| context.catalog_names.kind(origin, provider));
                provider_icon(provider, kind)
            })
            .flatten(),
        name: origin
            .and_then(|origin| context.catalog_names.provider(origin, provider))
            .unwrap_or_else(|| name_without_catalog(provider))
            .to_owned(),
    });
    let model = parts.model.map(|model| {
        origin
            .and_then(|origin| context.catalog_names.model(origin, parts.provider, model))
            .unwrap_or(model.as_str())
    });
    let lines = vec![
        title_line(
            TitleParts {
                guides: String::new(),
                marker: marker.map(|(marker, style)| (marker.to_owned(), style)),
                title: parts.title,
                subdued: parts.title_pending,
            },
            open,
            width,
            context,
        ),
        selection_line(
            SelectionParts {
                guides: beneath,
                provider,
                model,
                outcome: parts.status.and_then(|status| {
                    Some((outcome_word(status)?, subagent_marker(status, theme).1))
                }),
                right: right_slot(parts.waiting, time, theme),
            },
            width,
            context,
        ),
    ];
    (lines, working)
}

/// The first line of the entry of a Subagent whose Remote does not answer:
/// the guides and then, dimmed and with no Marker — nothing of its work
/// being current — the Title last given it, or `silent`, saying why, where
/// it was given none.
fn unanswered_title_line(
    guides: String,
    title: &str,
    silent: &str,
    open: bool,
    width: usize,
    context: &SectionContext<'_>,
) -> Line<'static> {
    let theme = context.theme;
    let mut line = Pieces::beside(width, None);
    line.push_within(&guides, theme.text.subdued);
    let style = if open {
        theme.text.subdued.patch(theme.selection.open_title)
    } else {
        theme.text.subdued
    };
    let title = if title.trim().is_empty() {
        silent
    } else {
        title
    };
    let room = line.room_beside(&[]);
    line.push(truncate_to_width(title, room), style);
    Line::from(line.spans)
}

/// What an entry's time slot says of its work: counting up while it works,
/// from what its settled Turns worked and the moment the work it does now
/// began; **monitoring** for a settled entry whose Watches outlive it, since
/// they may wake it yet; and otherwise the time all its Turns took, or
/// nothing where Shaman never learned when its work ended.
fn work_time(
    working: bool,
    worked_ms: Option<u64>,
    working_since: Option<SessionTimestamp>,
    monitoring: bool,
    now: SessionTimestamp,
) -> Option<String> {
    if working {
        working_since.map(|since| {
            // Counted from as long before this work began as the earlier
            // work took.
            let earlier = worked_ms.unwrap_or(0);
            ticking(SessionTimestamp(since.0.saturating_sub(earlier)), now)
        })
    } else if monitoring {
        Some(MONITORING.to_owned())
    } else {
        worked_ms.map(humanized_duration)
    }
}

impl SubagentsSection {
    fn stand_in(
        &self,
        title: &str,
        title_pending: bool,
        working: bool,
        context: &SectionContext<'_>,
    ) -> SectionView {
        let mut line = title_line(
            TitleParts {
                guides: String::new(),
                marker: working.then(|| (spinner::MARKER.to_owned(), context.theme.accent.primary)),
                title: if title_pending {
                    shaman_client_model::header::INITIALISING_TITLE
                } else {
                    title
                },
                subdued: title_pending,
            },
            true,
            usize::from(context.width),
            context,
        );
        if working {
            spinner::overlay_frame(
                std::slice::from_mut(&mut line),
                &[0],
                context.spinner_frame / 3,
            );
        }
        SectionView {
            header: SectionHeader {
                name: self.name(),
                count: Some(0),
                working: None,
            },
            rows: vec![unpointable(line)],
            current: Some(0),
            animates: working,
        }
    }

    /// The Section with no tree to list: its header uncounted, and whatever
    /// stands in the tree's place.
    fn without_tree(&self, rows: Vec<SectionRow>, animates: bool) -> SectionView {
        SectionView {
            header: SectionHeader {
                name: self.name(),
                count: None,
                working: None,
            },
            rows,
            current: None,
            animates,
        }
    }
}

fn unpointable(line: Line<'static>) -> SectionRow {
    SectionRow {
        lines: vec![line],
        invocation: None,
        key: None,
    }
}

/// The key an entry is followed by: the Session it stands for.
fn entry_key(tree: &SubagentTreeReading, session_id: crate::protocol::SessionId) -> SectionRowKey {
    SectionRowKey::Session(SessionReference::new(tree.origin().clone(), session_id))
}

/// `text` broken at spaces into lines no wider than `width`, a word wider
/// than a line being cut.
fn wrapped(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let needed = if line.is_empty() {
            word.width()
        } else {
            line.width() + 1 + word.width()
        };
        if needed > width && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        while line.width() > width {
            let cut = truncate_to_width(&line, width);
            let kept = cut.trim_end_matches('…').to_owned();
            if kept.is_empty() {
                break;
            }
            line = line[kept.len()..].to_owned();
            lines.push(kept);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// What choosing an entry does: `opening` its Session, or nothing for the
/// Session already open. A Subagent's entry opens through the same route its
/// Transcript row and the Subagent Picker take.
fn open_invocation(
    opening: SemanticCommandId,
    tree: &SubagentTreeReading,
    session_id: crate::protocol::SessionId,
    open: &SessionReference,
) -> Option<SemanticInvocation> {
    let reference = SessionReference::new(tree.origin().clone(), session_id);
    (reference != *open).then(|| opening.on_session(reference))
}

struct TitleParts<'a> {
    guides: String,
    marker: Option<(String, Style)>,
    title: &'a str,
    subdued: bool,
}

struct DetailParts<'a> {
    guides: String,
    /// Which kind of agent the Subagent was.
    name: &'a str,
    /// The Model the Provider confirmed for the Subagent, where it has
    /// confirmed one.
    model: Option<&'a str>,
    /// How the Subagent's work ended where its Marker alone would not say —
    /// failed and stopped share a glyph — in the Marker's style.
    outcome: Option<(&'static str, Style)>,
    /// What the line's right-aligned slot says, in its style.
    right: Option<(String, Style)>,
}

struct SelectionParts<'a> {
    guides: String,
    /// The Provider of the Session's Agent Selection, where it has one.
    provider: Option<ProviderPart>,
    /// The Model the Session's Agent Selection names, where it names one.
    model: Option<&'a str>,
    /// How the Session's work ended where its Marker alone would not say,
    /// in the Marker's style.
    outcome: Option<(&'static str, Style)>,
    /// What the line's right-aligned slot says, in its style.
    right: Option<(String, Style)>,
}

/// A Provider as an entry names it.
struct ProviderPart {
    /// The glyph it is named beside, where Icons are drawn and it has one.
    glyph: Option<char>,
    /// Its name as the reader reads it.
    name: String,
}

/// How long live work has been running, read the way the Sidebar's Working
/// duration reads it, so both columns tick alike.
fn ticking(since: SessionTimestamp, now: SessionTimestamp) -> String {
    working_duration(since, now.0)
}

/// An entry's right slot, the space that holds it off the text before it
/// included: its time, unless its own Session waits on an Intervention,
/// which it then says in the time's place in the words for what waits.
fn right_slot(
    waiting: Option<Waiting>,
    time: Option<String>,
    theme: &Theme,
) -> Option<(String, Style)> {
    match waiting {
        Some(waiting) => Some((format!(" {}", waiting.words()), theme.feedback.warning)),
        None => time.map(|time| (format!(" {time}"), theme.text.subdued)),
    }
}

/// The word a settled Subagent's detail line adds to its Marker, where the
/// Marker's glyph alone would not tell its outcome apart.
const fn outcome_word(status: ActivityStatus) -> Option<&'static str> {
    match status {
        ActivityStatus::Active | ActivityStatus::Completed => None,
        ActivityStatus::Failed => Some("Failed"),
        ActivityStatus::Interrupted => Some("Stopped"),
        ActivityStatus::Unknown => None,
    }
}

/// An entry's first line: tree guides, the Marker, then the Title, which has
/// the rest of the line.
fn title_line(
    parts: TitleParts<'_>,
    open: bool,
    width: usize,
    context: &SectionContext<'_>,
) -> Line<'static> {
    let theme = context.theme;
    let mut line = Pieces::beside(width, None);
    line.push_within(&parts.guides, theme.text.subdued);
    if let Some((marker, style)) = parts.marker {
        line.push_within(&marker, style);
    }
    let title_style = if parts.subdued {
        theme.text.subdued
    } else if open {
        theme.text.primary.patch(theme.selection.open_title)
    } else {
        theme.text.primary
    };
    let room = line.room_beside(&[]);
    line.push(truncate_to_width(parts.title, room), title_style);
    Line::from(line.spans)
}

/// A Subagent entry's second line: the guides carried on beneath its first,
/// the name dimmed and its Model after it where the Provider confirmed one,
/// its outcome where its Marker does not say it, and the right slot
/// right-aligned. Where the name and Model do not fit together, the name is
/// left out; then the Model, or a name with no Model, gives way to the slot,
/// and after it the outcome and the guides — never the slot.
fn detail_line(
    parts: DetailParts<'_>,
    width: usize,
    context: &SectionContext<'_>,
) -> Line<'static> {
    let theme = context.theme;
    let mut line = Pieces::beside(width, parts.right.as_ref());
    line.push_within(&parts.guides, theme.text.subdued);
    let outcome = parts
        .outcome
        .map(|(word, style)| (format!(" · {word}"), style))
        .filter(|(word, _)| line.fits(word));
    let room = line.room_beside(&[&outcome]);
    // The Model tells apart Subagents the name alone would not, so where the
    // two do not fit together the name is left out and the Model keeps the
    // room, cut only where it alone is wider than the line.
    match parts.model {
        Some(model) if parts.name.width() + " · ".width() + model.width() <= room => {
            line.push(parts.name.to_owned(), theme.text.subdued);
            line.push(format!(" · {model}"), theme.text.subdued);
        }
        Some(model) => line.push(truncate_to_width(model, room), theme.text.subdued),
        None => line.push(truncate_to_width(parts.name, room), theme.text.subdued),
    }
    if let Some((word, style)) = outcome {
        line.push(word, style);
    }
    line.finish_with(parts.right, width, theme);
    Line::from(line.spans)
}

/// The second line of the top-level Session's entry: the guides
/// carried on beneath its first, the Provider of its Agent Selection beside
/// its glyph and the Model that Selection names, dimmed, its outcome where
/// its Marker does not say it, and the right slot right-aligned. Where the
/// line runs short the Provider's name gives way first, its glyph kept, then
/// the Model, cut short with an ellipsis, then the outcome, then the guides —
/// never the slot.
fn selection_line(
    parts: SelectionParts<'_>,
    width: usize,
    context: &SectionContext<'_>,
) -> Line<'static> {
    let theme = context.theme;
    let mut line = Pieces::beside(width, parts.right.as_ref());
    line.push_within(&parts.guides, theme.text.subdued);
    let named = parts.provider.is_some() || parts.model.is_some();
    let outcome = parts
        .outcome
        .map(|(word, style)| {
            let word = if named {
                format!(" · {word}")
            } else {
                word.to_owned()
            };
            (word, style)
        })
        .filter(|(word, _)| line.fits(word));
    let glyph = parts
        .provider
        .as_ref()
        .and_then(|provider| provider.glyph)
        .map(|glyph| format!("{glyph} "));
    // The glyph stands only where it fits beside the outcome, giving way
    // with the Model it leads.
    if let Some(glyph) = glyph.filter(|glyph| glyph.width() <= line.room_beside(&[&outcome])) {
        line.push(glyph, theme.text.subdued);
    }
    let room = line.room_beside(&[&outcome]);
    match (parts.provider.map(|provider| provider.name), parts.model) {
        (Some(provider), Some(model))
            if provider.width() + " · ".width() + model.width() <= room =>
        {
            line.push(format!("{provider} · {model}"), theme.text.subdued);
        }
        (_, Some(model)) => line.push(truncate_to_width(model, room), theme.text.subdued),
        (Some(provider), None) => {
            line.push(truncate_to_width(&provider, room), theme.text.subdued);
        }
        (None, None) => {}
    }
    if let Some((word, style)) = outcome {
        line.push(word, style);
    }
    line.finish_with(parts.right, width, theme);
    Line::from(line.spans)
}

/// A line being built from the left, counting the columns it has taken,
/// whose right-aligned slot has its columns set aside before anything else
/// is drawn: whatever precedes it gives way, and never the slot.
struct Pieces {
    spans: Vec<Span<'static>>,
    used: usize,
    /// The columns the line may take before its slot.
    budget: usize,
}

impl Pieces {
    /// A line `width` columns wide, setting aside the columns `right` takes
    /// where it has a slot.
    fn beside(width: usize, right: Option<&(String, Style)>) -> Self {
        Self {
            spans: Vec::new(),
            used: 0,
            budget: width.saturating_sub(right.map_or(0, |(text, _)| text.width())),
        }
    }

    fn push(&mut self, text: String, style: Style) {
        if text.is_empty() {
            return;
        }
        self.used += text.width();
        self.spans.push(Span::styled(text, style));
    }

    /// Pushes as much of `text` as the room before the slot holds, cut at a
    /// character with no ellipsis: what the tree's guides and an entry's
    /// Marker are cut to where nothing else is left to give way.
    fn push_within(&mut self, text: &str, style: Style) {
        let mut room = self.budget.saturating_sub(self.used);
        let kept = text
            .chars()
            .take_while(|character| {
                let columns = character.width().unwrap_or(0);
                let fits = columns <= room;
                if fits {
                    room -= columns;
                }
                fits
            })
            .collect::<String>();
        self.push(kept, style);
    }

    /// Whether `text` fits whole in the room left before the slot.
    fn fits(&self, text: &str) -> bool {
        self.used + text.width() <= self.budget
    }

    /// The columns left before the slot for the text that comes next, once
    /// the pieces still to follow it are set aside.
    fn room_beside(&self, following: &[&Option<(String, Style)>]) -> usize {
        following
            .iter()
            .filter_map(|piece| piece.as_ref())
            .fold(self.budget.saturating_sub(self.used), |room, (text, _)| {
                room.saturating_sub(text.width())
            })
    }

    /// Ends the line with `right` against its right edge, where there is one.
    fn finish_with(&mut self, right: Option<(String, Style)>, width: usize, theme: &Theme) {
        if let Some((text, style)) = right {
            let gap = width.saturating_sub(self.used).saturating_sub(text.width());
            self.push(" ".repeat(gap), theme.text.subdued);
            self.push(text, style);
        }
    }
}
