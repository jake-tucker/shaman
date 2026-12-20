//! Shared picture presentation rules, in-memory byte LRU cache, deduplication,
//! accessible naming, and Transcript gallery ordering (spec E9).
//!
//! Nothing here reads disk, fetches URLs, or depends on any UI toolkit: a
//! Client feeds fetched bytes into [`PictureByteCache`] and reads which tiles
//! and gallery entries a Session's Transcript presents.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use shaman_protocol::{
    Activity, ActivityId, AttachmentDescriptor, AttachmentId, AttachmentKind, Message, MessageId,
    MessagePicture, MessageRole, PictureNaming, PictureNotKept, PictureOutcome, SessionSnapshot,
    TranscriptItem,
};

/// Largest picture side (in pixels) that Rune accepts before refusing an image
/// from its header. Pictures exceeding this on either side are never fetched.
pub const MAX_PICTURE_SIDE: u32 = 8_192;

/// Default in-memory byte cache budget for fetched pictures and attachments:
/// 64 MiB, kept in memory alone with the least recently shown dropped first.
pub const DEFAULT_PICTURE_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Why a kept picture's dimensions exceed [`MAX_PICTURE_SIDE`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PictureOversize {
    /// Height exceeds [`MAX_PICTURE_SIDE`] (and is at least as large as width
    /// when both exceed the limit).
    TooTall,
    /// Width exceeds [`MAX_PICTURE_SIDE`].
    TooWide,
}

impl PictureOversize {
    /// The plain words a frame shows when a picture exceeds [`MAX_PICTURE_SIDE`].
    pub const fn words(self) -> &'static str {
        match self {
            Self::TooTall => "Too tall to show",
            Self::TooWide => "Too wide to show",
        }
    }
}

/// Checks whether a picture of `width × height` pixels exceeds
/// [`MAX_PICTURE_SIDE`] on either side.
pub const fn oversize(width: u32, height: u32) -> Option<PictureOversize> {
    if height > MAX_PICTURE_SIDE && (width <= MAX_PICTURE_SIDE || height >= width) {
        Some(PictureOversize::TooTall)
    } else if width > MAX_PICTURE_SIDE {
        Some(PictureOversize::TooWide)
    } else {
        None
    }
}

/// Returns `[width, height]` if `descriptor` is a known image within
/// [`MAX_PICTURE_SIDE`] on both sides and with non-zero dimensions, i.e. a
/// picture the desktop app can fetch and draw.
pub const fn readable_dimensions(descriptor: &AttachmentDescriptor) -> Option<[u32; 2]> {
    match descriptor.kind {
        AttachmentKind::Image { width, height }
            if width > 0
                && height > 0
                && width <= MAX_PICTURE_SIDE
                && height <= MAX_PICTURE_SIDE =>
        {
            Some([width, height])
        }
        AttachmentKind::Image { .. } | AttachmentKind::Unknown => None,
    }
}

/// Returns why `descriptor` cannot be fetched due to its pixel dimensions, if
/// it is an image exceeding [`MAX_PICTURE_SIDE`].
pub const fn descriptor_oversize(descriptor: &AttachmentDescriptor) -> Option<PictureOversize> {
    match descriptor.kind {
        AttachmentKind::Image { width, height } => oversize(width, height),
        AttachmentKind::Unknown => None,
    }
}

/// The exact words spec E9 gives for a Message image that was not kept.
pub const fn not_kept_words(reason: Option<PictureNotKept>) -> &'static str {
    match reason {
        Some(PictureNotKept::NoFile) => "Picture not found",
        Some(PictureNotKept::NotAnImage) => "Not a PNG, JPEG, GIF or WebP picture",
        Some(PictureNotKept::TooLarge) => "Too large to show",
        Some(PictureNotKept::Unreadable) => "Could not be read",
        Some(PictureNotKept::TooMany) => "Too many pictures in one message",
        Some(PictureNotKept::Unknown) | None => "Could not be shown",
    }
}

/// Formats one grouped line for `count` Tool Call pictures not kept for
/// `reason` (spec E9, e.g. `"3 pictures not shown: too many for one tool call"`).
pub fn tool_call_not_kept_line(reason: Option<PictureNotKept>, count: usize) -> String {
    let reason_words = match reason {
        Some(PictureNotKept::NoFile) => "file not found",
        Some(PictureNotKept::NotAnImage) => "not a PNG, JPEG, GIF or WebP picture",
        Some(PictureNotKept::TooLarge) => "too large to show",
        Some(PictureNotKept::Unreadable) => "could not be read",
        Some(PictureNotKept::TooMany) => "too many for one tool call",
        Some(PictureNotKept::Unknown) | None => "could not be shown",
    };
    match count {
        1 => format!("1 picture not shown: {reason_words}"),
        n => format!("{n} pictures not shown: {reason_words}"),
    }
}

/// Groups every not-kept entry in a Tool Call's `pictures` by reason in
/// first-seen order, returning one reader-facing line per distinct reason.
pub fn tool_call_not_kept_lines(pictures: &[PictureOutcome]) -> Vec<String> {
    let mut groups: Vec<(PictureNotKept, usize)> = Vec::new();
    for outcome in pictures {
        if outcome.kept_picture().is_some() {
            continue;
        }
        let reason = outcome.reason_not_kept().unwrap_or(PictureNotKept::Unknown);
        if let Some((_, count)) = groups.iter_mut().find(|(existing, _)| *existing == reason) {
            *count += 1;
        } else {
            groups.push((reason, 1));
        }
    }
    groups
        .into_iter()
        .map(|(reason, count)| tool_call_not_kept_line(Some(reason), count))
        .collect()
}

/// Counts non-text parts of a Tool Call's result that have no entry in
/// `pictures` (spec E9 / ADR-0088).
///
/// A Tool Call from before Tool Call pictures, or from an older Remote, carries
/// an empty `pictures` list and reads by `omitted_parts` unchanged.
pub fn unentered_omitted_parts(omitted_parts: u32, pictures: &[PictureOutcome]) -> u32 {
    let entered = u32::try_from(pictures.len()).unwrap_or(u32::MAX);
    omitted_parts.saturating_sub(entered)
}

/// What an opened Tool Call says of the non-text parts in its result that were
/// not shown and have no Picture entry of their own.
pub fn omitted_parts_note(count: u32) -> String {
    match count {
        1 => "1 non-text part not shown".to_owned(),
        count => format!("{count} non-text parts not shown"),
    }
}

/// Extracts the file name from a picture's path or `file:` URL for accessible
/// names and the viewer pill.
pub fn file_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "Picture".to_owned();
    }
    let without_query = if trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("file:") {
        trimmed.split(['?', '#']).next().unwrap_or(trimmed)
    } else {
        trimmed
    };
    let without_trailing = without_query.trim_end_matches(['/', '\\']);
    let segment = without_trailing
        .rsplit(['/', '\\'])
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or(trimmed);
    let decoded = percent_decode_utf8(segment);
    if decoded.is_empty() {
        trimmed.to_owned()
    } else {
        decoded
    }
}

/// A Picture's accessible name: its alt text when non-empty, else its file
/// name.
pub fn accessible_name(alt: Option<&str>, name: &str) -> String {
    if let Some(alt) = alt.map(str::trim).filter(|alt| !alt.is_empty()) {
        return alt.to_owned();
    }
    file_name(name)
}

/// The reader-facing name of a Prompt Attachment from its binding label (for
/// example `"[Image 1]"` -> `"Image 1"`).
pub fn attachment_name(label: &str) -> String {
    let trimmed = label.trim();
    let stripped = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(trimmed)
        .trim();
    if stripped.is_empty() {
        "Attachment".to_owned()
    } else {
        stripped.to_owned()
    }
}

/// The accessible and viewer name for a picture returned by a Tool Call.
pub fn tool_call_picture_name(tool_name: &str) -> String {
    let trimmed = tool_name.trim();
    if trimmed.is_empty() {
        "Picture from tool".to_owned()
    } else {
        format!("Picture from {trimmed}")
    }
}

/// Formats the viewer pill naming the current picture and its 1-based place
/// among the Session's readable pictures.
pub fn viewer_pill(name: &str, index: usize, total: usize) -> String {
    format!("{name} · {} of {total}", index + 1)
}

/// One deduplicated Picture tile standing under an Agent Message (named by a
/// link, code span, or unknown future naming).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MessageTile<'a> {
    pub name: &'a str,
    pub descriptor: &'a AttachmentDescriptor,
}

/// Computes the tiles drawn under an Agent Message, in the order named:
///
/// - Only kept entries named by a link, code span, or unknown future naming
///   become tiles (not-kept links/code spans draw nothing, and images stand
///   inline).
/// - Any Picture already drawn inline as an image in the same Message gets no
///   tile, even when also named by a link or code span under another path.
/// - One Picture (`AttachmentId`) gets at most one tile however many names
///   found it.
pub fn message_tiles<'a>(
    pictures: &'a [MessagePicture],
    drawn_image_names: &HashSet<&str>,
) -> Vec<MessageTile<'a>> {
    let drawn_image_ids: HashSet<&AttachmentId> = pictures
        .iter()
        .filter(|entry| {
            entry.named_as() == PictureNaming::Image && drawn_image_names.contains(entry.name())
        })
        .filter_map(|entry| entry.kept().map(|descriptor| &descriptor.id))
        .collect();
    let mut seen_tiles: HashSet<&AttachmentId> = HashSet::new();
    let mut tiles = Vec::new();
    for entry in pictures {
        if entry.named_as() == PictureNaming::Image {
            continue;
        }
        let Some(descriptor) = entry.kept() else {
            continue;
        };
        if drawn_image_ids.contains(&descriptor.id) || !seen_tiles.insert(&descriptor.id) {
            continue;
        }
        tiles.push(MessageTile {
            name: entry.name(),
            descriptor,
        });
    }
    tiles
}

/// Where one readable picture in the open Session's Transcript came from, so
/// opening the viewer from any thumbnail, inline image, tile, or Tool Call
/// picture lands on that exact occurrence and steps in Transcript order.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum PictureSource {
    PromptAttachment {
        message_id: MessageId,
        index: usize,
    },
    MessageImage {
        message_id: MessageId,
        occurrence: usize,
    },
    MessageTile {
        message_id: MessageId,
        attachment_id: AttachmentId,
    },
    ToolCall {
        activity_id: ActivityId,
        index: usize,
    },
}

/// One readable picture in the open Session's viewer gallery, in Transcript
/// order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GalleryPicture {
    pub source: PictureSource,
    pub attachment_id: AttachmentId,
    pub dimensions: [u32; 2],
    pub name: String,
}

/// Collects every readable picture of `snapshot` in Transcript order:
/// Prompt Attachments, Agent Message inline images, Agent Message tiles, and
/// Tool Call pictures.
///
/// `inline_images` returns the `(src, alt)` pairs of images drawn inline in an
/// Agent Message, in document order, as the Client's Markdown renderer lifts
/// them.
pub fn session_gallery(
    snapshot: &SessionSnapshot,
    inline_images: impl Fn(&Message) -> Vec<(String, String)>,
) -> Vec<GalleryPicture> {
    let messages_by_id: HashMap<MessageId, &Message> = snapshot
        .messages
        .iter()
        .map(|message| (message.id, message))
        .collect();
    let activities_by_id: HashMap<ActivityId, &Activity> = snapshot
        .activities
        .iter()
        .map(|activity| (activity.id(), activity))
        .collect();

    let mut gallery = Vec::new();
    for item in &snapshot.transcript {
        match item {
            TranscriptItem::Message { message_id } => {
                let Some(message) = messages_by_id.get(message_id).copied() else {
                    continue;
                };
                match message.role {
                    MessageRole::User => {
                        for (index, binding) in message.attachments.iter().enumerate() {
                            let Some(descriptor) = snapshot.attachment(&binding.attachment_id)
                            else {
                                continue;
                            };
                            let Some(dimensions) = readable_dimensions(descriptor) else {
                                continue;
                            };
                            gallery.push(GalleryPicture {
                                source: PictureSource::PromptAttachment {
                                    message_id: message.id,
                                    index,
                                },
                                attachment_id: descriptor.id.clone(),
                                dimensions,
                                name: attachment_name(&binding.label),
                            });
                        }
                    }
                    MessageRole::Agent => {
                        if message.pictures.is_empty() {
                            continue;
                        }
                        let drawn = inline_images(message);
                        let drawn_names: HashSet<&str> =
                            drawn.iter().map(|(src, _)| src.as_str()).collect();
                        for (occurrence, (src, alt)) in drawn.iter().enumerate() {
                            let Some(entry) = message.pictures.iter().find(|entry| {
                                entry.named_as() == PictureNaming::Image
                                    && entry.name() == src.as_str()
                            }) else {
                                continue;
                            };
                            let Some(descriptor) = entry.kept() else {
                                continue;
                            };
                            let Some(dimensions) = readable_dimensions(descriptor) else {
                                continue;
                            };
                            gallery.push(GalleryPicture {
                                source: PictureSource::MessageImage {
                                    message_id: message.id,
                                    occurrence,
                                },
                                attachment_id: descriptor.id.clone(),
                                dimensions,
                                name: accessible_name(Some(alt), entry.name()),
                            });
                        }
                        for tile in message_tiles(&message.pictures, &drawn_names) {
                            let Some(dimensions) = readable_dimensions(tile.descriptor) else {
                                continue;
                            };
                            gallery.push(GalleryPicture {
                                source: PictureSource::MessageTile {
                                    message_id: message.id,
                                    attachment_id: tile.descriptor.id.clone(),
                                },
                                attachment_id: tile.descriptor.id.clone(),
                                dimensions,
                                name: accessible_name(None, tile.name),
                            });
                        }
                    }
                    MessageRole::Delegation(_) | MessageRole::Unknown => {}
                }
            }
            TranscriptItem::Activity { activity_id } => {
                let Some(Activity::ToolCall {
                    id, name, pictures, ..
                }) = activities_by_id.get(activity_id).copied()
                else {
                    continue;
                };
                for (index, outcome) in pictures.iter().enumerate() {
                    let Some(descriptor) = outcome.kept_picture() else {
                        continue;
                    };
                    let Some(dimensions) = readable_dimensions(descriptor) else {
                        continue;
                    };
                    gallery.push(GalleryPicture {
                        source: PictureSource::ToolCall {
                            activity_id: *id,
                            index,
                        },
                        attachment_id: descriptor.id.clone(),
                        dimensions,
                        name: tool_call_picture_name(name),
                    });
                }
            }
            TranscriptItem::Unknown => {}
        }
    }
    gallery
}

#[derive(Debug)]
struct CacheEntry {
    bytes: Arc<[u8]>,
    last_shown: u64,
}

/// In-memory byte LRU cache keyed by what each entry is fetched as, capped at
/// a byte budget (64 MiB by default). Nothing is ever written to disk; least recently shown
/// entries are dropped first.
#[derive(Debug)]
pub struct ByteCache<K> {
    budget: usize,
    total_bytes: usize,
    tick: u64,
    entries: HashMap<K, CacheEntry>,
    by_recency: BTreeMap<u64, K>,
}

impl<K: Clone + Eq + Hash> Default for ByteCache<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Clone + Eq + Hash> ByteCache<K> {
    /// Creates an empty cache with the default 64 MiB budget.
    pub fn new() -> Self {
        Self::with_budget(DEFAULT_PICTURE_CACHE_BYTES)
    }

    /// Creates an empty cache capped at `budget` bytes.
    pub fn with_budget(budget: usize) -> Self {
        Self {
            budget,
            total_bytes: 0,
            tick: 0,
            entries: HashMap::new(),
            by_recency: BTreeMap::new(),
        }
    }

    pub fn budget(&self) -> usize {
        self.budget
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, id: &K) -> bool {
        self.entries.contains_key(id)
    }

    /// Reads cached bytes without updating recency (for immutable views).
    pub fn peek(&self, id: &K) -> Option<&Arc<[u8]>> {
        self.entries.get(id).map(|entry| &entry.bytes)
    }

    /// Re-keys every cached entry in place (for example when a paired Remote is
    /// renamed), preserving byte accounting and recency order.
    pub fn rekey(&mut self, mut remap: impl FnMut(&mut K)) {
        let mut entries = HashMap::with_capacity(self.entries.len());
        let mut by_recency = BTreeMap::new();
        for (mut key, entry) in self.entries.drain() {
            remap(&mut key);
            by_recency.insert(entry.last_shown, key.clone());
            entries.insert(key, entry);
        }
        self.entries = entries;
        self.by_recency = by_recency;
        self.total_bytes = self.entries.values().map(|e| e.bytes.len()).sum();
    }

    /// Marks `id` as most recently shown. Returns `true` if `id` is cached.
    pub fn touch(&mut self, id: &K) -> bool {
        let Some(entry) = self.entries.get_mut(id) else {
            return false;
        };
        let old_tick = entry.last_shown;
        self.tick = self.tick.saturating_add(1);
        let next_tick = self.tick;
        entry.last_shown = next_tick;
        self.by_recency.remove(&old_tick);
        self.by_recency.insert(next_tick, id.clone());
        true
    }

    /// Inserts `bytes` under `id`, marking it most recently shown and evicting
    /// the least recently shown entries until `total_bytes <= budget`. Returns
    /// the evicted ids so a Client can release any decoded GPU handles for
    /// them.
    ///
    /// If `bytes.len() > budget`, nothing is inserted and the existing cache is
    /// left untouched.
    pub fn insert(&mut self, id: K, bytes: Arc<[u8]>) -> Vec<K> {
        if bytes.len() > self.budget {
            return Vec::new();
        }
        if let Some(existing) = self.entries.remove(&id) {
            self.by_recency.remove(&existing.last_shown);
            self.total_bytes = self.total_bytes.saturating_sub(existing.bytes.len());
        }
        let mut evicted = Vec::new();
        while self.total_bytes + bytes.len() > self.budget {
            let Some((&oldest_tick, _)) = self.by_recency.iter().next() else {
                break;
            };
            let Some(oldest_id) = self.by_recency.remove(&oldest_tick) else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_id) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
                evicted.push(oldest_id);
            }
        }
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        self.total_bytes += bytes.len();
        self.entries.insert(
            id.clone(),
            CacheEntry {
                bytes,
                last_shown: tick,
            },
        );
        self.by_recency.insert(tick, id);
        evicted
    }

    /// Removes `id` from the cache if present, freeing its byte budget.
    /// Returns `true` if an entry was removed.
    pub fn remove(&mut self, id: &K) -> bool {
        let Some(existing) = self.entries.remove(id) else {
            return false;
        };
        self.by_recency.remove(&existing.last_shown);
        self.total_bytes = self.total_bytes.saturating_sub(existing.bytes.len());
        true
    }

    /// Removes all entries from the cache.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.by_recency.clear();
        self.total_bytes = 0;
    }
}

/// The bytes of pictures and attachments a Client fetched, each by its id.
pub type PictureByteCache = ByteCache<AttachmentId>;

/// Decodes `%XX` sequences in `input` when the result is valid UTF-8, leaving
/// invalid sequences untouched.
pub(crate) fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::{ActivityStatus, AttachmentBinding, MessageStatus, TurnId};

    fn descriptor(id: &str, width: u32, height: u32) -> AttachmentDescriptor {
        AttachmentDescriptor {
            id: AttachmentId::new(id),
            kind: AttachmentKind::Image { width, height },
            mime_type: "image/png".to_owned(),
            byte_length: 128,
        }
    }

    #[test]
    fn not_kept_reason_words_match_spec_table_and_unknown_fallback() {
        assert_eq!(
            not_kept_words(Some(PictureNotKept::NoFile)),
            "Picture not found"
        );
        assert_eq!(
            not_kept_words(Some(PictureNotKept::NotAnImage)),
            "Not a PNG, JPEG, GIF or WebP picture"
        );
        assert_eq!(
            not_kept_words(Some(PictureNotKept::TooLarge)),
            "Too large to show"
        );
        assert_eq!(
            not_kept_words(Some(PictureNotKept::Unreadable)),
            "Could not be read"
        );
        assert_eq!(
            not_kept_words(Some(PictureNotKept::TooMany)),
            "Too many pictures in one message"
        );
        assert_eq!(
            not_kept_words(Some(PictureNotKept::Unknown)),
            "Could not be shown"
        );
        assert_eq!(not_kept_words(None), "Could not be shown");
    }

    #[test]
    fn oversize_checks_8192_boundary_and_distinguishes_tall_from_wide() {
        assert_eq!(oversize(8_192, 8_192), None);
        assert_eq!(
            readable_dimensions(&descriptor("ok", 8_192, 8_192)),
            Some([8_192, 8_192])
        );

        assert_eq!(oversize(400, 8_193), Some(PictureOversize::TooTall));
        assert_eq!(PictureOversize::TooTall.words(), "Too tall to show");
        assert_eq!(readable_dimensions(&descriptor("tall", 400, 8_193)), None);

        assert_eq!(oversize(8_193, 400), Some(PictureOversize::TooWide));
        assert_eq!(PictureOversize::TooWide.words(), "Too wide to show");
        assert_eq!(readable_dimensions(&descriptor("wide", 8_193, 400)), None);

        assert_eq!(oversize(9_000, 10_000), Some(PictureOversize::TooTall));
        assert_eq!(oversize(10_000, 9_000), Some(PictureOversize::TooWide));
        assert_eq!(readable_dimensions(&descriptor("zero", 0, 100)), None);
        assert_eq!(
            readable_dimensions(&AttachmentDescriptor {
                id: AttachmentId::new("u"),
                kind: AttachmentKind::Unknown,
                mime_type: "application/octet-stream".to_owned(),
                byte_length: 10,
            }),
            None
        );
    }

    #[test]
    fn accessible_names_prefer_alt_text_then_file_name() {
        assert_eq!(
            accessible_name(Some("Revenue chart"), "docs/chart.png"),
            "Revenue chart"
        );
        assert_eq!(accessible_name(Some("   "), "docs/chart.png"), "chart.png");
        assert_eq!(accessible_name(None, "/private/tmp/shot.png"), "shot.png");
        assert_eq!(
            accessible_name(None, "file:///tmp/acme/deps.png?v=1#top"),
            "deps.png"
        );
        assert_eq!(
            accessible_name(None, "design%20notes/monthly%20revenue.png"),
            "monthly revenue.png"
        );
        assert_eq!(
            accessible_name(None, r"C:\Users\reader\shots\capture.webp"),
            "capture.webp"
        );
        assert_eq!(attachment_name("[Image 1]"), "Image 1");
        assert_eq!(attachment_name("Screenshot"), "Screenshot");
        assert_eq!(
            tool_call_picture_name("screenshot"),
            "Picture from screenshot"
        );
        assert_eq!(viewer_pill("chart.png", 1, 5), "chart.png · 2 of 5");
    }

    #[test]
    fn message_tiles_deduplicates_by_picture_id_and_omits_inline_images() {
        let a = descriptor("id-a", 100, 100);
        let b = descriptor("id-b", 200, 100);
        let c = descriptor("id-c", 300, 100);
        let pictures = vec![
            MessagePicture::new(
                "docs/a.png",
                PictureNaming::Image,
                PictureOutcome::kept(a.clone()),
            ),
            MessagePicture::new(
                "./docs/a.png",
                PictureNaming::Link,
                PictureOutcome::kept(a.clone()),
            ),
            MessagePicture::new(
                "docs/b.png",
                PictureNaming::Link,
                PictureOutcome::kept(b.clone()),
            ),
            MessagePicture::new(
                "docs/missing.png",
                PictureNaming::CodeSpan,
                PictureOutcome::not_kept(PictureNotKept::NoFile),
            ),
            MessagePicture::new(
                "docs/c.png",
                PictureNaming::CodeSpan,
                PictureOutcome::kept(c.clone()),
            ),
            MessagePicture::new(
                "./docs/b.png",
                PictureNaming::CodeSpan,
                PictureOutcome::kept(b.clone()),
            ),
            MessagePicture::new(
                "docs/c-copy.png",
                PictureNaming::Unknown,
                PictureOutcome::kept(c.clone()),
            ),
        ];
        let drawn = HashSet::from(["docs/a.png"]);
        let tiles = message_tiles(&pictures, &drawn);
        assert_eq!(
            tiles,
            vec![
                MessageTile {
                    name: "docs/b.png",
                    descriptor: &b,
                },
                MessageTile {
                    name: "docs/c.png",
                    descriptor: &c,
                },
            ]
        );
    }

    #[test]
    fn message_tiles_keeps_tile_when_inline_image_was_not_drawn_as_block_image() {
        let a = descriptor("id-a", 100, 100);
        let pictures = vec![
            MessagePicture::new(
                "docs/a.png",
                PictureNaming::Image,
                PictureOutcome::kept(a.clone()),
            ),
            MessagePicture::new(
                "./docs/a.png",
                PictureNaming::Link,
                PictureOutcome::kept(a.clone()),
            ),
        ];
        // Suppose `![a](docs/a.png)` stood inside a heading so Rune drew no inline image for it.
        let drawn = HashSet::new();
        let tiles = message_tiles(&pictures, &drawn);
        assert_eq!(
            tiles,
            vec![MessageTile {
                name: "./docs/a.png",
                descriptor: &a,
            }]
        );
    }

    #[test]
    fn byte_cache_defaults_to_64_mib_and_evicts_least_recently_shown_first() {
        assert_eq!(PictureByteCache::new().budget(), 64 * 1024 * 1024);

        let mut cache = PictureByteCache::with_budget(10);
        let a = AttachmentId::new("a");
        let b = AttachmentId::new("b");
        let c = AttachmentId::new("c");
        let d = AttachmentId::new("d");

        assert!(cache.insert(a.clone(), Arc::from([1u8; 4])).is_empty());
        assert!(cache.insert(b.clone(), Arc::from([2u8; 4])).is_empty());
        assert_eq!(cache.total_bytes(), 8);

        // Touch `a` so `b` is now least recently shown.
        assert!(cache.touch(&a));
        let evicted = cache.insert(c.clone(), Arc::from([3u8; 4]));
        assert_eq!(evicted, vec![b.clone()]);
        assert!(cache.contains(&a));
        assert!(!cache.contains(&b));
        assert!(cache.contains(&c));
        assert_eq!(cache.total_bytes(), 8);

        // Inserting a 7-byte entry must evict both `a` and `c` (oldest first).
        let evicted = cache.insert(d.clone(), Arc::from([4u8; 7]));
        assert_eq!(evicted, vec![a, c]);
        assert!(cache.contains(&d));
        assert_eq!(cache.total_bytes(), 7);

        // An entry exceeding the whole budget is ignored without disturbing cached bytes.
        let evicted = cache.insert(AttachmentId::new("huge"), Arc::from([9u8; 11]));
        assert!(evicted.is_empty());
        assert!(cache.contains(&d));
        assert_eq!(cache.total_bytes(), 7);
    }

    #[test]
    fn session_gallery_orders_attachments_inline_images_tiles_and_tool_calls_in_transcript_order() {
        let turn_id = TurnId::new();
        let user_msg_id = MessageId::new();
        let agent_msg_id = MessageId::new();
        let tool_id = ActivityId::new();

        let att = descriptor("att-1", 400, 300);
        let tool_pic = descriptor("tool-1", 320, 240);
        let inline_pic = descriptor("inline-1", 600, 400);
        let tile_pic = descriptor("tile-1", 500, 500);
        let oversize_pic = descriptor("oversize-1", 100, 9_000);

        let user_msg = Message {
            id: user_msg_id,
            turn_id,
            role: MessageRole::User,
            status: MessageStatus::Completed,
            content: "Check [Image 1]".to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: vec![AttachmentBinding {
                attachment_id: att.id.clone(),
                label: "[Image 1]".to_owned(),
                span: shaman_protocol::TextSpan::from(6..15),
            }],
            pictures: Vec::new(),
            truncated: false,
            author: None,
        };
        let tool = Activity::ToolCall {
            read: None,
            id: tool_id,
            turn_id,
            status: ActivityStatus::Completed,
            name: "view_image".to_owned(),
            server: None,
            input: String::new(),
            input_truncated: false,
            output: String::new(),
            output_truncated: false,
            omitted_parts: 1,
            pictures: vec![PictureOutcome::kept(tool_pic.clone())],
            progress: None,
        };
        let agent_msg = Message {
            id: agent_msg_id,
            turn_id,
            role: MessageRole::Agent,
            status: MessageStatus::Completed,
            content: "![Arch](docs/arch.png)\n\nSee `docs/tile.png` and `docs/huge.png`."
                .to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: vec![
                MessagePicture::new(
                    "docs/arch.png",
                    PictureNaming::Image,
                    PictureOutcome::kept(inline_pic.clone()),
                ),
                MessagePicture::new(
                    "docs/tile.png",
                    PictureNaming::CodeSpan,
                    PictureOutcome::kept(tile_pic.clone()),
                ),
                MessagePicture::new(
                    "docs/huge.png",
                    PictureNaming::CodeSpan,
                    PictureOutcome::kept(oversize_pic),
                ),
            ],
            truncated: false,
            author: None,
        };

        let mut snapshot = crate::fixtures::snapshot();
        snapshot.title = "Pictures".to_owned();
        snapshot.messages = vec![user_msg, agent_msg];
        snapshot.activities = vec![tool];
        snapshot.transcript = vec![
            TranscriptItem::Message {
                message_id: user_msg_id,
            },
            TranscriptItem::Activity {
                activity_id: tool_id,
            },
            TranscriptItem::Message {
                message_id: agent_msg_id,
            },
        ];
        snapshot.attachments = vec![att.clone()];

        let gallery = session_gallery(&snapshot, |message| {
            if message.id == agent_msg_id {
                vec![("docs/arch.png".to_owned(), "Arch".to_owned())]
            } else {
                Vec::new()
            }
        });

        assert_eq!(
            gallery,
            vec![
                GalleryPicture {
                    source: PictureSource::PromptAttachment {
                        message_id: user_msg_id,
                        index: 0,
                    },
                    attachment_id: att.id,
                    dimensions: [400, 300],
                    name: "Image 1".to_owned(),
                },
                GalleryPicture {
                    source: PictureSource::ToolCall {
                        activity_id: tool_id,
                        index: 0,
                    },
                    attachment_id: tool_pic.id,
                    dimensions: [320, 240],
                    name: "Picture from view_image".to_owned(),
                },
                GalleryPicture {
                    source: PictureSource::MessageImage {
                        message_id: agent_msg_id,
                        occurrence: 0,
                    },
                    attachment_id: inline_pic.id,
                    dimensions: [600, 400],
                    name: "Arch".to_owned(),
                },
                GalleryPicture {
                    source: PictureSource::MessageTile {
                        message_id: agent_msg_id,
                        attachment_id: tile_pic.id.clone(),
                    },
                    attachment_id: tile_pic.id,
                    dimensions: [500, 500],
                    name: "tile.png".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn byte_cache_remove_frees_budget_and_recency_entry() {
        let mut cache = PictureByteCache::with_budget(10);
        let a = AttachmentId::new("a");
        let b = AttachmentId::new("b");
        let c = AttachmentId::new("c");

        cache.insert(a.clone(), Arc::from([1u8; 6]));
        cache.insert(b.clone(), Arc::from([2u8; 4]));
        assert_eq!(cache.total_bytes(), 10);

        assert!(cache.remove(&a));
        assert!(!cache.remove(&a));
        assert!(!cache.contains(&a));
        assert_eq!(cache.total_bytes(), 4);

        let evicted = cache.insert(c.clone(), Arc::from([3u8; 6]));
        assert!(evicted.is_empty());
        assert!(cache.contains(&b));
        assert!(cache.contains(&c));
        assert_eq!(cache.total_bytes(), 10);
    }

    #[test]
    fn tool_call_not_kept_lines_group_by_reason_in_first_seen_order_and_handle_singular_plural() {
        assert_eq!(
            tool_call_not_kept_line(Some(PictureNotKept::NoFile), 1),
            "1 picture not shown: file not found"
        );
        assert_eq!(
            tool_call_not_kept_line(Some(PictureNotKept::NotAnImage), 2),
            "2 pictures not shown: not a PNG, JPEG, GIF or WebP picture"
        );
        assert_eq!(
            tool_call_not_kept_line(Some(PictureNotKept::TooLarge), 1),
            "1 picture not shown: too large to show"
        );
        assert_eq!(
            tool_call_not_kept_line(Some(PictureNotKept::Unreadable), 2),
            "2 pictures not shown: could not be read"
        );
        assert_eq!(
            tool_call_not_kept_line(Some(PictureNotKept::TooMany), 3),
            "3 pictures not shown: too many for one tool call"
        );
        assert_eq!(
            tool_call_not_kept_line(Some(PictureNotKept::Unknown), 1),
            "1 picture not shown: could not be shown"
        );
        assert_eq!(
            tool_call_not_kept_line(None, 2),
            "2 pictures not shown: could not be shown"
        );

        let outcomes = vec![
            PictureOutcome::kept(descriptor("kept-1", 100, 100)),
            PictureOutcome::not_kept(PictureNotKept::TooLarge),
            PictureOutcome::not_kept(PictureNotKept::TooMany),
            PictureOutcome::not_kept(PictureNotKept::TooMany),
            PictureOutcome::not_kept(PictureNotKept::Unknown),
            PictureOutcome::not_kept(PictureNotKept::TooMany),
            PictureOutcome::default(),
        ];
        assert_eq!(
            tool_call_not_kept_lines(&outcomes),
            vec![
                "1 picture not shown: too large to show",
                "3 pictures not shown: too many for one tool call",
                "2 pictures not shown: could not be shown",
            ]
        );
    }

    #[test]
    fn unentered_omitted_parts_subtracts_entries_and_preserves_legacy_counts() {
        let kept = PictureOutcome::kept(descriptor("k", 200, 100));
        let dropped = PictureOutcome::not_kept(PictureNotKept::TooMany);

        // Legacy Tool Call (empty pictures): keeps full count.
        assert_eq!(unentered_omitted_parts(3, &[]), 3);
        assert_eq!(omitted_parts_note(1), "1 non-text part not shown");
        assert_eq!(omitted_parts_note(3), "3 non-text parts not shown");

        // Every omitted part accounted for by pictures entries.
        assert_eq!(
            unentered_omitted_parts(2, &[kept.clone(), dropped.clone()]),
            0
        );

        // Mix of pictures entries + non-image parts (e.g., PDF).
        assert_eq!(unentered_omitted_parts(4, &[kept, dropped]), 2);

        // Defensive saturation if entries exceed omitted_parts.
        assert_eq!(
            unentered_omitted_parts(
                1,
                &vec![PictureOutcome::not_kept(PictureNotKept::TooLarge); 3]
            ),
            0
        );
    }
}
