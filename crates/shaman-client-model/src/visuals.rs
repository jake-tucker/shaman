//! Published session visuals (`#1223`, `#1224`, `#1225`): on-demand still
//! preview fetch handles, session-scoped visual catalogs, CommonMark
//! `shaman-visual` reference segmentation, and settled-turn unplaced visual
//! preservation shared across desktop, TUI, and thin-client projections.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    ops::Range,
    sync::Arc,
};

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use shaman_protocol::{
    Activity, ActivityId, Message, MessageId, MessageRole, PublishVisualResult,
    SHAMAN_VISUAL_SCHEME, SessionSnapshot, TranscriptItem, TurnId, TurnStatus, VisualId,
};

/// CommonMark extensions shared with the desktop Markdown renderer and Server
/// picture scanner so every Client agrees on which links are complete.
const MARKDOWN_OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

/// Identifies one in-flight fetch of a published visual's still preview so an
/// answer from a superseded run or closed viewer is dropped cleanly.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VisualStillRequest(u64);

impl VisualStillRequest {
    pub const fn numbered(number: u64) -> Self {
        Self(number)
    }

    pub const fn number(self) -> u64 {
        self.0
    }
}

/// Fetched still preview bytes for a published visual.
#[derive(Clone, Eq, PartialEq)]
pub struct VisualStillBytes(pub Arc<[u8]>);

impl fmt::Debug for VisualStillBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "VisualStillBytes({} bytes)", self.0.len())
    }
}

/// Why a published visual's still preview could not be fetched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VisualStillFailure {
    /// The visual or its Session no longer exists on the owning Server.
    NotFound,
    /// The fetched visual still exceeded the published visual size bound.
    TooLarge,
    /// The Server refused the request (for example, lacking read capability or
    /// too old to serve visuals).
    Refused(String),
    /// The owning Server could not be reached or did not answer.
    Unanswered,
}

impl VisualStillFailure {
    /// Whether this failure was a transient connection or timeout failure that
    /// should be cleared automatically once the owning Server reconnects.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Unanswered)
    }

    /// Concise reader-facing explanation shown beside the visual's text
    /// alternative when the still cannot be displayed.
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound => "This visual is no longer available on its server.",
            Self::TooLarge => "This visual preview exceeds the 25 MiB visual size limit.",
            Self::Refused(message) if !message.is_empty() => message.as_str(),
            Self::Refused(_) => "Could not load visual preview.",
            Self::Unanswered => "Could not reach the server to load this visual preview.",
        }
    }
}

/// Identifies one in-flight fetch of a published visual's immutable HTML
/// document and captured assets so an answer from a superseded run or closed
/// session is dropped cleanly.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VisualDocumentRequest(u64);

impl VisualDocumentRequest {
    pub const fn numbered(number: u64) -> Self {
        Self(number)
    }

    pub const fn number(self) -> u64 {
        self.0
    }
}

/// One captured binary asset bound to a published visual, held in memory so an
/// isolated interactive host can serve it strictly without network or
/// filesystem access.
#[derive(Clone, Eq, PartialEq)]
pub struct VisualCapturedAsset {
    pub key: String,
    pub content_hash: String,
    pub mime_type: String,
    pub bytes: Arc<[u8]>,
}

impl fmt::Debug for VisualCapturedAsset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VisualCapturedAsset")
            .field("key", &self.key)
            .field("content_hash", &self.content_hash)
            .field("mime_type", &self.mime_type)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// Self-contained immutable HTML document and captured asset set fetched for
/// one published visual on demand from its owning Server.
#[derive(Clone, Eq, PartialEq)]
pub struct VisualDocumentBundle {
    pub html: Arc<[u8]>,
    pub assets: Arc<[VisualCapturedAsset]>,
}

impl fmt::Debug for VisualDocumentBundle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VisualDocumentBundle")
            .field("html_bytes", &self.html.len())
            .field("asset_count", &self.assets.len())
            .finish()
    }
}

/// Why a published visual's HTML document or captured assets could not be
/// fetched for interactive display or source inspection (shares the same fetch
/// failure taxonomy as [`VisualStillFailure`]).
pub type VisualDocumentFailure = VisualStillFailure;

/// Identifies one in-flight fetch of a published visual's standalone offline
/// HTML export (for Desktop Save as HTML and TUI `/export-visual`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VisualExportRequest(u64);

impl VisualExportRequest {
    pub const fn numbered(number: u64) -> Self {
        Self(number)
    }

    pub const fn number(self) -> u64 {
        self.0
    }
}

/// Fetched standalone offline HTML bytes for a published visual.
#[derive(Clone, Eq, PartialEq)]
pub struct VisualExportBytes(pub Arc<[u8]>);

impl fmt::Debug for VisualExportBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "VisualExportBytes({} bytes)", self.0.len())
    }
}

/// Why a published visual's standalone HTML export could not be fetched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VisualExportFailure {
    NotFound,
    TooLarge,
    Refused(String),
    Unanswered,
}

impl VisualExportFailure {
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Unanswered)
    }

    pub fn message(&self) -> &str {
        match self {
            Self::NotFound => "This visual is no longer available on its server.",
            Self::TooLarge => "This standalone HTML export exceeds the 64 MiB export size limit.",
            Self::Refused(message) if !message.is_empty() => message.as_str(),
            Self::Refused(_) => "Could not export visual as HTML.",
            Self::Unanswered => "Could not reach the server to export this visual.",
        }
    }
}

/// Whether `uri` uses the `shaman-visual:` URI scheme (regardless of case or
/// whether its visual ID suffix is valid). Clients must never hand any
/// `shaman-visual:` URI to the operating system's browser.
pub fn is_shaman_visual_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    let prefix_len = SHAMAN_VISUAL_SCHEME.len() + 1;
    trimmed.get(..prefix_len).is_some_and(|prefix| {
        prefix[..SHAMAN_VISUAL_SCHEME.len()].eq_ignore_ascii_case(SHAMAN_VISUAL_SCHEME)
            && prefix.as_bytes()[SHAMAN_VISUAL_SCHEME.len()] == b':'
    })
}

/// One published visual recorded by a completed `shaman/publish_visual` Tool
/// Call in a Session, kept in transcript publication order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublishedVisualEntry {
    pub activity_id: ActivityId,
    pub turn_id: TurnId,
    pub visual: PublishVisualResult,
}

/// Session-scoped catalog of visuals published within one Session.
///
/// Built from completed `shaman/publish_visual` Tool Calls in transcript
/// reading order regardless of `ToolCallVisibility` or Turn Fold state.
/// References targeting IDs absent from this catalog — including foreign
/// Session IDs, unknown IDs, or replayed forged references — never resolve and
/// never trigger still fetches.
#[derive(Clone, Debug, Default)]
pub struct SessionVisuals {
    entries: Vec<PublishedVisualEntry>,
    by_id: HashMap<VisualId, usize>,
}

impl SessionVisuals {
    /// Collects every published visual in `snapshot` in transcript reading
    /// order. Performs zero allocations when `snapshot` has no `publish_visual`
    /// activities.
    pub fn of(snapshot: &SessionSnapshot) -> Self {
        if !snapshot
            .activities
            .iter()
            .any(Activity::is_visual_publication)
        {
            return Self::default();
        }
        let activities: HashMap<ActivityId, &Activity> = snapshot
            .activities
            .iter()
            .map(|activity| (activity.id(), activity))
            .collect();
        let mut entries = Vec::new();
        let mut by_id = HashMap::new();
        for (_, item) in snapshot.transcript_in_reading_order() {
            let TranscriptItem::Activity { activity_id } = item else {
                continue;
            };
            let Some(&activity) = activities.get(activity_id) else {
                continue;
            };
            let Some(visual) = activity.published_visual() else {
                continue;
            };
            let Some(turn_id) = activity.turn_id() else {
                continue;
            };
            if by_id.contains_key(&visual.visual_id) {
                continue;
            }
            let index = entries.len();
            by_id.insert(visual.visual_id.clone(), index);
            entries.push(PublishedVisualEntry {
                activity_id: *activity_id,
                turn_id,
                visual,
            });
        }
        Self { entries, by_id }
    }

    pub fn from_results(results: impl IntoIterator<Item = PublishVisualResult>) -> Self {
        let mut entries = Vec::new();
        let mut by_id = HashMap::new();
        for visual in results {
            if by_id.contains_key(&visual.visual_id) {
                continue;
            }
            let index = entries.len();
            by_id.insert(visual.visual_id.clone(), index);
            entries.push(PublishedVisualEntry {
                activity_id: ActivityId::new(),
                turn_id: TurnId::new(),
                visual,
            });
        }
        Self { entries, by_id }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[PublishedVisualEntry] {
        &self.entries
    }

    pub fn get(&self, id: &VisualId) -> Option<&PublishedVisualEntry> {
        self.by_id.get(id).map(|&index| &self.entries[index])
    }

    pub fn get_by_uri(&self, uri: &str) -> Option<&PublishedVisualEntry> {
        let id = VisualId::parse_uri(uri)?;
        self.get(&id)
    }

    /// Resolves a selector-only argument (`None`/empty for latest, a 1-based
    /// numeric index, or a `VisualId`) against this Session's published
    /// visuals. Shared by desktop and TUI `/export-visual` (`/export`).
    pub fn select(
        &self,
        selector: Option<&str>,
    ) -> Result<&PublishedVisualEntry, VisualSelectionError> {
        if self.entries.is_empty() {
            return Err(VisualSelectionError::NoVisuals);
        }
        let Some(trimmed) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(self.entries.last().expect("non-empty entries"));
        };
        if is_numeric_selector(trimmed) {
            return self.select_numeric(trimmed);
        }
        if let Some(id) = VisualId::parse(trimmed) {
            return self
                .get(&id)
                .ok_or_else(|| VisualSelectionError::UnknownVisualId(trimmed.to_owned()));
        }
        if trimmed.starts_with("vis_") {
            return Err(VisualSelectionError::UnknownVisualId(trimmed.to_owned()));
        }
        Err(VisualSelectionError::InvalidSelector {
            selector: trimmed.to_owned(),
            available: self.entries.len(),
        })
    }

    /// Resolves a TUI `/export-visual` (`/export`) argument string of the form
    /// `[<index> | <visual_id>] [<destination>]` against this Session's
    /// published visuals.
    ///
    /// Numeric selectors (all ASCII digits, including `0` or out-of-range
    /// numbers like `3` when only 2 visuals exist) and `vis_...` tokens are
    /// always parsed as visual selectors and never fall through into file
    /// destinations.
    pub fn select_for_export<'a>(
        &self,
        raw_args: Option<&'a str>,
    ) -> Result<(&PublishedVisualEntry, Option<&'a str>), VisualSelectionError> {
        if self.entries.is_empty() {
            return Err(VisualSelectionError::NoVisuals);
        }
        let Some(trimmed) = raw_args.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok((self.entries.last().expect("non-empty entries"), None));
        };
        let (first, rest) = split_first_token(trimmed);
        let rest_opt = Some(rest.trim()).filter(|s| !s.is_empty());
        if is_numeric_selector(first) {
            let entry = self.select_numeric(first)?;
            return Ok((entry, rest_opt));
        }
        if let Some(id) = VisualId::parse(first) {
            let entry = self
                .get(&id)
                .ok_or_else(|| VisualSelectionError::UnknownVisualId(first.to_owned()))?;
            return Ok((entry, rest_opt));
        }
        if first.starts_with("vis_") {
            return Err(VisualSelectionError::UnknownVisualId(first.to_owned()));
        }
        Ok((
            self.entries.last().expect("non-empty entries"),
            Some(trimmed),
        ))
    }

    fn select_numeric(&self, token: &str) -> Result<&PublishedVisualEntry, VisualSelectionError> {
        let available = self.entries.len();
        let Some(index) = token
            .parse::<usize>()
            .ok()
            .filter(|&n| n >= 1 && n <= available)
        else {
            return Err(VisualSelectionError::IndexOutOfRange {
                requested: token.to_owned(),
                available,
            });
        };
        Ok(&self.entries[index - 1])
    }
}

/// Why a `/export-visual` visual selector could not resolve against a
/// Session's [`SessionVisuals`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VisualSelectionError {
    NoVisuals,
    IndexOutOfRange { requested: String, available: usize },
    UnknownVisualId(String),
    InvalidSelector { selector: String, available: usize },
}

impl VisualSelectionError {
    /// Reader-facing refusal message suitable for both desktop and TUI notices.
    pub fn message(&self) -> String {
        match self {
            Self::NoVisuals => "No published visuals in this session.".to_owned(),
            Self::IndexOutOfRange {
                requested,
                available,
            } => format!(
                "Visual index `{requested}` is out of range (1..={available} available). Use `/export-visual list` to see available visuals."
            ),
            Self::UnknownVisualId(id) => format!(
                "Visual `{id}` is not in this session. Use `/export-visual list` to see available visuals."
            ),
            Self::InvalidSelector {
                selector,
                available,
            } => format!(
                "No published visual matched `{selector}` ({available} available; pass 1..={available} or a visual ID)."
            ),
        }
    }
}

fn is_numeric_selector(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit())
}

fn split_first_token(text: &str) -> (&str, &str) {
    match text.find(char::is_whitespace) {
        Some(idx) => (&text[..idx], &text[idx..]),
        None => (text, ""),
    }
}

/// A complete labelled `shaman-visual` reference resolved against the owning
/// Session's [`SessionVisuals`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlacedVisual {
    pub visual: PublishVisualResult,
    /// Human-readable label from the Markdown link (falls back to
    /// `visual.title` if empty).
    pub label: String,
    /// Exact original Markdown link source (`[Label](shaman-visual://...)`).
    pub raw_markdown: String,
}

/// A complete labelled `shaman-visual` reference that could not be resolved
/// in the owning Session (unknown ID, foreign Session ID, or malformed
/// `shaman-visual:` destination).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnresolvedVisualReference {
    pub visual_id: Option<VisualId>,
    pub uri: String,
    pub label: String,
    pub raw_markdown: String,
}

/// One ordered segment of an Agent Message after resolving complete labelled
/// `shaman-visual` references.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MessageVisualSegment {
    /// Exact byte range in the original `message.content` covered by this
    /// segment so Markdown selection copying retains original
    /// `[Label](shaman-visual://...)` references intact.
    pub source_range: Range<usize>,
    pub kind: MessageVisualSegmentKind,
}

/// What one [`MessageVisualSegment`] presents.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MessageVisualSegmentKind {
    /// Ordinary Markdown text to render (with any inline unresolved
    /// `shaman-visual:` links rewritten to readable plain labels while
    /// `source_range` still covers the untouched raw Markdown).
    Markdown(String),
    /// A resolved published visual placed in reading order.
    Visual(PlacedVisual),
    /// A standalone unresolved `shaman-visual:` reference rendered as a
    /// readable label without ever fetching bytes.
    Unresolved(UnresolvedVisualReference),
}

/// Whether `markdown` may contain any `shaman-visual:` URI at all (fast
/// case-insensitive scan avoiding Markdown parsing on ordinary Messages).
pub fn may_mention_visual_uri(markdown: &str) -> bool {
    const NEEDLE: &[u8] = b"shaman-visual:";
    markdown
        .as_bytes()
        .windows(NEEDLE.len())
        .any(|window| window.eq_ignore_ascii_case(NEEDLE))
}

/// Segments an Agent Message's Markdown into ordered Markdown prose, resolved
/// inline visual placements, and standalone unresolved visual labels.
///
/// Rules:
/// - Only complete labelled CommonMark links (`[Label](shaman-visual://...)`
///   and reference links `[Label][ref]`) are recognized. Partial streaming
///   links, unlabelled autolinks (`<shaman-visual://...>`), empty-label links,
///   code blocks, inline code spans, and arbitrary raw HTML are never
///   interpreted as visuals.
/// - Links resolve strictly against `visuals` (the owning Session's completed
///   `publish_visual` records). Foreign or unknown IDs stay unresolved with
///   readable labels.
/// - Standalone paragraphs containing only `shaman-visual:` link(s) become
///   `Visual` or `Unresolved` segments directly between surrounding paragraphs.
/// - Inline `shaman-visual:` links inside prose, lists, blockquotes, headings,
///   or tables keep the surrounding text readable (rewriting unresolved inline
///   links to their label text) and place resolved visuals immediately after
///   their enclosing top-level block (deduplicated per block).
pub fn segment_agent_message_visuals(
    markdown: &str,
    visuals: &SessionVisuals,
) -> Vec<MessageVisualSegment> {
    if markdown.is_empty() {
        return Vec::new();
    }
    if !may_mention_visual_uri(markdown) {
        return vec![MessageVisualSegment {
            source_range: 0..markdown.len(),
            kind: MessageVisualSegmentKind::Markdown(markdown.to_owned()),
        }];
    }

    let parser = Parser::new_ext(markdown, MARKDOWN_OPTIONS);
    let mut events = parser.into_offset_iter();

    let mut segments: Vec<MessageVisualSegment> = Vec::new();
    let mut pending_md: Option<PendingMarkdown> = None;

    while let Some((first_event, first_span)) = events.next() {
        let block = read_top_level_block(first_event, first_span, visuals, &mut events);
        let has_visual_links = !block.visual_links.is_empty();

        if !has_visual_links {
            extend_pending_markdown(&mut pending_md, block.span, &block.non_visual_defs);
            continue;
        }

        if block.is_standalone_visual_paragraph() {
            flush_pending_markdown(&mut segments, &mut pending_md, markdown);
            for link in block.visual_links {
                let raw_markdown = markdown[link.span.clone()].to_owned();
                if let Some(visual) = link.resolved {
                    segments.push(MessageVisualSegment {
                        source_range: link.span,
                        kind: MessageVisualSegmentKind::Visual(PlacedVisual {
                            visual,
                            label: link.label,
                            raw_markdown,
                        }),
                    });
                } else {
                    segments.push(MessageVisualSegment {
                        source_range: link.span,
                        kind: MessageVisualSegmentKind::Unresolved(UnresolvedVisualReference {
                            visual_id: link.visual_id,
                            uri: link.uri,
                            label: link.label,
                            raw_markdown,
                        }),
                    });
                }
            }
            continue;
        }

        // Mixed block: prose/list/blockquote/heading/table containing one or
        // more labelled `shaman-visual:` links.
        let mut unresolved_edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut resolved_after: Vec<FoundVisualLink> = Vec::new();
        let mut seen_in_block: HashSet<VisualId> = HashSet::new();

        for link in block.visual_links {
            if let Some(visual) = &link.resolved {
                if seen_in_block.insert(visual.visual_id.clone()) {
                    resolved_after.push(link);
                }
            } else {
                unresolved_edits.push((link.span, link.label));
            }
        }

        extend_pending_markdown(&mut pending_md, block.span, &block.non_visual_defs);
        if let Some(pending) = pending_md.as_mut() {
            pending.edits.extend(unresolved_edits);
        }

        if !resolved_after.is_empty() {
            flush_pending_markdown(&mut segments, &mut pending_md, markdown);
            for link in resolved_after {
                let raw_markdown = markdown[link.span.clone()].to_owned();
                let visual = link.resolved.expect("resolved link");
                segments.push(MessageVisualSegment {
                    source_range: link.span,
                    kind: MessageVisualSegmentKind::Visual(PlacedVisual {
                        visual,
                        label: link.label,
                        raw_markdown,
                    }),
                });
            }
        }
    }

    flush_pending_markdown(&mut segments, &mut pending_md, markdown);
    segments
}

/// Returns whether `segments` actually splits or rewrites `markdown` (contains
/// any placed visual, unresolved visual, or rewritten inline unresolved label).
pub fn segments_have_visual_changes(markdown: &str, segments: &[MessageVisualSegment]) -> bool {
    match segments {
        [] => false,
        [
            MessageVisualSegment {
                kind: MessageVisualSegmentKind::Markdown(rendered),
                ..
            },
        ] => rendered != markdown,
        _ => true,
    }
}

/// Every resolved [`VisualId`] placed by a complete labelled `shaman-visual`
/// reference in `markdown` against `visuals`.
pub fn placed_visual_ids_in_message(markdown: &str, visuals: &SessionVisuals) -> HashSet<VisualId> {
    if visuals.is_empty() || !may_mention_visual_uri(markdown) {
        return HashSet::new();
    }
    segment_agent_message_visuals(markdown, visuals)
        .into_iter()
        .filter_map(|segment| match segment.kind {
            MessageVisualSegmentKind::Visual(placed) => Some(placed.visual.visual_id),
            MessageVisualSegmentKind::Markdown(_) | MessageVisualSegmentKind::Unresolved(_) => None,
        })
        .collect()
}

/// One visual published during a settled Turn that was not placed in that
/// Turn's visible final Agent Message, together with where it stands in
/// transcript reading order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnplacedTurnVisual {
    pub turn_id: TurnId,
    pub activity_id: ActivityId,
    /// Index of the `publish_visual` Activity inside `snapshot.activities`.
    pub activity_index: usize,
    /// Index in `snapshot.transcript` immediately after which this fallback
    /// visual stands (below the final answer on completion, or at the end of
    /// the Turn on failure/interruption or when there is no final answer).
    pub after_transcript_position: usize,
    pub visual: PublishVisualResult,
}

/// Computes every unplaced published visual across all settled Turns of
/// `snapshot`, assuming settled Turn Folds are closed (e.g., for clients whose
/// Turn work stays behind a Turn card).
///
/// Clients with expandable Turn Folds should call
/// [`unplaced_turn_visuals_for_folds`] so an interim placement already
/// disclosed by an open Turn Fold is not duplicated as a fallback row.
pub fn unplaced_turn_visuals(snapshot: &SessionSnapshot) -> Vec<UnplacedTurnVisual> {
    unplaced_turn_visuals_for_folds(snapshot, |_| true)
}

/// Computes every unplaced published visual across all settled Turns of
/// `snapshot`, in publication order within each Turn, respecting each Turn's
/// fold state.
///
/// Visibility rules (shared across desktop, TUI, and thin client):
/// - Active Turns produce no unplaced fallbacks while work is still streaming.
/// - When a settled Turn's fold is closed (`is_turn_folded(turn_id) == true`),
///   a publication is considered placed only if it is referenced by a complete
///   labelled `shaman-visual` link in that Turn's final non-superseded Agent
///   Message (the one standing outside the Turn Fold). A reference hidden in
///   folded intermediate work or a Superseded Message never suppresses the
///   fallback.
/// - When a settled Turn's fold is open (`is_turn_folded(turn_id) == false`),
///   placements inside disclosed Agent Messages of that Turn are already
///   visible inline and suppress the duplicate fallback row.
/// - Unplaced publications are anchored immediately after the final Agent
///   Message on `Completed` Turns, or at the Turn's last transcript entry on
///   `Failed` / `Interrupted` Turns (or when no final Agent Message exists),
///   even if Tool Calls are hidden or the Turn's work is folded.
pub fn unplaced_turn_visuals_for_folds(
    snapshot: &SessionSnapshot,
    is_turn_folded: impl Fn(TurnId) -> bool,
) -> Vec<UnplacedTurnVisual> {
    let session_visuals = SessionVisuals::of(snapshot);
    if session_visuals.is_empty() {
        return Vec::new();
    }

    let settled_turns: HashMap<TurnId, TurnStatus> = snapshot
        .turns
        .iter()
        .filter(|turn| {
            matches!(
                turn.status,
                TurnStatus::Completed | TurnStatus::Failed | TurnStatus::Interrupted
            )
        })
        .map(|turn| (turn.id, turn.status))
        .collect();
    if settled_turns.is_empty() {
        return Vec::new();
    }

    let messages: HashMap<MessageId, &Message> = snapshot
        .messages
        .iter()
        .map(|message| (message.id, message))
        .collect();
    let activities: HashMap<ActivityId, (usize, &Activity)> = snapshot
        .activities
        .iter()
        .enumerate()
        .map(|(index, activity)| (activity.id(), (index, activity)))
        .collect();

    struct TurnVisualState<'a> {
        last_position: usize,
        final_answer: Option<(usize, &'a Message)>,
        agent_messages: Vec<&'a Message>,
        publications: Vec<(ActivityId, usize, PublishVisualResult)>,
    }

    let mut per_turn: HashMap<TurnId, TurnVisualState<'_>> = HashMap::new();
    let mut turn_order: Vec<TurnId> = Vec::new();

    for (position, item) in snapshot.transcript_in_reading_order() {
        match item {
            TranscriptItem::Message { message_id } => {
                let Some(&message) = messages.get(message_id) else {
                    continue;
                };
                if !settled_turns.contains_key(&message.turn_id) {
                    continue;
                }
                let state = per_turn.entry(message.turn_id).or_insert_with(|| {
                    turn_order.push(message.turn_id);
                    TurnVisualState {
                        last_position: position,
                        final_answer: None,
                        agent_messages: Vec::new(),
                        publications: Vec::new(),
                    }
                });
                state.last_position = position;
                if message.role == MessageRole::Agent && !message.content.is_empty() {
                    state.agent_messages.push(message);
                }
                if message.may_answer_its_turn() {
                    state.final_answer = Some((position, message));
                }
            }
            TranscriptItem::Activity { activity_id } => {
                let Some(&(activity_index, activity)) = activities.get(activity_id) else {
                    continue;
                };
                let Some(turn_id) = activity.turn_id() else {
                    continue;
                };
                if !settled_turns.contains_key(&turn_id) {
                    continue;
                }
                let state = per_turn.entry(turn_id).or_insert_with(|| {
                    turn_order.push(turn_id);
                    TurnVisualState {
                        last_position: position,
                        final_answer: None,
                        agent_messages: Vec::new(),
                        publications: Vec::new(),
                    }
                });
                state.last_position = position;
                if let Some(visual) = activity.published_visual() {
                    state
                        .publications
                        .push((*activity_id, activity_index, visual));
                }
            }
            TranscriptItem::Unknown => {}
        }
    }

    let mut out = Vec::new();
    for turn_id in turn_order {
        let Some(state) = per_turn.remove(&turn_id) else {
            continue;
        };
        if state.publications.is_empty() {
            continue;
        }
        let placed = if is_turn_folded(turn_id) {
            state
                .final_answer
                .map(|(_, answer)| placed_visual_ids_in_message(&answer.content, &session_visuals))
                .unwrap_or_default()
        } else {
            let mut ids = HashSet::new();
            for message in &state.agent_messages {
                ids.extend(placed_visual_ids_in_message(
                    &message.content,
                    &session_visuals,
                ));
            }
            ids
        };
        let status = settled_turns[&turn_id];
        let after_transcript_position = match (status, state.final_answer) {
            (TurnStatus::Completed, Some((answer_pos, _))) => answer_pos,
            _ => state.last_position,
        };
        for (activity_id, activity_index, visual) in state.publications {
            if placed.contains(&visual.visual_id) {
                continue;
            }
            out.push(UnplacedTurnVisual {
                turn_id,
                activity_id,
                activity_index,
                after_transcript_position,
                visual,
            });
        }
    }
    out
}

#[derive(Debug)]
struct FoundVisualLink {
    span: Range<usize>,
    uri: String,
    visual_id: Option<VisualId>,
    label: String,
    resolved: Option<PublishVisualResult>,
}

#[derive(Clone, Debug)]
struct ReferencedDef {
    at: usize,
    label: String,
    line: String,
}

struct TopLevelBlock {
    span: Range<usize>,
    is_paragraph: bool,
    has_non_visual_content: bool,
    visual_links: Vec<FoundVisualLink>,
    non_visual_defs: Vec<ReferencedDef>,
}

impl TopLevelBlock {
    fn is_standalone_visual_paragraph(&self) -> bool {
        self.is_paragraph && !self.has_non_visual_content && !self.visual_links.is_empty()
    }
}

struct PendingMarkdown {
    span: Range<usize>,
    edits: Vec<(Range<usize>, String)>,
    defs: Vec<ReferencedDef>,
}

fn extend_pending_markdown(
    pending: &mut Option<PendingMarkdown>,
    span: Range<usize>,
    defs: &[ReferencedDef],
) {
    match pending {
        Some(existing) => {
            existing.span.end = existing.span.end.max(span.end);
            for def in defs {
                if existing.defs.iter().all(|kept| kept.at != def.at) {
                    existing.defs.push(def.clone());
                }
            }
        }
        None => {
            *pending = Some(PendingMarkdown {
                span,
                edits: Vec::new(),
                defs: defs.to_vec(),
            });
        }
    }
}

fn flush_pending_markdown(
    segments: &mut Vec<MessageVisualSegment>,
    pending: &mut Option<PendingMarkdown>,
    markdown: &str,
) {
    let Some(mut pending) = pending.take() else {
        return;
    };
    while pending.span.end > pending.span.start
        && matches!(markdown.as_bytes()[pending.span.end - 1], b'\n' | b'\r')
    {
        pending.span.end -= 1;
    }
    let slice = &markdown[pending.span.clone()];
    let rendered = if pending.edits.is_empty() {
        slice.to_owned()
    } else {
        pending.edits.sort_by_key(|(range, _)| range.start);
        let mut out = String::with_capacity(slice.len());
        let mut cursor = pending.span.start;
        for (range, replacement) in pending.edits {
            if range.start < cursor || range.end > pending.span.end {
                continue;
            }
            out.push_str(&markdown[cursor..range.start]);
            out.push_str(&replacement);
            cursor = range.end;
        }
        out.push_str(&markdown[cursor..pending.span.end]);
        out
    };

    let outside_defs: Vec<&ReferencedDef> = pending
        .defs
        .iter()
        .filter(|def| !pending.span.contains(&def.at))
        .collect();
    let final_md = if outside_defs.is_empty() {
        rendered
    } else {
        let alone = Parser::new_ext(&rendered, MARKDOWN_OPTIONS);
        let (before, after): (Vec<_>, Vec<_>) = outside_defs
            .into_iter()
            .partition(|def| alone.reference_definitions().get(&def.label).is_some());
        let join_defs = |list: Vec<&ReferencedDef>| {
            list.into_iter()
                .map(|def| def.line.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        [join_defs(before), rendered, join_defs(after)]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    if final_md.trim().is_empty() {
        return;
    }

    segments.push(MessageVisualSegment {
        source_range: pending.span,
        kind: MessageVisualSegmentKind::Markdown(final_md),
    });
}

fn read_top_level_block<'a>(
    first_event: Event<'a>,
    first_span: Range<usize>,
    visuals: &SessionVisuals,
    events: &mut pulldown_cmark::OffsetIter<'a>,
) -> TopLevelBlock {
    let is_paragraph = matches!(first_event, Event::Start(Tag::Paragraph));
    let mut span = first_span.clone();
    let mut has_non_visual_content = !is_paragraph;
    let mut visual_links = Vec::new();
    let mut non_visual_defs: Vec<ReferencedDef> = Vec::new();
    let mut depth = 0usize;

    struct ActiveVisualLink {
        depth: usize,
        span: Range<usize>,
        uri: String,
        label: String,
    }
    let mut active_visual: Option<ActiveVisualLink> = None;

    let mut next = Some((first_event, first_span));
    while let Some((event, ev_span)) = next {
        span.start = span.start.min(ev_span.start);
        span.end = span.end.max(ev_span.end);

        match event {
            Event::Start(tag) => {
                depth += 1;
                match tag {
                    Tag::Link {
                        link_type,
                        dest_url,
                        id,
                        ..
                    } => {
                        let is_labelled =
                            !matches!(link_type, LinkType::Autolink | LinkType::Email);
                        if active_visual.is_none() && is_labelled && is_shaman_visual_uri(&dest_url)
                        {
                            active_visual = Some(ActiveVisualLink {
                                depth,
                                span: ev_span,
                                uri: dest_url.into_string(),
                                label: String::new(),
                            });
                        } else {
                            if active_visual.is_none() {
                                has_non_visual_content = true;
                            }
                            if let Some(def) = events.reference_definitions().get(&id)
                                && non_visual_defs.iter().all(|d| d.at != def.span.start)
                            {
                                let line = format_reference_definition(
                                    &id,
                                    &def.dest,
                                    def.title.as_deref(),
                                );
                                let at = def.span.start;
                                non_visual_defs.push(ReferencedDef {
                                    at,
                                    label: id.into_string(),
                                    line,
                                });
                            }
                        }
                    }
                    Tag::Image { id, .. } => {
                        if active_visual.is_none() {
                            has_non_visual_content = true;
                        }
                        if let Some(def) = events.reference_definitions().get(&id)
                            && non_visual_defs.iter().all(|d| d.at != def.span.start)
                        {
                            let line =
                                format_reference_definition(&id, &def.dest, def.title.as_deref());
                            let at = def.span.start;
                            non_visual_defs.push(ReferencedDef {
                                at,
                                label: id.into_string(),
                                line,
                            });
                        }
                    }
                    Tag::Paragraph => {}
                    _ => {
                        if active_visual.is_none() {
                            has_non_visual_content = true;
                        }
                    }
                }
            }
            Event::End(tag_end) => {
                if tag_end == TagEnd::Link
                    && active_visual
                        .as_ref()
                        .is_some_and(|active| active.depth == depth)
                {
                    let active = active_visual.take().expect("active visual link");
                    let label = collapse_whitespace(&active.label);
                    if label.is_empty() {
                        // Unlabelled `[](shaman-visual://...)` is not a valid
                        // labelled visual reference.
                        has_non_visual_content = true;
                    } else {
                        let visual_id = VisualId::parse_uri(&active.uri);
                        let resolved = visual_id
                            .as_ref()
                            .and_then(|id| visuals.get(id))
                            .map(|entry| entry.visual.clone());
                        visual_links.push(FoundVisualLink {
                            span: active.span,
                            uri: active.uri,
                            visual_id,
                            label,
                            resolved,
                        });
                    }
                }
                depth = depth.saturating_sub(1);
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some(active) = active_visual.as_mut() {
                    active.label.push_str(&text);
                } else if !text.trim().is_empty() {
                    has_non_visual_content = true;
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(active) = active_visual.as_mut() {
                    active.label.push(' ');
                }
            }
            Event::Html(_)
            | Event::InlineHtml(_)
            | Event::Rule
            | Event::FootnoteReference(_)
            | Event::TaskListMarker(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_) => {
                if active_visual.is_none() {
                    has_non_visual_content = true;
                }
            }
        }

        if depth == 0 {
            break;
        }
        next = events.next();
    }

    TopLevelBlock {
        span,
        is_paragraph,
        has_non_visual_content,
        visual_links,
        non_visual_defs,
    }
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_reference_definition(label: &str, dest: &str, title: Option<&str>) -> String {
    match title {
        Some(title) if !title.is_empty() => format!("[{label}]: <{dest}> \"{title}\""),
        _ => format!("[{label}]: <{dest}>"),
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{
        ActivityStatus, BROKER_SERVER_NAME, MessageId, MessageRole, MessageStatus,
        PUBLISH_VISUAL_TOOL, SessionTimestamp, Turn, VisualMeasurements,
    };

    use super::*;

    fn sample_visual(id_str: &str, title: &str) -> PublishVisualResult {
        let visual_id = VisualId::parse(id_str).expect("valid visual id");
        PublishVisualResult {
            visual_id: visual_id.clone(),
            title: title.to_owned(),
            description: format!("Interactive chart illustrating {title} across runs."),
            markdown_reference: visual_id.markdown_reference(title),
            measurements: VisualMeasurements {
                viewport_width: 760,
                content_width: 760,
                content_height: 420,
                captured_height: 420,
                truncated: false,
                horizontal_overflow: false,
            },
            document_bytes: 2_048,
            still_bytes: 16_384,
            assets: Vec::new(),
        }
    }

    fn publish_json(visual: &PublishVisualResult) -> String {
        format!(
            concat!(
                "{{\"visual_id\":\"{}\",\"title\":\"{}\",\"description\":\"{}\",",
                "\"markdown_reference\":\"{}\",",
                "\"measurements\":{{\"viewport_width\":{},\"content_width\":{},",
                "\"content_height\":{},\"captured_height\":{}}},",
                "\"document_bytes\":{},\"still_bytes\":{}}}"
            ),
            visual.visual_id,
            visual.title,
            visual.description,
            visual.markdown_reference,
            visual.measurements.viewport_width,
            visual.measurements.content_width,
            visual.measurements.content_height,
            visual.measurements.captured_height,
            visual.document_bytes,
            visual.still_bytes,
        )
    }

    fn empty_snapshot() -> SessionSnapshot {
        crate::fixtures::snapshot()
    }

    fn push_turn(snapshot: &mut SessionSnapshot, status: TurnStatus) -> TurnId {
        let turn_id = TurnId::new();
        snapshot.turns.push(Turn {
            id: turn_id,
            prompt_id: None,
            compaction_requested: None,
            agent: None,
            status,
            started_at: Some(SessionTimestamp(1_000)),
            settled_at: (status != TurnStatus::Active).then_some(SessionTimestamp(2_000)),
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        });
        turn_id
    }

    fn push_publish(
        snapshot: &mut SessionSnapshot,
        turn_id: TurnId,
        status: ActivityStatus,
        visual: &PublishVisualResult,
    ) -> ActivityId {
        let activity_id = ActivityId::new();
        snapshot.activities.push(Activity::ToolCall {
            id: activity_id,
            turn_id,
            status,
            name: PUBLISH_VISUAL_TOOL.to_owned(),
            server: Some(BROKER_SERVER_NAME.to_owned()),
            input: format!("{{\"title\":\"{}\"}}", visual.title),
            input_truncated: false,
            output: publish_json(visual),
            output_truncated: false,
            omitted_parts: 0,
            read: None,
            pictures: Vec::new(),
            progress: None,
        });
        snapshot
            .transcript
            .push(TranscriptItem::Activity { activity_id });
        activity_id
    }

    fn push_agent_message(
        snapshot: &mut SessionSnapshot,
        turn_id: TurnId,
        status: MessageStatus,
        content: &str,
    ) -> MessageId {
        let message_id = MessageId::new();
        snapshot.messages.push(Message {
            id: message_id,
            turn_id,
            role: MessageRole::Agent,
            status,
            model: None,
            content: content.to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
        });
        snapshot
            .transcript
            .push(TranscriptItem::Message { message_id });
        message_id
    }

    fn push_error(snapshot: &mut SessionSnapshot, turn_id: TurnId, text: &str) -> ActivityId {
        let activity_id = ActivityId::new();
        snapshot.activities.push(Activity::Error {
            id: activity_id,
            turn_id,
            text: text.to_owned(),
        });
        snapshot
            .transcript
            .push(TranscriptItem::Activity { activity_id });
        activity_id
    }

    #[test]
    fn resolves_complete_labelled_reference_between_paragraphs_and_preserves_source_ranges() {
        let mut snapshot = empty_snapshot();
        let turn = push_turn(&mut snapshot, TurnStatus::Active);
        let vis = sample_visual("vis_11111111111111111111111111111111", "Build latency");
        push_publish(&mut snapshot, turn, ActivityStatus::Completed, &vis);
        let catalog = SessionVisuals::of(&snapshot);

        let md = "Before paragraph.\n\n[Build latency](shaman-visual://vis_11111111111111111111111111111111)\n\nAfter paragraph.";
        let segments = segment_agent_message_visuals(md, &catalog);
        assert_eq!(segments.len(), 3);
        assert_eq!(
            segments[0].kind,
            MessageVisualSegmentKind::Markdown("Before paragraph.".to_owned())
        );
        assert_eq!(
            segments[1].kind,
            MessageVisualSegmentKind::Visual(PlacedVisual {
                visual: vis,
                label: "Build latency".to_owned(),
                raw_markdown:
                    "[Build latency](shaman-visual://vis_11111111111111111111111111111111)"
                        .to_owned(),
            })
        );
        assert_eq!(
            segments[2].kind,
            MessageVisualSegmentKind::Markdown("After paragraph.".to_owned())
        );
        // Slicing original Markdown across all segments preserves the exact link.
        let full = &md[segments[0].source_range.start..segments[2].source_range.end];
        assert_eq!(full, md);
    }

    #[test]
    fn partial_streaming_links_stay_plain_markdown_until_complete() {
        let mut snapshot = empty_snapshot();
        let turn = push_turn(&mut snapshot, TurnStatus::Active);
        let vis = sample_visual("vis_11111111111111111111111111111111", "Build latency");
        push_publish(&mut snapshot, turn, ActivityStatus::Completed, &vis);
        let catalog = SessionVisuals::of(&snapshot);

        for partial in [
            "Intro.\n\n[Build latency](shaman-visual://",
            "Intro.\n\n[Build latency](shaman-visual://vis_11111111111111111111111111111111",
            "Intro.\n\n[Build lat",
        ] {
            let segments = segment_agent_message_visuals(partial, &catalog);
            assert_eq!(
                segments.len(),
                1,
                "partial link must stay a single Markdown segment: {partial:?}"
            );
            assert!(matches!(
                segments[0].kind,
                MessageVisualSegmentKind::Markdown(_)
            ));
            assert!(placed_visual_ids_in_message(partial, &catalog).is_empty());
        }
    }

    #[test]
    fn supports_multiple_visuals_reference_links_and_later_reuse() {
        let mut snapshot = empty_snapshot();
        let turn1 = push_turn(&mut snapshot, TurnStatus::Completed);
        let vis_a = sample_visual("vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "Chart A");
        let vis_b = sample_visual("vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "Chart B");
        push_publish(&mut snapshot, turn1, ActivityStatus::Completed, &vis_a);
        push_publish(&mut snapshot, turn1, ActivityStatus::Completed, &vis_b);

        let catalog = SessionVisuals::of(&snapshot);
        let md = "Compare:\n\n[Chart A](shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)\n[Chart B][b]\n\nAnd revisit [Chart A again](shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa) here.\n\n[b]: shaman-visual://vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let segments = segment_agent_message_visuals(md, &catalog);

        let placed: Vec<(&str, &str)> = segments
            .iter()
            .filter_map(|seg| match &seg.kind {
                MessageVisualSegmentKind::Visual(v) => {
                    Some((v.visual.visual_id.as_str(), v.label.as_str()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            placed,
            vec![
                ("vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "Chart A"),
                ("vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "Chart B"),
                ("vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "Chart A again"),
            ]
        );
    }

    #[test]
    fn foreign_and_unknown_references_keep_readable_labels_and_never_resolve() {
        let mut snapshot = empty_snapshot();
        let turn = push_turn(&mut snapshot, TurnStatus::Completed);
        let own = sample_visual("vis_11111111111111111111111111111111", "Own chart");
        push_publish(&mut snapshot, turn, ActivityStatus::Completed, &own);
        let catalog = SessionVisuals::of(&snapshot);

        // Standalone foreign reference -> Unresolved segment with readable label.
        let standalone = "Before.\n\n[Foreign chart](shaman-visual://vis_99999999999999999999999999999999)\n\nAfter.";
        let segments = segment_agent_message_visuals(standalone, &catalog);
        assert_eq!(segments.len(), 3);
        assert_eq!(
            segments[1].kind,
            MessageVisualSegmentKind::Unresolved(UnresolvedVisualReference {
                visual_id: VisualId::parse("vis_99999999999999999999999999999999"),
                uri: "shaman-visual://vis_99999999999999999999999999999999".to_owned(),
                label: "Foreign chart".to_owned(),
                raw_markdown:
                    "[Foreign chart](shaman-visual://vis_99999999999999999999999999999999)"
                        .to_owned(),
            })
        );
        assert!(placed_visual_ids_in_message(standalone, &catalog).is_empty());

        // Inline foreign reference -> rewritten to readable label in rendered Markdown,
        // while `source_range` still preserves the untouched original Markdown.
        let inline = "See [Foreign chart](shaman-visual://vis_99999999999999999999999999999999) for context.";
        let segments = segment_agent_message_visuals(inline, &catalog);
        assert_eq!(segments.len(), 1);
        assert_eq!(
            segments[0].kind,
            MessageVisualSegmentKind::Markdown("See Foreign chart for context.".to_owned())
        );
        assert_eq!(&inline[segments[0].source_range.clone()], inline);
    }

    #[test]
    fn never_interprets_raw_html_code_blocks_inline_code_or_unlabelled_links_as_visuals() {
        let mut snapshot = empty_snapshot();
        let turn = push_turn(&mut snapshot, TurnStatus::Completed);
        let vis = sample_visual("vis_11111111111111111111111111111111", "Chart");
        push_publish(&mut snapshot, turn, ActivityStatus::Completed, &vis);
        let catalog = SessionVisuals::of(&snapshot);

        let md = concat!(
            "<div class=\"chart\"><script>alert(1)</script></div>\n\n",
            "<a href=\"shaman-visual://vis_11111111111111111111111111111111\">Raw HTML link</a>\n\n",
            "<shaman-visual://vis_11111111111111111111111111111111>\n\n",
            "[](shaman-visual://vis_11111111111111111111111111111111)\n\n",
            "Inline code `[Chart](shaman-visual://vis_11111111111111111111111111111111)`.\n\n",
            "```markdown\n[Chart](shaman-visual://vis_11111111111111111111111111111111)\n```"
        );
        let segments = segment_agent_message_visuals(md, &catalog);
        assert!(
            segments
                .iter()
                .all(|seg| matches!(seg.kind, MessageVisualSegmentKind::Markdown(_))),
            "none of raw HTML, autolinks, empty links, or code spans may resolve: {segments:?}"
        );
        assert!(placed_visual_ids_in_message(md, &catalog).is_empty());
    }

    #[test]
    fn unplaced_turn_visuals_preserves_order_and_respects_settlement_folding_and_superseded_work() {
        let mut snapshot = empty_snapshot();
        let vis_1 = sample_visual("vis_11111111111111111111111111111111", "First chart");
        let vis_2 = sample_visual("vis_22222222222222222222222222222222", "Second chart");
        let vis_3 = sample_visual("vis_33333333333333333333333333333333", "Failed turn chart");

        // Turn 1: Active -> no fallback yet.
        let t1 = push_turn(&mut snapshot, TurnStatus::Active);
        push_publish(&mut snapshot, t1, ActivityStatus::Completed, &vis_1);
        assert!(unplaced_turn_visuals(&snapshot).is_empty());

        // Turn 1 settles Completed: intermediate message referenced vis_1,
        // final answer referenced only vis_2 -> vis_1 must NOT disappear when
        // intermediate work folds, and vis_2 must NOT be duplicated.
        push_publish(&mut snapshot, t1, ActivityStatus::Completed, &vis_2);
        push_agent_message(
            &mut snapshot,
            t1,
            MessageStatus::Completed,
            &format!("Draft: {}", vis_1.markdown_reference),
        );
        push_agent_message(
            &mut snapshot,
            t1,
            MessageStatus::Completed,
            &format!("Final answer with {}", vis_2.markdown_reference),
        );
        snapshot.turns[0].status = TurnStatus::Completed;
        let answer_pos = snapshot.transcript.len() - 1;

        let unplaced = unplaced_turn_visuals(&snapshot);
        assert_eq!(unplaced.len(), 1);
        assert_eq!(unplaced[0].turn_id, t1);
        assert_eq!(unplaced[0].visual.visual_id, vis_1.visual_id);
        assert_eq!(unplaced[0].after_transcript_position, answer_pos);

        // Turn 2: Failed turn with superseded message referencing vis_3 and a
        // trailing Error -> vis_3 must appear at the turn end after Error.
        let t2 = push_turn(&mut snapshot, TurnStatus::Failed);
        push_publish(&mut snapshot, t2, ActivityStatus::Completed, &vis_3);
        push_agent_message(
            &mut snapshot,
            t2,
            MessageStatus::Superseded,
            &format!("Passed over: {}", vis_3.markdown_reference),
        );
        push_error(&mut snapshot, t2, "Provider disconnected");
        let error_pos = snapshot.transcript.len() - 1;

        let unplaced = unplaced_turn_visuals(&snapshot);
        assert_eq!(unplaced.len(), 2);
        assert_eq!(unplaced[1].turn_id, t2);
        assert_eq!(unplaced[1].visual.visual_id, vis_3.visual_id);
        assert_eq!(unplaced[1].after_transcript_position, error_pos);

        // When Turn 1's fold is open, its interim placement of vis_1 is already
        // disclosed, so vis_1 is not duplicated as an unplaced fallback.
        let with_t1_open = unplaced_turn_visuals_for_folds(&snapshot, |id| id != t1);
        assert_eq!(with_t1_open.len(), 1);
        assert_eq!(with_t1_open[0].turn_id, t2);
        assert_eq!(with_t1_open[0].visual.visual_id, vis_3.visual_id);

        // A later Turn's message may reuse a visual published in an earlier Turn.
        let t3 = push_turn(&mut snapshot, TurnStatus::Completed);
        let reuse_md = format!(
            "Comparing against earlier run:\n\n{}",
            vis_2.markdown_reference
        );
        push_agent_message(&mut snapshot, t3, MessageStatus::Completed, &reuse_md);
        let catalog = SessionVisuals::of(&snapshot);
        let reuse_segments = segment_agent_message_visuals(&reuse_md, &catalog);
        assert_eq!(reuse_segments.len(), 2);
        assert!(matches!(
            &reuse_segments[1].kind,
            MessageVisualSegmentKind::Visual(placed) if placed.visual.visual_id == vis_2.visual_id
        ));
    }

    #[test]
    fn failed_or_active_publish_visual_tool_calls_never_enter_session_catalog() {
        let mut snapshot = empty_snapshot();
        let turn = push_turn(&mut snapshot, TurnStatus::Completed);
        let vis = sample_visual("vis_11111111111111111111111111111111", "Uncommitted");
        push_publish(&mut snapshot, turn, ActivityStatus::Failed, &vis);
        push_publish(&mut snapshot, turn, ActivityStatus::Active, &vis);
        push_publish(&mut snapshot, turn, ActivityStatus::Interrupted, &vis);

        assert!(SessionVisuals::of(&snapshot).is_empty());
        assert!(unplaced_turn_visuals(&snapshot).is_empty());
    }

    #[test]
    fn session_visuals_selection_rejects_out_of_range_indices_without_path_fallthrough() {
        let mut snapshot = empty_snapshot();
        let turn = push_turn(&mut snapshot, TurnStatus::Completed);
        let vis_1 = sample_visual("vis_11111111111111111111111111111111", "First");
        let vis_2 = sample_visual("vis_22222222222222222222222222222222", "Second");

        assert_eq!(
            SessionVisuals::of(&snapshot).select(None),
            Err(VisualSelectionError::NoVisuals)
        );
        assert_eq!(
            SessionVisuals::of(&snapshot).select_for_export(None),
            Err(VisualSelectionError::NoVisuals)
        );

        push_publish(&mut snapshot, turn, ActivityStatus::Completed, &vis_1);
        push_publish(&mut snapshot, turn, ActivityStatus::Completed, &vis_2);
        let catalog = SessionVisuals::of(&snapshot);

        // Default selects latest visual.
        assert_eq!(
            catalog.select(None).unwrap().visual.visual_id,
            vis_2.visual_id
        );
        assert_eq!(
            catalog.select_for_export(None).unwrap(),
            (&catalog.entries()[1], None)
        );
        // Valid 1-based index and ID resolve consistently for both desktop and TUI.
        assert_eq!(
            catalog.select(Some("1")).unwrap().visual.visual_id,
            vis_1.visual_id
        );
        assert_eq!(
            catalog
                .select(Some(vis_1.visual_id.as_str()))
                .unwrap()
                .visual
                .visual_id,
            vis_1.visual_id
        );
        assert_eq!(
            catalog.select_for_export(Some("1 out.html")).unwrap(),
            (&catalog.entries()[0], Some("out.html"))
        );
        assert_eq!(
            catalog
                .select_for_export(Some(&format!("{} exports/", vis_2.visual_id)))
                .unwrap(),
            (&catalog.entries()[1], Some("exports/"))
        );
        // Out-of-range numeric index NEVER falls through as a destination path.
        assert_eq!(
            catalog.select_for_export(Some("3")),
            Err(VisualSelectionError::IndexOutOfRange {
                requested: "3".to_owned(),
                available: 2,
            })
        );
        assert_eq!(
            catalog.select_for_export(Some("0 out.html")),
            Err(VisualSelectionError::IndexOutOfRange {
                requested: "0".to_owned(),
                available: 2,
            })
        );
        assert_eq!(
            catalog.select(Some("3")),
            Err(VisualSelectionError::IndexOutOfRange {
                requested: "3".to_owned(),
                available: 2,
            })
        );
        // Unknown vis_ ID is refused cleanly without path fallthrough.
        assert_eq!(
            catalog.select_for_export(Some("vis_99999999999999999999999999999999")),
            Err(VisualSelectionError::UnknownVisualId(
                "vis_99999999999999999999999999999999".to_owned()
            ))
        );
        // Non-selector path targets the latest visual for TUI export, while desktop selector-only rejects it.
        assert_eq!(
            catalog.select_for_export(Some("report.html")).unwrap(),
            (&catalog.entries()[1], Some("report.html"))
        );
        assert_eq!(
            catalog.select(Some("report.html")),
            Err(VisualSelectionError::InvalidSelector {
                selector: "report.html".to_owned(),
                available: 2,
            })
        );
    }
}
