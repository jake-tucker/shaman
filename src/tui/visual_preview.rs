//! Still previews of published HTML visuals in the TUI (`#1226`, `#1211`).
//!
//! On a terminal whose graphics probe answered with Kitty, iTerm2, or Sixel —
//! and while `transcript.image_previews` is enabled — each placed or unplaced
//! HTML visual reserves rows sized from its published measurements so the
//! Transcript does not jump when its still PNG lands. Every visual retains its
//! title and meaningful description as ordinary text in every terminal.
//!
//! Reuses the graphics probe, [`PreviewMode`], admitted format validation,
//! `ratatui-image` protocol encoding, and whole-uncovered drawable area rules
//! from [`super::attachment_preview`].

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::bail;
use image::{DynamicImage, imageops::FilterType};
use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};
use ratatui_image::{Image, protocol::Protocol};

pub use shaman_client_model::visuals::{
    SessionVisuals, VisualExportBytes, VisualExportRequest, VisualStillFailure, VisualStillRequest,
};
use shaman_protocol::{
    SessionReference, SessionSnapshot, VisualId, VisualMeasurements,
    suggested_visual_export_filename,
};

use super::attachment_preview::{
    PreviewMode, PreviewScope, cells_for_pixels, decode_preview_image, drawable_area,
    encode_protocol_image,
};
use crate::terminal::{CellSize, GraphicsProtocol};

/// Maximum cached `(VisualId, columns, rows)` protocol encodings retained in
/// memory across terminal resizes before evicting stale sizes.
const MAX_ENCODED_STILLS: usize = 32;

/// Maximum terminal rows reserved for one HTML visual still so a tall visual
/// stays wholly drawable inside ordinary terminal viewports without clipping.
pub(super) const VISUAL_MAX_ROWS: u16 = 12;

/// Fallback natural dimensions when a published visual reports zero width or
/// height measurements.
const DEFAULT_VISUAL_WIDTH_PX: u32 = 800;
const DEFAULT_VISUAL_HEIGHT_PX: u32 = 450;

/// Target terminal geometry and graphics protocol for encoding one visual still.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct VisualDecodeTarget {
    pub(super) columns: u16,
    pub(super) rows: u16,
    pub(super) cell_size: CellSize,
    pub(super) protocol: GraphicsProtocol,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct EncodedVisualKey {
    visual_id: VisualId,
    columns: u16,
    rows: u16,
}

#[derive(Clone)]
struct EncodedVisual {
    drawn_columns: u16,
    drawn_rows: u16,
    protocol: Protocol,
}

#[derive(Clone)]
struct PreEncodedVisual {
    target: VisualDecodeTarget,
    encoded: EncodedVisual,
}

/// Decoded still preview image for one published HTML visual, ready to encode
/// for any terminal width and graphics protocol without re-fetching bytes from
/// the Server.
#[derive(Clone)]
pub struct VisualStill {
    image: Arc<DynamicImage>,
    pre_encoded: Option<PreEncodedVisual>,
}

impl std::fmt::Debug for VisualStill {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VisualStill")
            .field("width", &self.image.width())
            .field("height", &self.image.height())
            .finish_non_exhaustive()
    }
}

impl VisualStill {
    /// Decodes a published visual's still bytes (`PNG`, `JPEG`, `GIF`, or
    /// `WebP`). Any other format is refused before a decoder sees it.
    pub fn decode(bytes: &[u8]) -> anyhow::Result<Self> {
        let image = decode_preview_image(bytes)?;
        Ok(Self::from_image(image))
    }

    /// Decodes still bytes and pre-encodes them for `target` off the UI thread.
    pub(super) fn decode_for(bytes: &[u8], target: VisualDecodeTarget) -> anyhow::Result<Self> {
        let still = Self::decode(bytes)?;
        let encoded = still.encode_for(target)?;
        Ok(Self {
            image: still.image,
            pre_encoded: Some(PreEncodedVisual { target, encoded }),
        })
    }

    /// Wraps an already-decoded image (used by unit and rendering tests without
    /// network or PNG decoding overhead).
    pub fn from_image(image: DynamicImage) -> Self {
        Self {
            image: Arc::new(image),
            pre_encoded: None,
        }
    }

    /// Scales the still preserving aspect ratio to fit within `target`'s cell
    /// box and encodes it for `target.protocol`.
    fn encode_for(&self, target: VisualDecodeTarget) -> anyhow::Result<EncodedVisual> {
        if target.cell_size.width == 0
            || target.cell_size.height == 0
            || target.columns == 0
            || target.rows == 0
        {
            bail!("a visual still needs non-zero cell size and cell area");
        }
        let (pixel_w, pixel_h) = fit_pixels(
            self.image.width(),
            self.image.height(),
            u64::from(target.columns) * u64::from(target.cell_size.width),
            u64::from(target.rows) * u64::from(target.cell_size.height),
        );
        let drawn_columns = cells_for_pixels(pixel_w, target.cell_size.width).min(target.columns);
        let drawn_rows = cells_for_pixels(pixel_h, target.cell_size.height).min(target.rows);
        let scaled = self
            .image
            .resize_exact(pixel_w, pixel_h, FilterType::Triangle);
        let protocol = encode_protocol_image(scaled, drawn_columns, drawn_rows, target.protocol)?;
        Ok(EncodedVisual {
            drawn_columns,
            drawn_rows,
            protocol,
        })
    }
}

/// Scales `(width, height)` down only if needed to fit within `(max_w, max_h)`
/// while preserving aspect ratio.
fn fit_pixels(width: u32, height: u32, max_w: u64, max_h: u64) -> (u32, u32) {
    let mut scaled_w = u64::from(width.max(1));
    let mut scaled_h = u64::from(height.max(1));
    if scaled_w > max_w {
        scaled_h = (scaled_h * max_w + scaled_w / 2) / scaled_w;
        scaled_w = max_w;
    }
    if scaled_h > max_h {
        scaled_w = (scaled_w * max_h + scaled_h / 2) / scaled_h;
        scaled_h = max_h;
    }
    (
        u32::try_from(scaled_w.max(1)).unwrap_or(u32::MAX),
        u32::try_from(scaled_h.max(1)).unwrap_or(u32::MAX),
    )
}

/// Computes the reserved `(columns, rows)` for a visual still at `cell_size`
/// inside `available_columns`, capped to [`VISUAL_MAX_ROWS`]. Returns `None`
/// when no graphics box can be laid out.
pub(super) fn visual_still_cells(
    measurements: VisualMeasurements,
    available_columns: u16,
    cell_size: CellSize,
) -> Option<(u16, u16)> {
    if available_columns == 0 || cell_size.width == 0 || cell_size.height == 0 {
        return None;
    }
    let natural_w = if measurements.viewport_width > 0 {
        measurements.viewport_width
    } else {
        DEFAULT_VISUAL_WIDTH_PX
    };
    let natural_h = if measurements.captured_height > 0 {
        measurements.captured_height
    } else {
        DEFAULT_VISUAL_HEIGHT_PX
    };
    let max_w = u64::from(available_columns) * u64::from(cell_size.width);
    let max_h = u64::from(VISUAL_MAX_ROWS) * u64::from(cell_size.height);
    let (pixel_w, pixel_h) = fit_pixels(natural_w, natural_h, max_w, max_h);
    let columns = cells_for_pixels(pixel_w, cell_size.width).min(available_columns);
    let rows = cells_for_pixels(pixel_h, cell_size.height).min(VISUAL_MAX_ROWS);
    Some((columns, rows))
}

/// How one HTML visual presents inside a Transcript unit for the current
/// terminal capability, Setting, width, and fetch state.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum VisualPresentationState {
    /// Text-only terminal, `image_previews` disabled, or zero available width:
    /// show title and meaningful description only.
    TextOnly,
    /// Graphics enabled and still not yet loaded: reserve `rows` with a
    /// readable loading line so layout does not jump when the still arrives.
    Loading { columns: u16, rows: u16 },
    /// Graphics enabled and still decoded: reserve `rows` blank lines and draw
    /// the still at frame end when wholly in view and uncovered.
    Ready { columns: u16, rows: u16 },
    /// Fetch or decode failed: show title, readable failure message, and
    /// meaningful description without blank reserved space.
    Failed { message: String },
}

#[derive(Clone)]
enum Entry {
    Fetching {
        request: VisualStillRequest,
        target: VisualDecodeTarget,
    },
    Ready(VisualStill),
    Failed {
        message: String,
        transient: bool,
    },
}

/// One ready visual still reserved at a place in the current frame, waiting on
/// frame end to verify it is wholly inside the viewport and uncovered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ReservedVisual {
    pub(super) top: i32,
    pub(super) left: u16,
    pub(super) columns: u16,
    pub(super) rows: u16,
    pub(super) viewport: Rect,
    pub(super) visual_id: VisualId,
}

#[derive(Clone, Debug, Default)]
struct VisualFrame {
    wanted: Vec<(VisualId, u16, u16)>,
    reserved: Vec<ReservedVisual>,
}

/// Cached visual stills for the open Session and per-frame reservations.
#[derive(Clone, Default)]
pub(super) struct VisualPreviews {
    mode: PreviewMode,
    scope: PreviewScope,
    entries: HashMap<VisualId, Entry>,
    encoded: RefCell<HashMap<EncodedVisualKey, EncodedVisual>>,
    generation: u64,
    requests: u64,
    frame: RefCell<VisualFrame>,
}

impl std::fmt::Debug for VisualPreviews {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VisualPreviews")
            .field("mode", &self.mode)
            .field("scope", &self.scope)
            .field("entries", &self.entries.len())
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl VisualPreviews {
    /// Holds only `scope`'s visual stills, presented as `mode` says.
    ///
    /// Switching Sessions, returning to the Landing, or turning image previews
    /// off drops cached entries and abandons in-flight fetches. When only the
    /// terminal's cell size changes within the same Session while graphics
    /// stay enabled, decoded images stay cached and only protocol encodings
    /// clear.
    pub(super) fn hold_for(&mut self, scope: PreviewScope, mode: PreviewMode) {
        if self.scope == scope && self.mode == mode {
            return;
        }
        let same_session_graphics =
            self.scope == scope && self.mode.graphics().is_some() && mode.graphics().is_some();
        self.scope = scope;
        self.mode = mode;
        self.encoded.get_mut().clear();
        if !same_session_graphics {
            self.entries.clear();
        }
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn carry_to(&mut self, scope: PreviewScope) {
        self.scope = scope;
    }

    pub(super) fn fingerprint(&self) -> u64 {
        self.generation
    }

    /// Resolves how `visual_id` should project inside `available_columns`.
    pub(super) fn presentation(
        &self,
        visual_id: &VisualId,
        measurements: VisualMeasurements,
        available_columns: u16,
    ) -> VisualPresentationState {
        let Some((cell_size, _)) = self.mode.graphics() else {
            return VisualPresentationState::TextOnly;
        };
        let Some((columns, rows)) = visual_still_cells(measurements, available_columns, cell_size)
        else {
            return VisualPresentationState::TextOnly;
        };
        match self.entries.get(visual_id) {
            Some(Entry::Ready(_)) => VisualPresentationState::Ready { columns, rows },
            Some(Entry::Failed { message, .. }) => VisualPresentationState::Failed {
                message: message.clone(),
            },
            Some(Entry::Fetching { .. }) | None => {
                VisualPresentationState::Loading { columns, rows }
            }
        }
    }

    pub(super) fn begin_frame(&self) {
        let mut frame = self.frame.borrow_mut();
        frame.wanted.clear();
        frame.reserved.clear();
    }

    /// Records that this frame showed `visual_id` in view, so its still is
    /// fetched if not already held or in flight.
    pub(super) fn want(&self, visual_id: &VisualId, columns: u16, rows: u16) {
        if self.mode.graphics().is_none() || columns == 0 || rows == 0 {
            return;
        }
        if self.entries.contains_key(visual_id) {
            return;
        }
        let mut frame = self.frame.borrow_mut();
        if !frame.wanted.iter().any(|(id, _, _)| id == visual_id) {
            frame.wanted.push((visual_id.clone(), columns, rows));
        }
    }

    pub(super) fn reserve(&self, visual: ReservedVisual) {
        self.frame.borrow_mut().reserved.push(visual);
    }

    /// Returns the next visual still wanted by the last frame that is neither
    /// cached nor in flight, marking it as fetching.
    pub(super) fn take_fetch(
        &mut self,
    ) -> Option<(VisualStillRequest, SessionReference, VisualId)> {
        let frame = self.frame.get_mut();
        let Some((cell_size, protocol)) = self.mode.graphics() else {
            frame.wanted.clear();
            return None;
        };
        let PreviewScope::Session(session) = &self.scope else {
            frame.wanted.clear();
            return None;
        };
        while !frame.wanted.is_empty() {
            let (visual_id, columns, rows) = frame.wanted.remove(0);
            if let std::collections::hash_map::Entry::Vacant(entry) =
                self.entries.entry(visual_id.clone())
            {
                self.requests = self.requests.wrapping_add(1);
                let request = VisualStillRequest::numbered(self.requests);
                entry.insert(Entry::Fetching {
                    request,
                    target: VisualDecodeTarget {
                        columns,
                        rows,
                        cell_size,
                        protocol,
                    },
                });
                return Some((request, session.clone(), visual_id));
            }
        }
        None
    }

    pub(super) fn awaited(&self) -> HashSet<VisualStillRequest> {
        self.entries
            .values()
            .filter_map(|entry| match entry {
                Entry::Fetching { request, .. } => Some(*request),
                Entry::Ready(_) | Entry::Failed { .. } => None,
            })
            .collect()
    }

    pub(super) fn awaits(&self, request: VisualStillRequest) -> bool {
        self.entries.values().any(
            |entry| matches!(entry, Entry::Fetching { request: asked, .. } if *asked == request),
        )
    }

    pub(super) fn decode_target(&self, request: VisualStillRequest) -> Option<VisualDecodeTarget> {
        self.entries.values().find_map(|entry| match entry {
            Entry::Fetching {
                request: asked,
                target,
            } if *asked == request => Some(*target),
            _ => None,
        })
    }

    /// Lands a decoded still for `request`, ignoring stale answers whose
    /// request is no longer awaited.
    pub(super) fn receive(&mut self, request: VisualStillRequest, mut still: VisualStill) {
        let Some((visual_id, entry)) = self.entries.iter_mut().find(|(_, entry)| {
            matches!(entry, Entry::Fetching { request: asked, .. } if *asked == request)
        }) else {
            return;
        };
        if let Some(pre) = still.pre_encoded.take()
            && self.mode.graphics() == Some((pre.target.cell_size, pre.target.protocol))
        {
            self.encoded.get_mut().insert(
                EncodedVisualKey {
                    visual_id: visual_id.clone(),
                    columns: pre.target.columns,
                    rows: pre.target.rows,
                },
                pre.encoded,
            );
        }
        *entry = Entry::Ready(still);
        self.generation = self.generation.wrapping_add(1);
    }

    /// Lands a fetch or decode failure for `request`, leaving a readable
    /// message beside the visual's title and description.
    pub(super) fn receive_failure(
        &mut self,
        request: VisualStillRequest,
        failure: &VisualStillFailure,
    ) {
        let Some((_, entry)) = self.entries.iter_mut().find(|(_, entry)| {
            matches!(entry, Entry::Fetching { request: asked, .. } if *asked == request)
        }) else {
            return;
        };
        *entry = Entry::Failed {
            message: failure.message().to_owned(),
            transient: failure.is_transient(),
        };
        self.generation = self.generation.wrapping_add(1);
    }

    /// Clears transient (`Unanswered`) fetch failures when the owning Session
    /// reconnects so visible stills retry automatically on the next frame,
    /// while leaving permanent failures (missing data, capability refusal,
    /// oversized payload) intact beside the visual's text alternative.
    pub(super) fn clear_transient_failures(&mut self) {
        let before = self.entries.len();
        self.entries.retain(|_, entry| {
            !matches!(
                entry,
                Entry::Failed {
                    transient: true,
                    ..
                }
            )
        });
        if self.entries.len() != before {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Draws every reserved visual still that stands wholly inside its
    /// viewport and uncovered by `covers`; every other reservation keeps its
    /// reserved rows blank so no image is clipped or drawn over an overlay.
    pub(super) fn draw(&self, buffer: &mut Buffer, covers: &[Rect]) {
        let Some((cell_size, protocol)) = self.mode.graphics() else {
            return;
        };
        let frame = self.frame.borrow();
        let mut encoded = self.encoded.borrow_mut();
        for reservation in &frame.reserved {
            let Some(area) = drawable_area(
                reservation.top,
                reservation.left,
                reservation.columns,
                reservation.rows,
                reservation.viewport,
                covers,
            ) else {
                continue;
            };
            let Some(Entry::Ready(still)) = self.entries.get(&reservation.visual_id) else {
                continue;
            };
            let key = EncodedVisualKey {
                visual_id: reservation.visual_id.clone(),
                columns: reservation.columns,
                rows: reservation.rows,
            };
            if !encoded.contains_key(&key) {
                let target = VisualDecodeTarget {
                    columns: reservation.columns,
                    rows: reservation.rows,
                    cell_size,
                    protocol,
                };
                match still.encode_for(target) {
                    Ok(rendered) => {
                        if encoded.len() >= MAX_ENCODED_STILLS {
                            encoded.clear();
                        }
                        encoded.insert(key.clone(), rendered);
                    }
                    Err(error) => {
                        tracing::warn!(
                            visual_id = %reservation.visual_id,
                            "could not encode visual still: {error:#}"
                        );
                        continue;
                    }
                }
            }
            if let Some(rendered) = encoded.get(&key) {
                let drawn = Rect {
                    x: area.x,
                    y: area.y,
                    width: rendered.drawn_columns.min(area.width),
                    height: rendered.drawn_rows.min(area.height),
                };
                Image::new(&rendered.protocol).render(drawn, buffer);
            }
        }
    }
}

/// One in-flight standalone HTML visual export initiated in the TUI, waiting
/// for bytes from the Session's owning Server before saving on the viewing
/// device.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingTuiVisualExport {
    pub(super) session: SessionReference,
    pub(super) visual_id: VisualId,
    pub(super) title: String,
    pub(super) destination: PathBuf,
}

/// Resolved action for a TUI `/export-visual` (or `/export`) command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ExportVisualPlan {
    Export {
        session: SessionReference,
        visual_id: VisualId,
        title: String,
        destination: PathBuf,
    },
    List(String),
    Cancel,
    Refused(String),
}

/// Tracks in-flight TUI standalone HTML exports and resolves local viewing-device
/// destinations without ever writing on a remote server.
#[derive(Clone, Debug, Default)]
pub(super) struct VisualExports {
    pending: HashMap<VisualExportRequest, PendingTuiVisualExport>,
    next_request: u64,
    /// Optional override for the viewing device's local export directory (used
    /// in tests; defaults to `std::env::current_dir()`).
    base_dir_override: Option<PathBuf>,
}

impl VisualExports {
    #[cfg(test)]
    pub(super) fn set_base_dir(&mut self, dir: PathBuf) {
        self.base_dir_override = Some(dir);
    }

    pub(super) fn base_dir(&self) -> Result<PathBuf, String> {
        if let Some(dir) = &self.base_dir_override {
            return Ok(dir.clone());
        }
        std::env::current_dir()
            .map_err(|err| format!("Could not determine current directory for export: {err}"))
    }

    pub(super) fn begin(
        &mut self,
        session: SessionReference,
        visual_id: VisualId,
        title: String,
        destination: PathBuf,
    ) -> VisualExportRequest {
        self.next_request = self.next_request.wrapping_add(1).max(1);
        let request = VisualExportRequest::numbered(self.next_request);
        self.pending.insert(
            request,
            PendingTuiVisualExport {
                session,
                visual_id,
                title,
                destination,
            },
        );
        request
    }

    pub(super) fn take(&mut self, request: VisualExportRequest) -> Option<PendingTuiVisualExport> {
        self.pending.remove(&request)
    }

    pub(super) fn awaited(&self) -> HashSet<VisualExportRequest> {
        self.pending.keys().copied().collect()
    }

    pub(super) fn cancel_all(&mut self) -> usize {
        let count = self.pending.len();
        self.pending.clear();
        count
    }

    pub(super) fn cancel_not_in(&mut self, open: Option<&SessionReference>) {
        self.pending
            .retain(|_, pending| open.is_some_and(|session| session == &pending.session));
    }

    pub(super) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        for pending in self.pending.values_mut() {
            renames.apply_reference(&mut pending.session);
        }
    }
}

/// Parses a TUI `/export-visual` (`/export`) invocation against the open
/// Session's published visuals and resolves the safe local destination path on
/// the viewing device.
pub(super) fn plan_visual_export_command(
    snapshot: &SessionSnapshot,
    session: SessionReference,
    raw_args: Option<&str>,
    local_base_dir: &Path,
) -> ExportVisualPlan {
    let visuals = SessionVisuals::of(snapshot);
    let entries = visuals.entries();
    if entries.is_empty() {
        return ExportVisualPlan::Refused("No published visuals in this session.".to_owned());
    }

    let trimmed = raw_args.map(str::trim).unwrap_or("");
    if trimmed.eq_ignore_ascii_case("list") {
        let mut lines = Vec::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            let filename = suggested_visual_export_filename(&entry.visual.title);
            lines.push(format!(
                "{}. {} ({}, {})",
                idx + 1,
                entry.visual.title,
                entry.visual.visual_id,
                filename
            ));
        }
        return ExportVisualPlan::List(format!("Published visuals: {}", lines.join(" · ")));
    }
    if trimmed.eq_ignore_ascii_case("cancel") {
        return ExportVisualPlan::Cancel;
    }

    let (selected, raw_destination) = match visuals.select_for_export(raw_args) {
        Ok(pair) => pair,
        Err(err) => return ExportVisualPlan::Refused(err.message()),
    };

    let suggested = suggested_visual_export_filename(&selected.visual.title);
    let destination =
        match resolve_local_export_destination(local_base_dir, raw_destination, &suggested) {
            Ok(path) => path,
            Err(reason) => return ExportVisualPlan::Refused(reason),
        };

    ExportVisualPlan::Export {
        session,
        visual_id: selected.visual.visual_id.clone(),
        title: selected.visual.title.clone(),
        destination,
    }
}

fn strip_matching_quotes(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn has_html_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html"))
}

fn resolve_local_export_destination(
    local_base_dir: &Path,
    raw_destination: Option<&str>,
    suggested_filename: &str,
) -> Result<PathBuf, String> {
    let Some(raw) = raw_destination
        .map(strip_matching_quotes)
        .filter(|s| !s.is_empty())
    else {
        return Ok(unique_suggested_path(local_base_dir, suggested_filename));
    };
    if raw.contains('\0') {
        return Err("Export path cannot contain NUL bytes.".to_owned());
    }
    let ends_with_sep = raw.ends_with('/') || raw.ends_with('\\');
    let candidate = Path::new(raw);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        local_base_dir.join(candidate)
    };
    if ends_with_sep || resolved.is_dir() {
        return Ok(unique_suggested_path(&resolved, suggested_filename));
    }
    if !has_html_extension(&resolved) {
        return Err(format!(
            "Export destination `{}` must end with `.html` (or name a directory).",
            resolved.display()
        ));
    }
    if resolved.exists() {
        return Err(format!(
            "Refusing to overwrite existing file `{}`. Choose a new `.html` filename or a directory.",
            resolved.display()
        ));
    }
    Ok(resolved)
}

/// Returns `<dir>/<suggested_filename>` if unused, otherwise appends `-2`,
/// `-3`, ... before `.html` so default exports never clobber an earlier file.
fn unique_suggested_path(dir: &Path, suggested_filename: &str) -> PathBuf {
    let direct = dir.join(suggested_filename);
    if !direct.exists() {
        return direct;
    }
    let stem = suggested_filename
        .strip_suffix(".html")
        .unwrap_or(suggested_filename);
    for n in 2..=9_999u32 {
        let candidate = dir.join(format!("{stem}-{n}.html"));
        if !candidate.exists() {
            return candidate;
        }
    }
    direct
}

/// Atomically writes standalone HTML `bytes` to `destination` on the viewing
/// device without overwriting an existing file or ever opening the file.
pub(super) fn write_visual_export_atomically(
    destination: &Path,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    use std::io::Write as _;

    if destination.exists() {
        return Err(format!(
            "Refusing to overwrite existing file `{}`.",
            destination.display()
        ));
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|err| {
        format!(
            "Could not create export directory `{}`: {err}",
            parent.display()
        )
    })?;
    let tmp_name = format!(".shaman-export-{}.tmp", uuid::Uuid::new_v4().simple());
    let tmp_path = parent.join(tmp_name);
    std::fs::write(&tmp_path, bytes).map_err(|err| {
        format!(
            "Could not write export file `{}`: {err}",
            destination.display()
        )
    })?;
    match std::fs::hard_link(&tmp_path, destination) {
        Ok(()) => {
            let _ = std::fs::remove_file(&tmp_path);
            Ok(destination.to_path_buf())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(format!(
                "Refusing to overwrite existing file `{}`.",
                destination.display()
            ))
        }
        Err(_) => {
            // Fall back to `create_new` on filesystems (e.g. FAT/exFAT) where
            // `hard_link` fails with EPERM, Unsupported, or another OS error.
            let _ = std::fs::remove_file(&tmp_path);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(destination)
                .map_err(|open_err| {
                    if open_err.kind() == std::io::ErrorKind::AlreadyExists {
                        format!(
                            "Refusing to overwrite existing file `{}`.",
                            destination.display()
                        )
                    } else {
                        format!(
                            "Could not create export file `{}`: {open_err}",
                            destination.display()
                        )
                    }
                })?;
            file.write_all(bytes).map_err(|write_err| {
                let _ = std::fs::remove_file(destination);
                format!(
                    "Could not write export file `{}`: {write_err}",
                    destination.display()
                )
            })?;
            Ok(destination.to_path_buf())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use shaman_protocol::{Outlook, SessionId};

    use super::*;

    const CELL: CellSize = CellSize {
        width: 10,
        height: 20,
    };

    const KITTY: PreviewMode = PreviewMode::Strips {
        cell_size: CELL,
        protocol: GraphicsProtocol::Kitty,
    };

    fn measurements(width: u32, height: u32) -> VisualMeasurements {
        VisualMeasurements {
            viewport_width: width,
            content_width: width,
            content_height: height,
            captured_height: height,
            truncated: false,
            horizontal_overflow: false,
        }
    }

    fn session_scope(n: u128) -> PreviewScope {
        PreviewScope::Session(SessionReference {
            origin: Outlook::Local,
            session_id: SessionId::from_uuid(uuid::Uuid::from_u128(n)),
        })
    }

    fn visual_id(hex_digit: char) -> VisualId {
        VisualId::parse(&format!("vis_{}", hex_digit.to_string().repeat(32)))
            .expect("valid test visual id")
    }

    fn encoded_bytes(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(
            width,
            height,
            Rgba([40, 120, 200, 255]),
        ));
        let image = if format == ImageFormat::Jpeg {
            DynamicImage::ImageRgb8(image.to_rgb8())
        } else {
            image
        };
        let mut bytes = Cursor::new(Vec::new());
        image
            .write_to(&mut bytes, format)
            .expect("encode fixture image");
        bytes.into_inner()
    }

    #[test]
    fn visual_still_cells_respect_measurements_width_and_max_rows() {
        // 800x400 at 10x20 cell in 76 cols -> height cap (12 rows = 240 px) binds -> 48x12.
        assert_eq!(
            visual_still_cells(measurements(800, 400), 76, CELL),
            Some((48, 12))
        );
        // Narrow terminal (36 cols = 360 px) -> width cap binds -> 36x9.
        assert_eq!(
            visual_still_cells(measurements(800, 400), 36, CELL),
            Some((36, 9))
        );
        // Small visual (240x120) stays at natural size -> 24x6.
        assert_eq!(
            visual_still_cells(measurements(240, 120), 76, CELL),
            Some((24, 6))
        );
        // Zero available columns falls back to None.
        assert_eq!(visual_still_cells(measurements(800, 400), 0, CELL), None);
    }

    #[test]
    fn decode_admits_previewed_formats_and_rejects_others() {
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
        ] {
            let bytes = encoded_bytes(80, 40, format);
            let still = VisualStill::decode(&bytes).expect("admitted format decodes");
            assert_eq!((still.image.width(), still.image.height()), (80, 40));
        }

        // A BMP header, which some platforms' builds could decode, is refused
        // before any decoder reads it.
        let mut bmp = b"BM".to_vec();
        bmp.resize(64, 0);
        let refused = VisualStill::decode(&bmp).expect_err("BMP is refused");
        assert!(
            format!("{refused:#}").contains("not previewed"),
            "{refused:#}"
        );
        assert!(VisualStill::decode(b"not an image").is_err());
    }

    #[test]
    fn scope_change_and_preview_toggle_drop_in_flight_fetches_and_cached_stills() {
        let mut previews = VisualPreviews::default();
        let id = visual_id('1');
        previews.hold_for(session_scope(1), KITTY);

        assert_eq!(
            previews.presentation(&id, measurements(800, 400), 76),
            VisualPresentationState::Loading {
                columns: 48,
                rows: 12,
            }
        );

        previews.begin_frame();
        previews.want(&id, 48, 12);
        let (request, _, fetched_id) = previews.take_fetch().expect("requests still fetch");
        assert_eq!(fetched_id, id);
        assert!(previews.awaits(request));
        assert_eq!(previews.awaited(), [request].into());

        // Switching sessions abandons the fetch.
        previews.hold_for(session_scope(2), KITTY);
        assert!(!previews.awaits(request));
        assert!(previews.awaited().is_empty());

        // Stale answer for the abandoned request is ignored.
        previews.receive(
            request,
            VisualStill::from_image(DynamicImage::new_rgba8(800, 400)),
        );
        assert_eq!(
            previews.presentation(&id, measurements(800, 400), 76),
            VisualPresentationState::Loading {
                columns: 48,
                rows: 12,
            }
        );

        // Turning previews off switches presentation to TextOnly and suppresses fetches.
        previews.hold_for(session_scope(2), PreviewMode::Lines);
        assert_eq!(
            previews.presentation(&id, measurements(800, 400), 76),
            VisualPresentationState::TextOnly
        );
        previews.begin_frame();
        previews.want(&id, 48, 12);
        assert!(previews.take_fetch().is_none());
    }

    #[test]
    fn failed_fetch_records_readable_failure_state() {
        let mut previews = VisualPreviews::default();
        let id = visual_id('f');
        previews.hold_for(session_scope(1), KITTY);
        previews.begin_frame();
        previews.want(&id, 48, 12);
        let (request, _, _) = previews.take_fetch().expect("fetch requested");
        previews.receive_failure(request, &VisualStillFailure::NotFound);

        assert_eq!(
            previews.presentation(&id, measurements(800, 400), 76),
            VisualPresentationState::Failed {
                message: VisualStillFailure::NotFound.message().to_owned(),
            }
        );
    }

    #[test]
    fn ready_still_draws_only_when_wholly_in_viewport_and_uncovered_and_reencodes_on_resize() {
        let mut previews = VisualPreviews::default();
        let id = visual_id('d');
        previews.hold_for(session_scope(1), KITTY);
        previews.begin_frame();
        previews.want(&id, 24, 6);
        let (request, _, _) = previews.take_fetch().expect("fetch requested");
        previews.receive(
            request,
            VisualStill::from_image(DynamicImage::new_rgba8(240, 120)),
        );

        let viewport = Rect::new(0, 0, 80, 20);
        // Uncovered & wholly inside viewport -> draws Kitty placeholder marks.
        previews.begin_frame();
        previews.reserve(ReservedVisual {
            top: 2,
            left: 2,
            columns: 24,
            rows: 6,
            viewport,
            visual_id: id.clone(),
        });
        let mut buffer = Buffer::empty(viewport);
        previews.draw(&mut buffer, &[]);
        assert!(
            buffer[(2, 2)].symbol().contains('\u{10EEEE}'),
            "draws Kitty placeholder at top-left"
        );

        // Partly scrolled off the top -> leaves buffer blank.
        previews.begin_frame();
        previews.reserve(ReservedVisual {
            top: -1,
            left: 2,
            columns: 24,
            rows: 6,
            viewport,
            visual_id: id.clone(),
        });
        let mut clipped = Buffer::empty(viewport);
        previews.draw(&mut clipped, &[]);
        assert!(
            clipped
                .content()
                .iter()
                .all(|c| !c.skip && c.symbol() == " "),
            "partially scrolled visual draws nothing"
        );

        // Covered by an overlay -> leaves buffer blank.
        previews.begin_frame();
        previews.reserve(ReservedVisual {
            top: 2,
            left: 2,
            columns: 24,
            rows: 6,
            viewport,
            visual_id: id.clone(),
        });
        let mut covered = Buffer::empty(viewport);
        previews.draw(&mut covered, &[Rect::new(10, 4, 20, 6)]);
        assert!(
            covered
                .content()
                .iter()
                .all(|c| !c.skip && c.symbol() == " "),
            "covered visual draws nothing"
        );

        // Resized narrower (12x3) -> re-encodes from cached image without re-fetching.
        previews.begin_frame();
        previews.reserve(ReservedVisual {
            top: 2,
            left: 2,
            columns: 12,
            rows: 3,
            viewport,
            visual_id: id,
        });
        let mut resized = Buffer::empty(viewport);
        previews.draw(&mut resized, &[]);
        assert!(resized[(2, 2)].symbol().contains('\u{10EEEE}'));
        assert_eq!(resized[(2, 5)].symbol(), " ");
    }

    #[test]
    fn reconnect_clears_transient_failures_while_preserving_permanent_ones() {
        let mut previews = VisualPreviews::default();
        previews.hold_for(session_scope(1), KITTY);

        let transient_id = visual_id('a');
        let permanent_id = visual_id('b');
        let oversized_id = visual_id('c');

        previews.begin_frame();
        previews.want(&transient_id, 24, 6);
        previews.want(&permanent_id, 24, 6);
        previews.want(&oversized_id, 24, 6);

        let (req_a, _, _) = previews.take_fetch().expect("fetch a");
        let (req_b, _, _) = previews.take_fetch().expect("fetch b");
        let (req_c, _, _) = previews.take_fetch().expect("fetch c");

        previews.receive_failure(req_a, &VisualStillFailure::Unanswered);
        previews.receive_failure(req_b, &VisualStillFailure::NotFound);
        previews.receive_failure(req_c, &VisualStillFailure::TooLarge);

        assert!(matches!(
            previews.presentation(&transient_id, measurements(240, 120), 76),
            VisualPresentationState::Failed { .. }
        ));
        assert!(matches!(
            previews.presentation(&permanent_id, measurements(240, 120), 76),
            VisualPresentationState::Failed { .. }
        ));
        assert!(matches!(
            previews.presentation(&oversized_id, measurements(240, 120), 76),
            VisualPresentationState::Failed { ref message } if message.contains("25 MiB")
        ));

        let gen_before = previews.fingerprint();
        previews.clear_transient_failures();
        assert!(previews.fingerprint() > gen_before);

        // Transient failure returns to Loading and can be fetched again on reconnect.
        assert!(matches!(
            previews.presentation(&transient_id, measurements(240, 120), 76),
            VisualPresentationState::Loading { .. }
        ));
        previews.begin_frame();
        previews.want(&transient_id, 24, 6);
        previews.want(&permanent_id, 24, 6);
        let (retry_req, _, retry_id) = previews.take_fetch().expect("retries transient failure");
        assert_eq!(retry_id, transient_id);
        assert!(
            previews.take_fetch().is_none(),
            "permanent failures are not auto-retried"
        );

        let still = VisualStill::decode(&encoded_bytes(240, 120, ImageFormat::Png)).unwrap();
        previews.receive(retry_req, still);
        assert!(matches!(
            previews.presentation(&transient_id, measurements(240, 120), 76),
            VisualPresentationState::Ready { .. }
        ));
    }

    fn snapshot_with_visuals(entries: &[(&str, &str)]) -> SessionSnapshot {
        use shaman_protocol::{
            Activity, ActivityId, ActivityStatus, BROKER_SERVER_NAME, ExecutionDirectory,
            ModelAvailability, PUBLISH_VISUAL_TOOL, PublishVisualResult, Session, SessionRevision,
            SessionStatus, TranscriptItem, TurnId, Workspace,
        };
        let session_id = SessionId::new();
        let remote_root = if cfg!(windows) {
            PathBuf::from(r"Z:\remote-server\project")
        } else {
            PathBuf::from("/remote-server/project")
        };
        let turn_id = TurnId::new();
        let mut activities = Vec::new();
        let mut transcript = Vec::new();
        for &(id_str, title) in entries {
            let vid = VisualId::parse(id_str).expect("valid visual id");
            let published = PublishVisualResult {
                visual_id: vid.clone(),
                title: title.to_owned(),
                description: format!("Detailed interactive chart for {title}."),
                markdown_reference: vid.markdown_reference(title),
                measurements: measurements(760, 420),
                document_bytes: 1024,
                still_bytes: 2048,
                assets: Vec::new(),
            };
            let activity_id = ActivityId::new();
            activities.push(Activity::ToolCall {
                id: activity_id,
                turn_id,
                status: ActivityStatus::Completed,
                name: PUBLISH_VISUAL_TOOL.to_owned(),
                server: Some(BROKER_SERVER_NAME.to_owned()),
                input: "{}".to_owned(),
                input_truncated: false,
                output: serde_json::to_string(&published).expect("serialize visual"),
                output_truncated: false,
                omitted_parts: 0,
                read: None,
                pictures: Vec::new(),
                progress: None,
            });
            transcript.push(TranscriptItem::Activity { activity_id });
        }
        SessionSnapshot {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            title: "Remote visual session".to_owned(),
            title_pending: false,
            icon: None,
            session: Session {
                pending_move: None,
                checkout: None,
                context_fill: None,
                prompt_cache: None,
                id: session_id,
                execution_directory: ExecutionDirectory {
                    path: remote_root.clone(),
                },
                workspace: Workspace::directory(remote_root),
                agent_selection: None,
                agent_selection_availability: ModelAvailability::Available,
                approval_posture: None,
                status: SessionStatus::Idle,
                working_since: None,
                monitoring_since: None,
                parent: None,
                remote_parent: None,
            },
            revision: SessionRevision::INITIAL,
            prompts: Vec::new(),
            turns: Vec::new(),
            messages: Vec::new(),
            activities,
            transcript,
            subagent_interventions: Vec::new(),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            pending_approvals_revision: SessionRevision(0),
            watches: Vec::new(),
            waiting_on_subagents: None,
            current_model: None,
            subagent_usage: None,
            total_cost: None,
            own_cost: None,
            attachments: Vec::new(),
            queued_delegations: 0,
        }
    }

    #[test]
    fn tui_export_command_resolves_safe_viewing_device_paths_selectors_and_cancellation() {
        let local_dir = tempfile::tempdir().expect("local viewing dir");
        let id_1 = "vis_11111111111111111111111111111111";
        let id_2 = "vis_22222222222222222222222222222222";
        let snapshot = snapshot_with_visuals(&[(id_1, "CON"), (id_2, "Q4 / Revenue [Final]")]);
        let remote_session = SessionReference {
            origin: Outlook::Remote("studio".to_owned()),
            session_id: snapshot.session.id,
        };

        // Default selects latest visual and lands in viewing device's local dir with safe filename.
        let plan =
            plan_visual_export_command(&snapshot, remote_session.clone(), None, local_dir.path());
        assert_eq!(
            plan,
            ExportVisualPlan::Export {
                session: remote_session.clone(),
                visual_id: VisualId::parse(id_2).unwrap(),
                title: "Q4 / Revenue [Final]".to_owned(),
                destination: local_dir.path().join("q4-revenue-final.html"),
            }
        );

        // Selecting visual 1 sanitizes Windows reserved device name `CON` -> `visual.html`.
        let plan_1 = plan_visual_export_command(
            &snapshot,
            remote_session.clone(),
            Some("1"),
            local_dir.path(),
        );
        assert_eq!(
            plan_1,
            ExportVisualPlan::Export {
                session: remote_session.clone(),
                visual_id: VisualId::parse(id_1).unwrap(),
                title: "CON".to_owned(),
                destination: local_dir.path().join("visual.html"),
            }
        );

        // Writing atomically works and a second default export avoids clobbering the first.
        let saved = write_visual_export_atomically(
            &local_dir.path().join("q4-revenue-final.html"),
            b"<!DOCTYPE html>ok",
        )
        .expect("atomic write");
        assert_eq!(std::fs::read(&saved).expect("read"), b"<!DOCTYPE html>ok");

        let plan_next =
            plan_visual_export_command(&snapshot, remote_session.clone(), None, local_dir.path());
        assert_eq!(
            plan_next,
            ExportVisualPlan::Export {
                session: remote_session.clone(),
                visual_id: VisualId::parse(id_2).unwrap(),
                title: "Q4 / Revenue [Final]".to_owned(),
                destination: local_dir.path().join("q4-revenue-final-2.html"),
            }
        );

        // Explicit visual ID + subdirectory destination appends safe suggested filename.
        let sub = local_dir.path().join("exports");
        std::fs::create_dir_all(&sub).expect("create exports dir");
        let plan_dir = plan_visual_export_command(
            &snapshot,
            remote_session.clone(),
            Some(&format!("{id_2} exports")),
            local_dir.path(),
        );
        assert_eq!(
            plan_dir,
            ExportVisualPlan::Export {
                session: remote_session.clone(),
                visual_id: VisualId::parse(id_2).unwrap(),
                title: "Q4 / Revenue [Final]".to_owned(),
                destination: sub.join("q4-revenue-final.html"),
            }
        );

        // List & cancel commands work cleanly.
        assert!(matches!(
            plan_visual_export_command(&snapshot, remote_session.clone(), Some("list"), local_dir.path()),
            ExportVisualPlan::List(ref text) if text.contains("1. CON") && text.contains("2. Q4 / Revenue [Final]")
        ));
        assert_eq!(
            plan_visual_export_command(
                &snapshot,
                remote_session.clone(),
                Some("cancel"),
                local_dir.path()
            ),
            ExportVisualPlan::Cancel
        );

        // Out-of-range numeric index (e.g. `3` with only 2 visuals, or `0`) is refused cleanly
        // and never falls through to treating the number as a filename.
        assert!(matches!(
            plan_visual_export_command(
                &snapshot,
                remote_session.clone(),
                Some("3"),
                local_dir.path(),
            ),
            ExportVisualPlan::Refused(ref msg) if msg.contains("out of range")
        ));
        assert!(matches!(
            plan_visual_export_command(
                &snapshot,
                remote_session.clone(),
                Some("0"),
                local_dir.path(),
            ),
            ExportVisualPlan::Refused(ref msg) if msg.contains("out of range")
        ));

        // Explicit non-`.html` destination is refused cleanly.
        assert!(matches!(
            plan_visual_export_command(
                &snapshot,
                remote_session.clone(),
                Some("notes.txt"),
                local_dir.path(),
            ),
            ExportVisualPlan::Refused(ref msg) if msg.contains(".html")
        ));

        // Explicit destination pointing at an existing file is refused cleanly and never overwritten.
        assert!(matches!(
            plan_visual_export_command(
                &snapshot,
                remote_session.clone(),
                Some("q4-revenue-final.html"),
                local_dir.path(),
            ),
            ExportVisualPlan::Refused(ref msg) if msg.contains("overwrite")
        ));
        let overwrite_err = write_visual_export_atomically(
            &local_dir.path().join("q4-revenue-final.html"),
            b"<!DOCTYPE html>clobbered",
        )
        .expect_err("atomic export must refuse overwriting an existing file");
        assert!(overwrite_err.contains("overwrite"));
        assert_eq!(
            std::fs::read(&saved).expect("original file untouched"),
            b"<!DOCTYPE html>ok"
        );

        // Foreign visual ID is refused cleanly.
        assert!(matches!(
            plan_visual_export_command(
                &snapshot,
                remote_session.clone(),
                Some("vis_99999999999999999999999999999999"),
                local_dir.path(),
            ),
            ExportVisualPlan::Refused(ref msg) if msg.contains("is not in this session")
        ));

        // VisualExports tracks awaited requests and drops them on cancel or session switch.
        let mut tracker = VisualExports::default();
        tracker.set_base_dir(local_dir.path().to_path_buf());
        let req = tracker.begin(
            remote_session.clone(),
            VisualId::parse(id_2).unwrap(),
            "Q4".to_owned(),
            local_dir.path().join("out.html"),
        );
        assert_eq!(tracker.awaited(), [req].into());
        tracker.cancel_not_in(Some(&SessionReference::new(
            Outlook::Local,
            SessionId::new(),
        )));
        assert!(tracker.awaited().is_empty());
        assert!(tracker.take(req).is_none());
    }
}
