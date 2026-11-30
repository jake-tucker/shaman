//! File Change diffs: drawn inline under a File Change's row and in the Diff Sheet modal (spec E3).
//!
//! Each patch the Server kept is parsed into Rune's [`DiffState`] under the Session's Workspace so paths
//! read relative to it; any file whose patch passes the view's own caps ([`MAX_FILE_PATCH_BYTES`] per
//! file, [`MAX_FILE_CHANGE_PATCH_BYTES`] per File Change) is held back and shown as "Too large to show"
//! before Rune's diff view ever parses it.
//!
//! Inline under a File Change's row the diff is always unified and bounded in height so a long diff
//! scrolls inside the Transcript. In the Diff Sheet, which opens as a modal over the window, a side list
//! holds the Turn's work in order (File Changes, Commands, Tool Calls) and holds the keys on open; list
//! keys step through it, PageUp and PageDown scroll the pane on the right, Tab reaches the Unified /
//! Side by side switch, and Esc shuts the sheet.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rune::{El, Key, KeyEvent, ScrollSpec, Tx, col, el, icon, rich, row, text};
use rune_kit::diff::{DiffMode, DiffState, DiffView, FileDiff as RuneFileDiff};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, SegmentedControl,
    Spinner,
};
use shaman_client_model::changes::{FileChangeHistoryEntry, FileChangeMark};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::file_diffs::{
    COULD_NOT_LOAD_DIFF, DiffLayout, FileChangeDiffReading, FileDiffSlot, TOO_LARGE_TO_SHOW,
    TRY_AGAIN, remote_unreachable_diff,
};
use shaman_client_model::status::{StatusRole, WorkStanding};
use shaman_client_model::transcript::{
    ChangedPath, FoldStep, OUTPUT_TRUNCATED, Output, ShownRead, transcript_path,
};
use shaman_protocol::{Activity, ActivityId, ActivityStatus, FileDiffSummary, SessionReference};

use crate::chords::{bare_chord, format_chord, list_step, tooltip_with_chord};
use crate::theme::{self, Styles};
use crate::transcript;
use crate::window::Window;

/// The most patch text the view hands to Rune's diff parser for one file (256 KiB).
pub(crate) const MAX_FILE_PATCH_BYTES: usize = 256 * 1024;

/// The most patch text the view hands to Rune's diff parser for one File Change (1 MiB).
pub(crate) const MAX_FILE_CHANGE_PATCH_BYTES: usize = 1024 * 1024;

/// Maximum height of an inline diff block inside the Transcript, in points, so a long diff scrolls in
/// place rather than taking over the Transcript.
const INLINE_DIFF_MAX_H: f32 = 360.0;

/// Maximum height of a gated File Change's proposed diff inside an Approval panel, in points.
const APPROVAL_DIFF_MAX_H: f32 = 240.0;

/// Rune's `DiffView` structural row heights, in points, used to size an inline diff block snugly up to
/// [`INLINE_DIFF_MAX_H`].
const DIFF_HEADER_H: f32 = 44.0;
const DIFF_LINE_H: f32 = 20.0;
const DIFF_GAP_H: f32 = 32.0;
const DIFF_NOTE_H: f32 = 40.0;

/// Width of the Turn's activity side list in the Diff Sheet, in points.
const SIDE_LIST_WIDTH: f32 = 260.0;

/// Accessible label for the button that opens the Diff Sheet from a File Change row.
pub(crate) const OPEN_IN_DIFF_SHEET: &str = "Open in diff sheet";

/// Button text in the Diff Sheet header that closes the sheet and reveals the
/// selected Activity in the Transcript.
pub(crate) const SHOW_IN_TRANSCRIPT: &str = "Show in transcript";

/// Keys for the Diff Sheet modal and its interactive controls.
pub(crate) const DIFF_SHEET_KEY: &str = "diff-sheet";
pub(crate) const DIFF_SHEET_LIST_KEY: &str = "diff-sheet-list";
pub(crate) const DIFF_SHEET_LAYOUT_KEY: &str = "diff-sheet-layout";
pub(crate) const DIFF_SHEET_SHOW_IN_TRANSCRIPT_KEY: &str = "diff-sheet-show-in-transcript";
pub(crate) const DIFF_SHEET_CLOSE_KEY: &str = "diff-sheet-close";
pub(crate) const DIFF_SHEET_DIFF_KEY: &str = "diff-sheet-diff";
pub(crate) const DIFF_SHEET_SCROLL_KEY: &str = "diff-sheet-content-scroll";
pub(crate) const DIFF_SHEET_RETRY_KEY: &str = "diff-sheet-retry";

/// The key of the button beside a File Change's line that opens the Diff Sheet on it.
pub(crate) fn sheet_button_key(unit: &str) -> String {
    format!("{unit}-diff-sheet")
}

/// The key of a Turn activity's or file history entry's row in the Diff Sheet's side list.
pub(crate) fn side_item_key(activity_id: ActivityId) -> String {
    format!("diff-sheet-item-{activity_id}")
}

/// The key of the added/deleted mark on a file-history entry in the Diff Sheet's side list.
pub(crate) fn side_item_mark_key(activity_id: ActivityId) -> String {
    format!("diff-sheet-item-{activity_id}-mark")
}

/// A file whose patch was not handed to Rune's diff view because it exceeded the size cap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TooLargeFile {
    pub(crate) path: PathBuf,
    pub(crate) added: u32,
    pub(crate) removed: u32,
}

/// A File Change's diffs prepared for Rune's diff view: parsed files, any files held back as too
/// large, and any files whose change carries paths alone.
pub(crate) struct PreparedDiff {
    pub(crate) state: DiffState,
    pub(crate) too_large: Vec<TooLargeFile>,
    pub(crate) paths_only: Vec<ChangedPath>,
}

struct CachedInline {
    session: SessionReference,
    summary_revision: u32,
    version: u64,
    prepared: PreparedDiff,
}

struct CachedSheet {
    session: SessionReference,
    activity_id: ActivityId,
    file_filter: Option<PathBuf>,
    summary_revision: u32,
    version: u64,
    prepared: PreparedDiff,
}

/// Rune diff states held on [`Window`] for open inline File Changes, an open Approval's gated File
/// Change, and the Diff Sheet modal.
#[derive(Default)]
pub(crate) struct DiffViews {
    inline: HashMap<ActivityId, CachedInline>,
    approval: Option<CachedSheet>,
    sheet: Option<CachedSheet>,
    /// Empty fallback state so `DiffView` accessors never panic if a view reads a transient key.
    empty: DiffState,
}

impl DiffViews {
    /// Re-keys cached diff states in place when paired Remotes are renamed so scroll positions survive.
    pub(crate) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        for cached in self.inline.values_mut() {
            renames.apply_reference(&mut cached.session);
        }
        if let Some(cached) = &mut self.approval {
            renames.apply_reference(&mut cached.session);
        }
        if let Some(cached) = &mut self.sheet {
            renames.apply_reference(&mut cached.session);
        }
    }
}

/// Converts the model's [`DiffLayout`] into Rune's [`DiffMode`].
fn diff_mode(layout: DiffLayout) -> DiffMode {
    match layout {
        DiffLayout::Unified => DiffMode::Unified,
        DiffLayout::SideBySide => DiffMode::Split,
    }
}

/// Parses one unified patch with Rune's diff parser and relativizes its file paths against `workspace`.
pub(crate) fn parse_patch(patch: &str, workspace: &Path) -> Vec<RuneFileDiff> {
    let mut files = rune_kit::diff::parse(patch);
    if !workspace.as_os_str().is_empty() {
        for file in &mut files {
            if let Some(old) = &mut file.old_path {
                *old = transcript_path(Path::new(old.as_str()), workspace);
            }
            if let Some(new) = &mut file.new_path {
                *new = transcript_path(Path::new(new.as_str()), workspace);
            }
        }
    }
    files
}

/// Prepares `slots` for Rune's [`DiffView`], enforcing [`MAX_FILE_PATCH_BYTES`] per file and
/// [`MAX_FILE_CHANGE_PATCH_BYTES`] across the File Change before parsing any patch.
pub(crate) fn prepare_slots(
    slots: &[FileDiffSlot<'_>],
    workspace: &Path,
    mode: DiffMode,
) -> PreparedDiff {
    let mut files = Vec::new();
    let mut too_large = Vec::new();
    let mut paths_only = Vec::new();
    let mut total_bytes = 0usize;

    for slot in slots {
        match slot {
            FileDiffSlot::Kept { summary, patch, .. } => {
                if patch.len() <= MAX_FILE_PATCH_BYTES
                    && total_bytes.saturating_add(patch.len()) <= MAX_FILE_CHANGE_PATCH_BYTES
                {
                    total_bytes = total_bytes.saturating_add(patch.len());
                    files.extend(parse_patch(patch, workspace));
                } else {
                    too_large.push(TooLargeFile {
                        path: summary.path().to_path_buf(),
                        added: summary.added(),
                        removed: summary.removed(),
                    });
                }
            }
            FileDiffSlot::TooLarge { summary, .. } => {
                too_large.push(TooLargeFile {
                    path: summary.path().to_path_buf(),
                    added: summary.added(),
                    removed: summary.removed(),
                });
            }
            FileDiffSlot::PathsOnly { change, .. } => {
                paths_only.push(ChangedPath::of(change, workspace));
            }
        }
    }

    let mut state = DiffState::new(files);
    state.set_mode(mode);
    PreparedDiff {
        state,
        too_large,
        paths_only,
    }
}

/// Summary revision carried by a File Change Activity (0 when absent).
fn summary_revision(activity: &Activity) -> u32 {
    match activity {
        Activity::FileChange {
            diff_summary: Some(summary),
            ..
        } => summary.revision,
        _ => 0,
    }
}

/// Natural height of `state` in unified mode, clamped to `max_h` so a diff grows to fit short edits
/// and scrolls inside itself for long ones.
fn inline_height(state: &DiffState, max_h: f32) -> f32 {
    let mut height = 2.0; // top + bottom 1 pt border
    for (idx, file) in state.files().iter().enumerate() {
        height += DIFF_HEADER_H;
        if state.collapsed(idx) {
            continue;
        }
        if file.hunks.is_empty() {
            height += DIFF_NOTE_H;
            continue;
        }
        if let Some(first) = file.hunks.first()
            && (first.old_start > 1 || first.new_start > 1)
        {
            height += DIFF_GAP_H;
        }
        for (h_idx, hunk) in file.hunks.iter().enumerate() {
            if h_idx > 0 {
                height += DIFF_GAP_H;
            }
            height += hunk.lines.len() as f32 * DIFF_LINE_H;
        }
    }
    height.clamp(DIFF_HEADER_H + 2.0, max_h)
}

/// Synchronises [`Window::diffs`] with the open Session's loaded inline File Changes, gated Approval
/// File Change, and Diff Sheet. Returns `true` if any cached `DiffState` was added, replaced, removed,
/// or changed layout mode.
pub(crate) fn sync(window: &mut Window) -> bool {
    let Some(session) = window.model.open().reference().cloned() else {
        let changed = !window.diffs.inline.is_empty()
            || window.diffs.approval.is_some()
            || window.diffs.sheet.is_some();
        window.diffs.inline.clear();
        window.diffs.approval = None;
        window.diffs.sheet = None;
        return changed;
    };
    let Some(snapshot) = window.model.open().snapshot() else {
        let changed = !window.diffs.inline.is_empty()
            || window.diffs.approval.is_some()
            || window.diffs.sheet.is_some();
        window.diffs.inline.clear();
        window.diffs.approval = None;
        window.diffs.sheet = None;
        return changed;
    };
    let workspace = snapshot.session.execution_directory.path.clone();

    let mut changed = false;
    let mut open_inline = Vec::new();
    for activity in &snapshot.activities {
        if matches!(activity, Activity::FileChange { .. })
            && window.model.file_change_can_open(activity)
            && window.model.fold_step(activity) == FoldStep::Expanded
        {
            open_inline.push(activity.id());
        }
    }

    let before_inline = window.diffs.inline.len();
    window
        .diffs
        .inline
        .retain(|id, entry| entry.session == session && open_inline.contains(id));
    if window.diffs.inline.len() != before_inline {
        changed = true;
    }

    for activity_id in open_inline {
        let Some(activity) = window
            .model
            .open()
            .snapshot()
            .and_then(|s| s.activities.iter().find(|a| a.id() == activity_id))
        else {
            continue;
        };
        let summary_rev = summary_revision(activity);
        let version = window.model.file_change_diff_version(activity_id);
        let reading = window.model.file_change_diff_reading(activity);
        match reading {
            FileChangeDiffReading::Ready(slots) => {
                let fresh = window.diffs.inline.get(&activity_id).is_some_and(|entry| {
                    entry.session == session
                        && entry.summary_revision == summary_rev
                        && entry.version == version
                });
                if !fresh {
                    let prepared = prepare_slots(&slots, &workspace, DiffMode::Unified);
                    window.diffs.inline.insert(
                        activity_id,
                        CachedInline {
                            session: session.clone(),
                            summary_revision: summary_rev,
                            version,
                            prepared,
                        },
                    );
                    changed = true;
                }
            }
            _ => {
                if window.diffs.inline.remove(&activity_id).is_some() {
                    changed = true;
                }
            }
        }
    }

    match window.model.open_approval_gated_file_change() {
        None => {
            if window.diffs.approval.take().is_some() {
                changed = true;
            }
        }
        Some(gated) => {
            let activity_id = gated.id();
            let summary_rev = summary_revision(gated);
            let version = window.model.file_change_diff_version(activity_id);
            let reading = window.model.file_change_diff_reading(gated);
            match reading {
                FileChangeDiffReading::Ready(slots) => {
                    let fresh = window.diffs.approval.as_ref().is_some_and(|entry| {
                        entry.session == session
                            && entry.activity_id == activity_id
                            && entry.summary_revision == summary_rev
                            && entry.version == version
                    });
                    if !fresh {
                        let prepared = prepare_slots(&slots, &workspace, DiffMode::Unified);
                        window.diffs.approval = Some(CachedSheet {
                            session: session.clone(),
                            activity_id,
                            file_filter: None,
                            summary_revision: summary_rev,
                            version,
                            prepared,
                        });
                        changed = true;
                    }
                }
                _ => {
                    if window.diffs.approval.take().is_some() {
                        changed = true;
                    }
                }
            }
        }
    }

    match window.model.diff_sheet().cloned() {
        None => {
            if window.diffs.sheet.take().is_some() {
                changed = true;
            }
        }
        Some(sheet) => {
            let activity_id = sheet.selected;
            let mode = diff_mode(sheet.layout);
            let version = window.model.file_change_diff_version(activity_id);
            let selected = window.model.diff_sheet_selected();
            let summary_rev = selected.map_or(0, summary_revision);
            let file_filter = window
                .model
                .diff_sheet_selected_history_entry()
                .map(|entry| entry.path_in_activity);
            let reading = selected.map(|activity| match file_filter.as_deref() {
                Some(path) => window
                    .model
                    .file_change_diff_reading_for_file(activity, path),
                None => window.model.file_change_diff_reading(activity),
            });
            match reading {
                Some(FileChangeDiffReading::Ready(slots)) => {
                    let fresh = window.diffs.sheet.as_ref().is_some_and(|entry| {
                        entry.session == session
                            && entry.activity_id == activity_id
                            && entry.file_filter == file_filter
                            && entry.summary_revision == summary_rev
                            && entry.version == version
                    });
                    if !fresh {
                        let prepared = prepare_slots(&slots, &workspace, mode);
                        window.diffs.sheet = Some(CachedSheet {
                            session,
                            activity_id,
                            file_filter,
                            summary_revision: summary_rev,
                            version,
                            prepared,
                        });
                        changed = true;
                    } else if let Some(entry) = window.diffs.sheet.as_mut()
                        && entry.prepared.state.mode() != mode
                    {
                        entry.prepared.state.set_mode(mode);
                        changed = true;
                    }
                }
                _ => {
                    if window.diffs.sheet.take().is_some() {
                        changed = true;
                    }
                }
            }
        }
    }

    changed
}

/// Draws a File Change's diff inline under its row in the Transcript, always in unified mode and bounded
/// in height.
pub(crate) fn inline_view(
    window: &Window,
    key: &str,
    activity: &Activity,
    workspace: &Path,
    k: &Kit,
) -> Option<El> {
    let activity_id = activity.id();
    let reading = window.model.file_change_diff_reading(activity);
    match reading {
        FileChangeDiffReading::NoDiff => None,
        FileChangeDiffReading::Loading => Some(loading_card(format!("{key}-diff-loading"), k)),
        FileChangeDiffReading::Unreachable { remote } => Some(unreachable_card(
            format!("{key}-diff-unreachable"),
            remote,
            k,
        )),
        FileChangeDiffReading::Failed => Some(failed_card(
            format!("{key}-diff-failed"),
            format!("{key}-diff-retry"),
            activity_id,
            k,
        )),
        FileChangeDiffReading::Ready(slots) => {
            let status = activity.status().unwrap_or(ActivityStatus::Completed);
            let mut body = col().w_full().min_w(0.0).gap(6.0);
            if let Some(entry) = window.diffs.inline.get(&activity_id) {
                if !entry.prepared.state.files().is_empty() {
                    let height = inline_height(&entry.prepared.state, INLINE_DIFF_MAX_H);
                    let diff_el = DiffView::new(
                        move |w: &Window| w.inline_diff_state(activity_id),
                        move |w: &mut Window| w.inline_diff_state_mut(activity_id),
                    )
                    .key(format!("{key}-diff"))
                    .scroll_bar(true)
                    .build(window, k);
                    body = body.child(
                        col()
                            .w_full()
                            .min_w(0.0)
                            .h(height)
                            .radius(k.radius.md)
                            .fill(k.c.layer_01)
                            .border(1.0, k.c.border_muted)
                            .child(diff_el),
                    );
                }
                body = append_non_diff_slots(
                    body,
                    key,
                    &entry.prepared.too_large,
                    &entry.prepared.paths_only,
                    status,
                    workspace,
                    k,
                );
            } else {
                // Before sync runs on a fresh state, still show any known too-large or paths-only files cleanly.
                let (too_large, paths_only) = fallback_non_diff_slots(&slots, workspace);
                body =
                    append_non_diff_slots(body, key, &too_large, &paths_only, status, workspace, k);
            }
            Some(body)
        }
    }
}

/// Draws a gated File Change's proposed diff inside an Approval panel, unified and bounded in height.
pub(crate) fn approval_diff_view(
    window: &Window,
    activity: &Activity,
    workspace: &Path,
    k: &Kit,
) -> Option<El> {
    use crate::approval::{
        APPROVAL_DIFF_FAILED_KEY, APPROVAL_DIFF_KEY, APPROVAL_DIFF_LOADING_KEY,
        APPROVAL_DIFF_RETRY_KEY, APPROVAL_DIFF_UNREACHABLE_KEY,
    };
    let activity_id = activity.id();
    let reading = window.model.file_change_diff_reading(activity);
    match reading {
        FileChangeDiffReading::NoDiff => None,
        FileChangeDiffReading::Loading => Some(loading_card(APPROVAL_DIFF_LOADING_KEY, k)),
        FileChangeDiffReading::Unreachable { remote } => {
            Some(unreachable_card(APPROVAL_DIFF_UNREACHABLE_KEY, remote, k))
        }
        FileChangeDiffReading::Failed => Some(failed_card(
            APPROVAL_DIFF_FAILED_KEY,
            APPROVAL_DIFF_RETRY_KEY,
            activity_id,
            k,
        )),
        FileChangeDiffReading::Ready(slots) => {
            let status = activity.status().unwrap_or(ActivityStatus::Active);
            let mut body = col().w_full().min_w(0.0).gap(6.0);
            if let Some(entry) = window
                .diffs
                .approval
                .as_ref()
                .filter(|entry| entry.activity_id == activity_id)
            {
                if !entry.prepared.state.files().is_empty() {
                    let height = inline_height(&entry.prepared.state, APPROVAL_DIFF_MAX_H);
                    let diff_el =
                        DiffView::new(Window::approval_diff_state, Window::approval_diff_state_mut)
                            .key(APPROVAL_DIFF_KEY)
                            .scroll_bar(true)
                            .build(window, k);
                    body = body.child(
                        col()
                            .w_full()
                            .min_w(0.0)
                            .h(height)
                            .radius(k.radius.md)
                            .fill(k.c.bg_base)
                            .border(1.0, k.c.border_muted)
                            .child(diff_el),
                    );
                }
                body = append_non_diff_slots(
                    body,
                    APPROVAL_DIFF_KEY,
                    &entry.prepared.too_large,
                    &entry.prepared.paths_only,
                    status,
                    workspace,
                    k,
                );
            } else {
                let (too_large, paths_only) = fallback_non_diff_slots(&slots, workspace);
                body = append_non_diff_slots(
                    body,
                    APPROVAL_DIFF_KEY,
                    &too_large,
                    &paths_only,
                    status,
                    workspace,
                    k,
                );
            }
            Some(body)
        }
    }
}

/// The Diff Sheet modal, pushed into `layer` when open over the window.
pub(crate) fn view(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    let Some(sheet) = window.model.diff_sheet() else {
        return;
    };
    let Some(snapshot) = window.model.open().snapshot() else {
        return;
    };
    let k = &styles.kit;
    let c = &k.c;
    let workspace = &snapshot.session.execution_directory.path;
    let file_entry = window.model.diff_sheet_file_entry();
    let selected = window.model.diff_sheet_selected();

    let title = if let Some(entry) = &file_entry {
        entry.shown_path.clone()
    } else {
        selected
            .map(|activity| transcript::activity_line(activity, workspace))
            .filter(|line| !line.is_empty())
            .unwrap_or_else(|| "Diff sheet".to_owned())
    };

    let layout_index = match sheet.layout {
        DiffLayout::Unified => 0,
        DiffLayout::SideBySide => 1,
    };
    let layout_switch = SegmentedControl::new(&["Unified", "Side by side"], Some(layout_index))
        .label("Diff layout")
        .fit()
        .on_pick(|window: &mut Window, index, _tx| {
            let layout = if index == 0 {
                DiffLayout::Unified
            } else {
                DiffLayout::SideBySide
            };
            window.set_diff_sheet_layout(layout);
        })
        .build(k)
        .key(DIFF_SHEET_LAYOUT_KEY);

    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let dismiss_button = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close diff sheet")
        .on_press(Window::close_diff_sheet)
        .build(k)
        .key(DIFF_SHEET_CLOSE_KEY)
        .help(tooltip_with_chord("Close diff sheet", &esc_hint))
        .shortcut_hint(esc_hint);

    let mut header = row()
        .key("diff-sheet-header")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text(title)
                .key("diff-sheet-title")
                .font(k.ty.ui_medium)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(layout_switch);
    if let Some(activity) = selected {
        let activity_id = activity.id();
        header = header.child(
            Button::new(SHOW_IN_TRANSCRIPT)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
                    window.reveal_activity_in_transcript(activity_id, tx);
                })
                .build(k)
                .key(DIFF_SHEET_SHOW_IN_TRANSCRIPT_KEY),
        );
    }
    let header = header.child(dismiss_button);

    let file_filter = file_entry.as_ref().and_then(|entry| {
        entry
            .history
            .iter()
            .find(|item| item.activity_id == sheet.selected)
            .map(|item| item.path_in_activity.as_path())
    });
    let side = if let Some(entry) = &file_entry {
        file_history_side_list_view(
            &entry.history,
            sheet.selected,
            window.session_clock.now().0,
            k,
        )
    } else {
        let side_list = window.model.diff_sheet_side_list();
        side_list_view(&side_list, sheet.selected, workspace, k)
    };
    let (content, has_diff_view) = content_pane(window, selected, file_filter, workspace, styles);

    let body = row()
        .key("diff-sheet-body")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(side)
        .child(content);

    let panel = k
        .elevate(
            col()
                .key(DIFF_SHEET_KEY)
                .role("dialog")
                .label("Diff sheet")
                .w_full()
                .h_full()
                .max_w(1160.0)
                .max_h(760.0)
                .min_w(0.0)
                .min_h(0.0)
                .radius(k.radius.xl)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(header)
                .child(body)
                .token_motion(k.motion.overlay),
            &k.elevation.overlay,
        )
        .modal(true, Window::close_diff_sheet)
        .modal_click_outside(true)
        .on_key_preview(move |_window: &mut Window, event: &KeyEvent, tx: &mut Tx| {
            let dir = match event.key {
                Key::PageUp => Some(-1),
                Key::PageDown => Some(1),
                _ => None,
            };
            let Some(dir) = dir else {
                return false;
            };
            if has_diff_view {
                tx.scroll_page(
                    format!("{DIFF_SHEET_DIFF_KEY}/scroll-scroll-area/scroll"),
                    dir,
                );
            } else {
                tx.scroll_page(DIFF_SHEET_SCROLL_KEY, dir);
            }
            true
        });

    layer.push(
        el().key("diff-sheet-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .token_motion(k.motion.overlay)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("diff-sheet-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(panel),
    );
}

/// The Turn's activity list on the left of the Diff Sheet: holds focus on open, steps on ArrowUp/ArrowDown
/// (and Ctrl+N/Ctrl+P on macOS).
fn side_list_view(activities: &[&Activity], selected: ActivityId, workspace: &Path, k: &Kit) -> El {
    let c = &k.c;
    let mut items = col().w_full().min_w(0.0).gap(2.0).padding(8.0);
    for activity in activities {
        let id = activity.id();
        let active = id == selected;
        let line = transcript::activity_line(activity, workspace);
        let tint = match WorkStanding::of_activity(activity) {
            None | Some(WorkStanding::Done) => c.icon_muted,
            Some(standing) => theme::role(k, standing.role()),
        };
        let mut entry = row()
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(k.radius.sm)
            .child(crate::icons::glyph(
                transcript::kind_glyph(activity),
                13.0,
                tint,
            ))
            .child(
                text(line.clone())
                    .font(if active {
                        k.ty.small_medium
                    } else {
                        k.ty.small
                    })
                    .color(if active { c.text_base } else { c.text_muted })
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        if let Activity::FileChange {
            diff_summary: Some(summary),
            ..
        } = activity
        {
            let added: u32 = summary.files.iter().map(FileDiffSummary::added).sum();
            let removed: u32 = summary.files.iter().map(FileDiffSummary::removed).sum();
            if added > 0 || removed > 0 {
                entry = entry.child(diff_counts(added, removed, k));
            }
        }
        if active {
            entry = entry.fill(c.layer_02);
        }
        let item = k
            .interactive(entry)
            .key(side_item_key(id))
            .role("option")
            .label(line)
            .focus_selected(active)
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window| window.select_diff_sheet_activity(id));
        items = items.child(item);
    }

    col()
        .key(DIFF_SHEET_LIST_KEY)
        .role("listbox")
        .label("Turn activities")
        .focusable(true)
        .autofocus()
        .w(SIDE_LIST_WIDTH)
        .h_full()
        .min_h(0.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base)
        .scroll(ScrollSpec::default())
        .on_key(|window: &mut Window, event: &KeyEvent, tx: &mut Tx| {
            let Some(step) = list_step(window.platform, event) else {
                return false;
            };
            window.step_diff_sheet(step.delta() as i32);
            if let Some(sheet) = window.model.diff_sheet() {
                tx.scroll_into_view_in(DIFF_SHEET_LIST_KEY, side_item_key(sheet.selected));
            }
            true
        })
        .child(items)
}

/// The added/deleted mark drawn in the theme's `success` and `danger` roles,
/// shared by the Changes Section and the Diff Sheet's file history.
pub(crate) fn file_mark_badge(mark: FileChangeMark, key: String, k: &Kit) -> El {
    let (glyph, fg, bg) = match mark {
        FileChangeMark::Added => ("A", k.c.success.fg, k.c.success.bg),
        FileChangeMark::Deleted => ("D", k.c.danger.fg, k.c.danger.bg),
    };
    row()
        .px(4.0)
        .radius(k.radius.xs)
        .fill(bg)
        .center()
        .a11y_hidden()
        .child(text(glyph).key(key).font(k.ty.mono).color(fg))
}

/// The file's history on the left of the Diff Sheet when opened from the Changes
/// Section: every made File Change that touched the file, newest first, reading
/// what it did, its counts for this file, and the compact time since.
fn file_history_side_list_view(
    history: &[FileChangeHistoryEntry],
    selected: ActivityId,
    now: u64,
    k: &Kit,
) -> El {
    let c = &k.c;
    let mut items = col().w_full().min_w(0.0).gap(2.0).padding(8.0);
    for item in history {
        let id = item.activity_id;
        let active = id == selected;
        let mut entry = row()
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(k.radius.sm);
        if let Some(mark) = item.mark() {
            entry = entry.child(file_mark_badge(mark, side_item_mark_key(id), k));
        }
        entry = entry.child(
            text(item.action())
                .font(if active {
                    k.ty.small_medium
                } else {
                    k.ty.small
                })
                .color(if active { c.text_base } else { c.text_muted })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
        if let Some(counts) = item.counts
            && counts.is_nonzero()
        {
            entry = entry.child(diff_counts(counts.added, counts.removed, k));
        }
        if let Some(age) = item.compact_time(now) {
            entry = entry.child(text(age).font(k.ty.small).color(c.text_faint));
        }
        if active {
            entry = entry.fill(c.layer_02);
        }
        let option = k
            .interactive(entry)
            .key(side_item_key(id))
            .role("option")
            .label(item.spoken(now))
            .focus_selected(active)
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window| window.select_diff_sheet_activity(id));
        items = items.child(option);
    }

    col()
        .key(DIFF_SHEET_LIST_KEY)
        .role("listbox")
        .label("File history")
        .focusable(true)
        .autofocus()
        .w(SIDE_LIST_WIDTH)
        .h_full()
        .min_h(0.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base)
        .scroll(ScrollSpec::default())
        .on_key(|window: &mut Window, event: &KeyEvent, tx: &mut Tx| {
            let Some(step) = list_step(window.platform, event) else {
                return false;
            };
            window.step_diff_sheet(step.delta() as i32);
            if let Some(sheet) = window.model.diff_sheet() {
                tx.scroll_into_view_in(DIFF_SHEET_LIST_KEY, side_item_key(sheet.selected));
            }
            true
        })
        .child(items)
}

/// The content pane on the right of the Diff Sheet, returning the element and whether it holds a live
/// [`DiffView`] (for `PageUp`/`PageDown` scroll targeting).
fn content_pane(
    window: &Window,
    selected: Option<&Activity>,
    file_filter: Option<&Path>,
    workspace: &Path,
    styles: &Styles,
) -> (El, bool) {
    let k = &styles.kit;
    let c = &k.c;
    let pane = col()
        .key("diff-sheet-content")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(c.bg_base);

    let Some(activity) = selected else {
        return (
            pane.center()
                .child(text("Nothing selected").font(k.ty.body).color(c.text_muted)),
            false,
        );
    };

    match activity {
        Activity::FileChange {
            status, changes, ..
        } => file_change_pane(
            window,
            pane,
            activity,
            file_filter,
            *status,
            changes,
            workspace,
            k,
        ),
        Activity::Command {
            output,
            output_truncated,
            ..
        } => {
            if let Some(read) = ShownRead::of(activity) {
                return (file_read_pane(pane, &read, styles), false);
            }
            let shown = Output {
                output,
                tail: None,
                truncated: *output_truncated,
            }
            .shown();
            let (content, spans) = transcript::painted_styles(&shown.lines, styles);
            let mut body = col()
                .key(DIFF_SHEET_SCROLL_KEY)
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .padding(16.0)
                .gap(8.0)
                .scroll(ScrollSpec::default())
                .child(
                    rich(content, spans)
                        .key("diff-sheet-command-output")
                        .font(k.ty.mono)
                        .color(c.text_muted)
                        .selectable(true),
                );
            if *output_truncated {
                body = body.child(text(OUTPUT_TRUNCATED).font(k.ty.small).color(c.text_faint));
            }
            (pane.child(body), false)
        }
        Activity::ToolCall {
            input,
            output,
            output_truncated,
            ..
        } => {
            if let Some(read) = ShownRead::of(activity) {
                return (file_read_pane(pane, &read, styles), false);
            }
            let mut body = col()
                .key(DIFF_SHEET_SCROLL_KEY)
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .padding(16.0)
                .gap(12.0)
                .scroll(ScrollSpec::default());
            if !input.trim().is_empty() {
                body = body.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .gap(4.0)
                        .child(text("Input").font(k.ty.small_medium).color(c.text_muted))
                        .child(
                            text(input.clone())
                                .key("diff-sheet-tool-input")
                                .font(k.ty.mono)
                                .color(c.text_base)
                                .selectable(true)
                                .wrap(),
                        ),
                );
            }
            if !output.trim().is_empty() {
                body = body.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .gap(4.0)
                        .child(text("Output").font(k.ty.small_medium).color(c.text_muted))
                        .child(
                            text(output.clone())
                                .key("diff-sheet-tool-output")
                                .font(k.ty.mono)
                                .color(c.text_muted)
                                .selectable(true)
                                .wrap(),
                        ),
                );
            }
            if *output_truncated {
                body = body.child(text(OUTPUT_TRUNCATED).font(k.ty.small).color(c.text_faint));
            }
            (pane.child(body), false)
        }
        other => {
            let line = transcript::activity_line(other, workspace);
            (
                pane.padding(16.0).child(
                    text(line)
                        .font(k.ty.body)
                        .color(c.text_muted)
                        .selectable(true)
                        .wrap(),
                ),
                false,
            )
        }
    }
}

/// Renders a File Change in the Diff Sheet's content pane.
#[allow(clippy::too_many_arguments)]
fn file_change_pane(
    window: &Window,
    pane: El,
    activity: &Activity,
    file_filter: Option<&Path>,
    status: ActivityStatus,
    changes: &[shaman_protocol::FileChange],
    workspace: &Path,
    k: &Kit,
) -> (El, bool) {
    let activity_id = activity.id();
    let reading = match file_filter {
        Some(path) => window
            .model
            .file_change_diff_reading_for_file(activity, path),
        None => window.model.file_change_diff_reading(activity),
    };
    match reading {
        FileChangeDiffReading::Loading => (
            pane.center()
                .padding(24.0)
                .child(loading_card("diff-sheet-loading", k)),
            false,
        ),
        FileChangeDiffReading::Unreachable { remote } => (
            pane.center().padding(24.0).child(unreachable_card(
                "diff-sheet-unreachable",
                remote,
                k,
            )),
            false,
        ),
        FileChangeDiffReading::Failed => (
            pane.center().padding(24.0).child(failed_card(
                "diff-sheet-failed",
                DIFF_SHEET_RETRY_KEY,
                activity_id,
                k,
            )),
            false,
        ),
        FileChangeDiffReading::NoDiff => {
            let mut body = col()
                .key(DIFF_SHEET_SCROLL_KEY)
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .padding(16.0)
                .gap(8.0)
                .scroll(ScrollSpec::default())
                .child(
                    text("No diff was kept for this change.")
                        .key("diff-sheet-no-diff")
                        .font(k.ty.body)
                        .color(k.c.text_muted),
                );
            for change in changes {
                let matches_filter = file_filter.is_none_or(|target| match change {
                    shaman_protocol::FileChange::Add { path }
                    | shaman_protocol::FileChange::Delete { path } => path == target,
                    shaman_protocol::FileChange::Update { path, moved_to } => {
                        path == target || moved_to.as_deref() == Some(target)
                    }
                    shaman_protocol::FileChange::Unknown => false,
                });
                if matches_filter {
                    let path = ChangedPath::of(change, workspace);
                    body = body.child(transcript::changed_path(&path, status, k));
                }
            }
            (pane.child(body), false)
        }
        FileChangeDiffReading::Ready(slots) => {
            let has_diff_files = window
                .diffs
                .sheet
                .as_ref()
                .is_some_and(|entry| !entry.prepared.state.files().is_empty());
            if has_diff_files {
                let diff_el = DiffView::new(Window::sheet_diff_state, Window::sheet_diff_state_mut)
                    .key(DIFF_SHEET_DIFF_KEY)
                    .scroll_bar(true)
                    .build(window, k);
                let mut content = pane.child(
                    col()
                        .w_full()
                        .grow(1.0)
                        .min_w(0.0)
                        .min_h(0.0)
                        .child(diff_el),
                );
                if let Some(entry) = window.diffs.sheet.as_ref()
                    && (!entry.prepared.too_large.is_empty()
                        || !entry.prepared.paths_only.is_empty())
                {
                    let extra = append_non_diff_slots(
                        col().w_full().min_w(0.0).padding(12.0).gap(6.0),
                        "diff-sheet",
                        &entry.prepared.too_large,
                        &entry.prepared.paths_only,
                        status,
                        workspace,
                        k,
                    );
                    content = content.child(extra);
                }
                (content, true)
            } else {
                let body = col()
                    .key(DIFF_SHEET_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_w(0.0)
                    .min_h(0.0)
                    .padding(16.0)
                    .gap(8.0)
                    .scroll(ScrollSpec::default());
                let body = if let Some(entry) = window.diffs.sheet.as_ref() {
                    append_non_diff_slots(
                        body,
                        "diff-sheet",
                        &entry.prepared.too_large,
                        &entry.prepared.paths_only,
                        status,
                        workspace,
                        k,
                    )
                } else {
                    let (too_large, paths_only) = fallback_non_diff_slots(&slots, workspace);
                    append_non_diff_slots(
                        body,
                        "diff-sheet",
                        &too_large,
                        &paths_only,
                        status,
                        workspace,
                        k,
                    )
                };
                (pane.child(body), false)
            }
        }
    }
}

/// Renders a file-reading Command or Tool Call inside the Diff Sheet's content pane.
fn file_read_pane(pane: El, read: &ShownRead<'_>, styles: &Styles) -> El {
    let k = &styles.kit;
    let c = &k.c;
    let (content, spans) = transcript::highlighted_styles(read, styles);
    let mut lines = row().w_full().min_w(0.0).gap(12.0);
    if let Some(gutter) = read.gutter() {
        lines = lines.child(text(gutter).font(k.ty.mono).color(c.text_faint).nowrap());
    }
    lines = lines.child(
        rich(content, spans)
            .key("diff-sheet-file-read")
            .font(k.ty.mono)
            .color(c.text_base)
            .nowrap()
            .selectable(true),
    );
    let mut body = col()
        .key(DIFF_SHEET_SCROLL_KEY)
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(8.0)
        .scroll(ScrollSpec::default())
        .child(lines);
    if read.truncated {
        body = body.child(text(OUTPUT_TRUNCATED).font(k.ty.small).color(c.text_faint));
    }
    pane.child(body)
}

/// Added and removed line counts (`+added −removed`) drawn beside a File Change.
pub(crate) fn diff_counts(added: u32, removed: u32, k: &Kit) -> El {
    let mut counts = row().gap(4.0).center_y();
    if added > 0 {
        counts = counts.child(
            text(format!("+{added}"))
                .font(k.ty.mono)
                .color(theme::role(k, StatusRole::Success)),
        );
    }
    if removed > 0 {
        counts = counts.child(
            text(format!("-{removed}"))
                .font(k.ty.mono)
                .color(theme::role(k, StatusRole::Error)),
        );
    }
    counts
}

/// Appends cards for too-large files and path-only rows for files without a diff into `container`.
fn append_non_diff_slots(
    mut container: El,
    key_prefix: &str,
    too_large: &[TooLargeFile],
    paths_only: &[ChangedPath],
    status: ActivityStatus,
    workspace: &Path,
    k: &Kit,
) -> El {
    for (idx, file) in too_large.iter().enumerate() {
        container = container.child(too_large_card(
            format!("{key_prefix}-too-large-{idx}"),
            file,
            workspace,
            k,
        ));
    }
    if !paths_only.is_empty() {
        let mut paths = col()
            .key(format!("{key_prefix}-paths-only"))
            .w_full()
            .min_w(0.0)
            .gap(2.0);
        for path in paths_only {
            paths = paths.child(transcript::changed_path(path, status, k));
        }
        container = container.child(paths);
    }
    container
}

/// Extracts too-large and paths-only entries directly from `slots` before `sync` has populated a
/// [`PreparedDiff`] cache entry.
fn fallback_non_diff_slots(
    slots: &[FileDiffSlot<'_>],
    workspace: &Path,
) -> (Vec<TooLargeFile>, Vec<ChangedPath>) {
    let mut too_large = Vec::new();
    let mut paths_only = Vec::new();
    for slot in slots {
        match slot {
            FileDiffSlot::TooLarge { summary, .. } => too_large.push(TooLargeFile {
                path: summary.path().to_path_buf(),
                added: summary.added(),
                removed: summary.removed(),
            }),
            FileDiffSlot::PathsOnly { change, .. } => {
                paths_only.push(ChangedPath::of(change, workspace));
            }
            FileDiffSlot::Kept { .. } => {}
        }
    }
    (too_large, paths_only)
}

/// Card for a file whose patch was not kept or exceeded the view's size cap.
fn too_large_card(key: impl Into<String>, file: &TooLargeFile, workspace: &Path, k: &Kit) -> El {
    let c = &k.c;
    let shown_path = transcript_path(&file.path, workspace);
    let mut card = row()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(10.0)
        .center_y()
        .radius(k.radius.md)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .role("group")
        .label(format!("{shown_path}, {TOO_LARGE_TO_SHOW}"))
        .child(
            text(shown_path)
                .font(k.ty.mono)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if file.added > 0 || file.removed > 0 {
        card = card.child(diff_counts(file.added, file.removed, k));
    }
    card.child(text(TOO_LARGE_TO_SHOW).font(k.ty.small).color(c.text_muted))
}

/// Card shown while a File Change's diffs are being fetched from the Server.
fn loading_card(key: impl Into<String>, k: &Kit) -> El {
    row()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .center_y()
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .role("status")
        .label("Loading diff")
        .child(Spinner::new().size(12.0).color(k.c.icon_muted).build(k))
        .child(text("Loading diff").font(k.ty.small).color(k.c.text_muted))
}

/// Card shown when the open Session's Remote is unreachable.
fn unreachable_card(key: impl Into<String>, remote: &str, k: &Kit) -> El {
    let said = remote_unreachable_diff(remote);
    row()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(10.0)
        .center_y()
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .role("status")
        .label(said.clone())
        .child(
            text(said)
                .font(k.ty.small)
                .color(k.c.text_muted)
                .selectable(true)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
}

/// Card shown when fetching a File Change's diffs failed for any reason other than an Unreachable Remote.
fn failed_card(
    key: impl Into<String>,
    retry_key: impl Into<String>,
    activity_id: ActivityId,
    k: &Kit,
) -> El {
    let retry = Button::new(TRY_AGAIN)
        .variant(ButtonVariant::Contrast)
        .on_press(move |window: &mut Window| window.retry_file_change_diff(activity_id))
        .build(k)
        .key(retry_key.into())
        .preserve_focus_on_press(true);
    row()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(12.0)
        .center_y()
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .role("group")
        .label(COULD_NOT_LOAD_DIFF)
        .child(icon(k.glyph.circle_x, 14.0).color(k.c.danger.icon))
        .child(
            text(COULD_NOT_LOAD_DIFF)
                .font(k.ty.small)
                .color(k.c.text_base)
                .selectable(true)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(retry)
}

impl Window {
    /// Synchronises [`Window::diffs`] with the model's current diff state.
    pub(crate) fn sync_diffs(&mut self) -> bool {
        sync(self)
    }

    /// Whether the Transcript row at `at` currently contains an open inline File Change diff, so the
    /// row bypasses its outer `memo` and Rune's [`DiffView`] stays live.
    pub(crate) fn row_has_inline_diff(&self, at: usize) -> bool {
        self.model
            .read_transcript_row(at, |units| {
                units
                    .iter()
                    .any(|unit| unit_has_inline_diff(unit, &self.model))
            })
            .unwrap_or(false)
    }

    /// Accessor for an inline [`DiffView`]'s state.
    pub(crate) fn inline_diff_state(&self, activity_id: ActivityId) -> &DiffState {
        self.diffs
            .inline
            .get(&activity_id)
            .map(|entry| &entry.prepared.state)
            .unwrap_or(&self.diffs.empty)
    }

    /// Mutable accessor for an inline [`DiffView`]'s state.
    pub(crate) fn inline_diff_state_mut(&mut self, activity_id: ActivityId) -> &mut DiffState {
        if let Some(entry) = self.diffs.inline.get_mut(&activity_id) {
            &mut entry.prepared.state
        } else {
            &mut self.diffs.empty
        }
    }

    /// Accessor for the Approval panel's gated File Change [`DiffView`] state.
    pub(crate) fn approval_diff_state(&self) -> &DiffState {
        self.diffs
            .approval
            .as_ref()
            .map(|entry| &entry.prepared.state)
            .unwrap_or(&self.diffs.empty)
    }

    /// Mutable accessor for the Approval panel's gated File Change [`DiffView`] state.
    pub(crate) fn approval_diff_state_mut(&mut self) -> &mut DiffState {
        if let Some(entry) = self.diffs.approval.as_mut() {
            &mut entry.prepared.state
        } else {
            &mut self.diffs.empty
        }
    }

    /// Accessor for the Diff Sheet's [`DiffView`] state.
    pub(crate) fn sheet_diff_state(&self) -> &DiffState {
        self.diffs
            .sheet
            .as_ref()
            .map(|entry| &entry.prepared.state)
            .unwrap_or(&self.diffs.empty)
    }

    /// Mutable accessor for the Diff Sheet's [`DiffView`] state.
    pub(crate) fn sheet_diff_state_mut(&mut self) -> &mut DiffState {
        if let Some(entry) = self.diffs.sheet.as_mut() {
            &mut entry.prepared.state
        } else {
            &mut self.diffs.empty
        }
    }

    /// Opens the Diff Sheet modal on `activity_id` in the open Session.
    ///
    /// Leaves `self.composer.focused` untouched so Rune's modal focus machine captures the composer
    /// as the return target before moving focus into the sheet's side list, and hands focus back
    /// when the sheet closes.
    pub(crate) fn open_diff_sheet(&mut self, activity_id: ActivityId) {
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::OpenDiffSheet(activity_id)));
    }

    /// Opens the Diff Sheet modal from an entry in the Changes Section on the
    /// file's latest made File Change, with the file's history as its side list.
    pub(crate) fn open_file_diff_sheet(&mut self, path: PathBuf) {
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::OpenFileDiffSheet(path)));
    }

    /// Closes any open Diff Sheet, opens whatever Turn Fold and Group hide
    /// `activity_id`'s row in the Transcript, and scrolls the Transcript to it.
    pub(crate) fn reveal_activity_in_transcript(&mut self, activity_id: ActivityId, tx: &mut Tx) {
        let mut applied = self.apply(ClientEvent::Reader(ReaderAct::RevealActivity(activity_id)));
        let revealed = applied.revealed_activity.take();
        self.sync_diffs();
        let mut asks = shaman_client_runtime::owed::owed(applied);
        self.collect_visible_picture_asks(&mut asks);
        self.reply(asks);
        self.focus_main_foot(tx);
        if let (Some(open), Some(revealed)) = (self.model.open().reference(), revealed) {
            let viewport = transcript::viewport_key(open);
            let row_key = revealed.row_key.to_string();
            let unit_key = revealed.unit_key.to_string();
            let selector = if row_key == unit_key {
                row_key
            } else {
                format!("{row_key}/{unit_key}")
            };
            tx.scroll_center_in(viewport, selector);
        }
    }

    /// Closes the Diff Sheet modal.
    pub(crate) fn close_diff_sheet(&mut self) {
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::CloseDiffSheet));
    }

    /// Steps the Diff Sheet's selection by `delta` rows in its Turn side list.
    pub(crate) fn step_diff_sheet(&mut self, delta: i32) {
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::StepDiffSheet(delta)));
    }

    /// Selects `activity_id` in the Diff Sheet's side list.
    pub(crate) fn select_diff_sheet_activity(&mut self, activity_id: ActivityId) {
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::SelectDiffSheetActivity(
            activity_id,
        )));
    }

    /// Switches the Diff Sheet between unified and side-by-side layout.
    pub(crate) fn set_diff_sheet_layout(&mut self, layout: DiffLayout) {
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::SetDiffSheetLayout(layout)));
    }

    /// Retries fetching a failed File Change diff.
    pub(crate) fn retry_file_change_diff(&mut self, activity_id: ActivityId) {
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::RetryFileChangeDiff(
            activity_id,
        )));
    }
}

fn unit_has_inline_diff(
    unit: &shaman_client_model::transcript::TranscriptUnit<'_>,
    model: &shaman_client_model::client::ClientModel,
) -> bool {
    use shaman_client_model::transcript::TranscriptUnit;
    match unit {
        TranscriptUnit::Activity(activity) | TranscriptUnit::GroupMember(activity) => {
            matches!(activity, Activity::FileChange { .. })
                && model.file_change_can_open(activity)
                && model.fold_step(activity) == FoldStep::Expanded
        }
        TranscriptUnit::TurnMember(inner) => unit_has_inline_diff(inner, model),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
