//! Composer Attachments, file drops, clipboard pastes, Collapsed Pastes, and the
//! Attachment tray at the head of `composer-box` (spec E4, E6, E14, E16).
//!
//! - A picture pasted from the clipboard or dropped into the main view (or
//!   pasted from a file manager) appears at once in two places: an inline
//!   atomic Rune `Mark::Pill` in the draft reading `[Image N · uploading…]`
//!   until the Server holds it (then `[Image N]`), and a thumbnail tile in the
//!   tray at the head of `composer-box` with a cross button that removes both.
//! - A Prompt never submits while any Attachment in its draft is still
//!   uploading; Send/Steer is disabled and Return says why on the composer
//!   line.
//! - Any non-image file dropped or pasted from a file manager has its path
//!   written into the draft on a Local Server, and toward a Remote is refused
//!   with a notice on the composer line.
//! - Text of at least three written lines or over 400 characters becomes a
//!   Collapsed Paste (`[Paste N: …]`) when `composer.collapsePastes` is on;
//!   copying or cutting one takes its full words via `El::pill_copy_text`,
//!   `⌘E` / `Ctrl+E` expands the one beside the caret, and a secondary press
//!   on a label offers `"Expand paste"` (for pastes) and `"Remove"`.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use rune::{
    ClipboardContent, Cursor, El, Image, LiveRegion, PointerPress, PopupItem, PopupMenu,
    SurfaceFit, Tx, col, el, icon, row, text,
};
use rune_kit::{Kit, Spinner};
use shaman_client_model::attachments::{
    AttachmentCheckId, MAX_ATTACHMENTS_PER_PROMPT, PasteId, format_file_path_for_draft,
    image_too_large_message, normalize_pasted_text, remote_file_path_refusal,
    too_many_attachments_message,
};
use shaman_client_model::draft::{DraftGeneration, DraftKey};
use shaman_client_model::text_binding::{attachment_name, collapses, image_label, reference_paste};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{AttachmentDescriptor, AttachmentId, MAX_ATTACHMENT_BYTES, Outlook};

use super::completion::{AttachmentPillState, PillKind};
use crate::os::DroppedFileRead;
use crate::pictures::{PictureState, PictureStore};
use crate::run::Ask;
use crate::transcript::COPY_LINK;
use crate::window::Window;

/// Element key for the Attachment thumbnail tray at the head of `composer-box`.
pub(crate) const TRAY_KEY: &str = "composer-attachment-tray";
/// Element key for the main-view file drop veil.
pub(crate) const DROP_VEIL_KEY: &str = "drop-veil";
/// Element key for the status text inside the drop veil.
pub(crate) const DROP_VEIL_TEXT_KEY: &str = "drop-veil-text";

/// Context-menu items offered by a secondary press on an inline composer pill.
pub(crate) const EXPAND_PASTE_ITEM: (&str, &str) = ("expand-paste", "Expand paste");
pub(crate) const REMOVE_PILL_ITEM: (&str, &str) = ("remove-pill", "Remove");

/// Composer-line sentence when the reader tries to submit while an upload is
/// still in flight.
pub(crate) const UPLOADING_BLOCK_MESSAGE: &str =
    "Wait for images to finish uploading before sending";

/// Composer-line sentence when `⌘E` / `Ctrl+E` is invoked while the draft has
/// a Collapsed Paste but the caret is not beside one.
pub(crate) const MOVE_BESIDE_PASTE_MESSAGE: &str =
    "Move the cursor beside a collapsed paste to expand it";

/// Size of each Attachment preview tile in the composer tray, in points.
const TRAY_TILE_SIZE: f32 = 56.0;
/// Size of the circular remove cross button at each tray tile's top-right corner.
const TRAY_REMOVE_SIZE: f32 = 18.0;

/// Element key for one tile in the composer Attachment tray.
pub(crate) fn tray_item_key(pill_id: &str) -> String {
    format!("composer-tray-item-{pill_id}")
}

/// Element key for the remove cross button on one tile in the composer tray.
pub(crate) fn tray_remove_key(pill_id: &str) -> String {
    format!("composer-tray-remove-{pill_id}")
}

/// The inline pill text shown for Attachment `number` while its upload is in
/// flight.
pub(crate) fn uploading_image_label(number: u32) -> String {
    format!("[Image {number} · uploading…]")
}

/// One in-flight Attachment upload tracked by the window.
#[derive(Clone)]
pub(crate) struct PendingUpload {
    pub(crate) draft: DraftKey,
    pub(crate) origin: Outlook,
    pub(crate) uploading_label: String,
    pub(crate) final_label: String,
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) preview: Option<Image>,
    pub(crate) preview_ready_reported: bool,
    /// Whether this upload's placeholder pill is currently present in its
    /// draft (false while temporarily deleted by the user, so it neither
    /// blocks Send nor consumes a cap slot unless restored by Undo).
    pub(crate) visible: bool,
}

struct PendingAttachmentCheck {
    draft: DraftKey,
    generation: DraftGeneration,
    checked: HashSet<AttachmentId>,
}

/// Active drop-veil overlay drawn over the main view while files are dragged
/// over it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DropVeil {
    pub(crate) message: String,
    pub(crate) refused: bool,
}

/// Window-owned state for composer Attachment uploads, recalled Attachment
/// storage checks, and the main-view file drop veil.
#[derive(Default)]
pub(crate) struct ComposerAttachments {
    next_paste: PasteId,
    uploads: HashMap<PasteId, PendingUpload>,
    next_check: AttachmentCheckId,
    checks: HashMap<AttachmentCheckId, PendingAttachmentCheck>,
    pub(crate) drop_veil: Option<DropVeil>,
    upload_blocking_notice: bool,
    last_history_len: (usize, usize),
    last_canonical_view: String,
}

impl ComposerAttachments {
    pub(crate) fn allocate_paste(&mut self) -> PasteId {
        let id = self.next_paste;
        self.next_paste = id.after();
        id
    }

    fn allocate_check(&mut self) -> AttachmentCheckId {
        let id = self.next_check;
        self.next_check = id.after();
        id
    }

    /// Pending visible uploads belonging to `draft`, as `(paste, uploading_label, final_label)`
    /// tuples for restoring pills when handing a draft over.
    pub(crate) fn pending_for_draft(&self, draft: &DraftKey) -> Vec<(PasteId, String, String)> {
        let mut entries: Vec<_> = self
            .uploads
            .iter()
            .filter(|(_, upload)| &upload.draft == draft && upload.visible)
            .map(|(paste, upload)| {
                (
                    *paste,
                    upload.uploading_label.clone(),
                    upload.final_label.clone(),
                )
            })
            .collect();
        entries.sort_by_key(|(paste, _, _)| *paste);
        entries
    }

    /// Whether `draft` currently has any visible upload in flight.
    pub(crate) fn has_uploads_for(&self, draft: &DraftKey) -> bool {
        self.uploads
            .values()
            .any(|upload| &upload.draft == draft && upload.visible)
    }

    /// Number of visible uploads currently in flight for `draft`.
    pub(crate) fn uploads_count_for(&self, draft: &DraftKey) -> usize {
        self.uploads
            .values()
            .filter(|upload| &upload.draft == draft && upload.visible)
            .count()
    }

    /// The decoded local preview `Image` for in-flight upload `paste`, if any.
    pub(crate) fn preview_image(&self, paste: PasteId) -> Option<&Image> {
        self.uploads.get(&paste)?.preview.as_ref()
    }

    /// Inserts an in-flight upload record (used by real paste/drop and debug scenes).
    pub(crate) fn insert_upload(&mut self, paste: PasteId, upload: PendingUpload) {
        self.uploads.insert(paste, upload);
    }

    /// Polls local preview decodes so the tray redraws as soon as a pasted or
    /// dropped image finishes decoding off the UI thread.
    pub(crate) fn poll_previews(&mut self) -> bool {
        let mut changed = false;
        for upload in self.uploads.values_mut() {
            if !upload.preview_ready_reported
                && upload.preview.as_ref().is_some_and(Image::is_ready)
            {
                upload.preview_ready_reported = true;
                changed = true;
            }
        }
        changed
    }

    /// Re-decodes any uploading preview images on the window's real waker-backed
    /// `ImageCache` during `AppSpec::setup` (for debug scenes seeded before setup).
    pub(crate) fn redecode_previews(&mut self, pictures: &PictureStore) {
        for upload in self.uploads.values_mut() {
            let was_ready = upload.preview_ready_reported;
            let image = pictures.decode_preview(upload.bytes.clone());
            if was_ready {
                let _ = image.wait();
            }
            upload.preview_ready_reported = image.is_ready();
            upload.preview = Some(image);
        }
    }

    /// Re-keys pending uploads and checks when a Remote is renamed.
    pub(crate) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        for upload in self.uploads.values_mut() {
            renames.apply_draft_key(&mut upload.draft);
            renames.apply_origin(&mut upload.origin);
        }
        for check in self.checks.values_mut() {
            renames.apply_draft_key(&mut check.draft);
        }
    }

    /// Abandons every in-flight upload belonging to `draft` (for example
    /// `DraftKey::Landing` when the Outlook turns to another Server).
    pub(crate) fn abandon_draft(&mut self, draft: &DraftKey) -> Vec<(PasteId, PendingUpload)> {
        let doomed: Vec<PasteId> = self
            .uploads
            .iter()
            .filter(|(_, upload)| &upload.draft == draft)
            .map(|(paste, _)| *paste)
            .collect();
        doomed
            .into_iter()
            .filter_map(|paste| self.uploads.remove(&paste).map(|upload| (paste, upload)))
            .collect()
    }

    /// Abandons every in-flight upload targeting `origin` (for example when a
    /// Remote is removed, revoked, or marked incompatible).
    pub(crate) fn abandon_origin(&mut self, origin: &Outlook) -> Vec<(PasteId, PendingUpload)> {
        let doomed: Vec<PasteId> = self
            .uploads
            .iter()
            .filter(|(_, upload)| &upload.origin == origin)
            .map(|(paste, _)| *paste)
            .collect();
        doomed
            .into_iter()
            .filter_map(|paste| self.uploads.remove(&paste).map(|upload| (paste, upload)))
            .collect()
    }

    /// Abandons every in-flight upload and check (for example when a Server run
    /// ends and will never answer pending uploads).
    pub(crate) fn abandon_all(&mut self) -> Vec<(PasteId, PendingUpload)> {
        self.checks.clear();
        self.uploads.drain().collect()
    }
}

/// Draws the Attachment thumbnail tray at the head of `composer-box` when the
/// active draft carries any Attachments (uploading or held). Each tile shows
/// its picture thumbnail and a cross button that removes both the tile and the
/// inline label in the text.
pub(crate) fn tray(window: &Window, kit: &Kit) -> Option<El> {
    let entries: Vec<(String, String, AttachmentPillState)> = window
        .composer
        .pills()
        .filter_map(|(_, pill_id)| {
            let attachment = window.composer_pills.attachment(pill_id)?;
            match attachment.state {
                AttachmentPillState::Uploading { paste }
                    if window.composer_attachments.uploads.contains_key(&paste) => {}
                AttachmentPillState::Uploaded { .. } => {}
                AttachmentPillState::Uploading { .. } | AttachmentPillState::Failed => {
                    return None;
                }
            }
            Some((
                pill_id.to_owned(),
                attachment.label.clone(),
                attachment.state.clone(),
            ))
        })
        .collect();
    if entries.is_empty() {
        return None;
    }

    let mut strip = row()
        .key(TRAY_KEY)
        .role("group")
        .label("Attached pictures")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gap(8.0);

    for (pill_id, label, state) in entries {
        let name = attachment_name(&label).to_owned();
        let uploading = matches!(state, AttachmentPillState::Uploading { .. });
        let preview_image: Option<&Image> = match &state {
            AttachmentPillState::Uploading { paste } => {
                window.composer_attachments.preview_image(*paste)
            }
            AttachmentPillState::Uploaded { attachment_id } => {
                match window.pictures.state_of(attachment_id) {
                    PictureState::Ready(image) => Some(image),
                    PictureState::Loading | PictureState::Failed => None,
                }
            }
            AttachmentPillState::Failed => None,
        };

        let tile_label = if uploading {
            format!("{name}, uploading")
        } else {
            name.clone()
        };

        let mut tile = el()
            .key(tray_item_key(&pill_id))
            .size(TRAY_TILE_SIZE, TRAY_TILE_SIZE)
            .radius(kit.radius.md)
            .fill(kit.c.layer_02)
            .border(1.0, kit.c.border_base)
            .clip_rounded(kit.radius.md)
            .role("group")
            .label(tile_label);

        if let Some(image) = preview_image
            && image.is_ready()
            && image.error().is_none()
        {
            let mut picture = el()
                .w_full()
                .h_full()
                .pixels_fit(image.pixels(), SurfaceFit::Fill);
            if uploading {
                picture = picture.opacity(0.55);
            }
            tile = tile.child(picture);
        } else {
            tile = tile.child(
                col()
                    .w_full()
                    .h_full()
                    .center()
                    .child(Spinner::new().size(14.0).color(kit.c.icon_muted).build(kit)),
            );
        }

        if uploading {
            tile = tile.child(
                col()
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .center()
                    .child(Spinner::new().size(16.0).color(kit.c.text_base).build(kit)),
            );
        }

        let remove_id = pill_id.clone();
        let remove_label = format!("Remove {name}");
        let cross = kit
            .interactive(
                col()
                    .size(TRAY_REMOVE_SIZE, TRAY_REMOVE_SIZE)
                    .center()
                    .radius(TRAY_REMOVE_SIZE / 2.0)
                    .fill(kit.c.layer_01.alpha(0.92))
                    .border(1.0, kit.c.border_base)
                    .child(icon(kit.glyph.close, 10.0).color(kit.c.text_base)),
            )
            .key(tray_remove_key(&pill_id))
            .pin(None, Some(2.0), Some(2.0), None)
            .role("button")
            .label(remove_label.clone())
            .help(remove_label)
            .cursor(Cursor::Pointer)
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window| {
                window.remove_pill_by_id(&remove_id);
            });

        tile = tile.child(cross);
        strip = strip.child(tile);
    }

    Some(strip)
}

/// Draws the drop veil covering the entire main view (both open Session and
/// Landing) while a file drag hovers over it, saying clearly what dropping
/// will do or why it is refused.
pub(crate) fn drop_veil(window: &Window, kit: &Kit) -> Option<El> {
    let veil = window.composer_attachments.drop_veil.as_ref()?;
    let (card_fill, card_border, ink, glyph) = if veil.refused {
        (
            kit.c.warning.bg,
            kit.c.warning.border,
            kit.c.warning.fg,
            kit.glyph.circle_x,
        )
    } else {
        (
            kit.c.layer_01,
            kit.c.info.border,
            kit.c.text_base,
            kit.glyph.chevron_down,
        )
    };
    Some(
        col()
            .key(DROP_VEIL_KEY)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .padding(24.0)
            .fill(kit.c.bg_base.alpha(0.82))
            .role("status")
            .live_region(LiveRegion::Polite)
            .label(veil.message.clone())
            .child(
                row()
                    .max_w(480.0)
                    .px(18.0)
                    .py(14.0)
                    .gap(10.0)
                    .center_y()
                    .radius(kit.radius.lg)
                    .fill(card_fill)
                    .border(1.5, card_border)
                    .child(icon(glyph, 16.0).color(ink).a11y_hidden())
                    .child(
                        text(veil.message.clone())
                            .key(DROP_VEIL_TEXT_KEY)
                            .font(kit.ty.ui_medium)
                            .color(ink)
                            .wrap()
                            .min_w(0.0),
                    ),
            ),
    )
}

impl Window {
    /// The Origin a dropped or pasted Attachment in the current view targets.
    pub(crate) fn target_origin(&self) -> Outlook {
        self.model
            .open()
            .route()
            .map(|route| route.origin.clone())
            .unwrap_or_else(|| self.model.outlook().clone())
    }

    /// Whether the main view currently mounts a composer that can accept file
    /// drops (every attached view except a Subagent's Session, a standing
    /// Intervention covering the composer, or a Remote that takes nothing from
    /// this side, whose line in the composer's place says why).
    pub(crate) fn composer_accepts_drops(&self) -> bool {
        !self.issues_open()
            && !self.model.is_subagent_session()
            && !self.model.has_open_intervention()
            && self.model.subagent_bar().is_none()
            && self.model.why_no_composer().is_none()
    }

    /// Whether the draft currently shown in the composer still has any
    /// Attachment upload in flight (which blocks submission).
    pub(crate) fn has_uploading_attachments_in_view(&self) -> bool {
        let key = self.model.draft_in_view();
        self.composer_attachments.has_uploads_for(&key)
            || self.composer.pills().any(|(_, id)| {
                self.composer_pills.kind_of(id) == Some(PillKind::AttachmentUploading)
            })
    }

    /// Updates the main view's drop veil during a file drag hover, recording
    /// the hover through [`Services::drops`].
    pub(crate) fn drop_hover(&mut self, over: bool, paths: Option<&[PathBuf]>) {
        self.services.drops.hover(if over { paths } else { None });
        if !over || !self.composer_accepts_drops() {
            self.composer_attachments.drop_veil = None;
            return;
        }
        self.composer_attachments.drop_veil = Some(self.describe_drop_veil(paths));
    }

    /// Computes what the drop veil says for `paths` hovering over the main view.
    fn describe_drop_veil(&self, paths: Option<&[PathBuf]>) -> DropVeil {
        let origin = self.target_origin();
        let unreachable_refusal = self.model.connection().unreachable_picture_refusal(&origin);
        let remote = origin.remote_name();

        let (images, others) = match paths {
            Some(paths) if !paths.is_empty() => {
                let mut images = 0usize;
                let mut others = 0usize;
                for path in paths {
                    if self.services.drops.peek_is_image(path) {
                        images += 1;
                    } else {
                        others += 1;
                    }
                }
                (images, others)
            }
            _ => {
                if let Some(refusal) = unreachable_refusal {
                    return DropVeil {
                        message: refusal,
                        refused: true,
                    };
                }
                let message = if remote.is_some() {
                    "Drop to attach pictures".to_owned()
                } else {
                    "Drop to attach pictures or insert file paths".to_owned()
                };
                return DropVeil {
                    message,
                    refused: false,
                };
            }
        };

        if let Some(refusal) = unreachable_refusal {
            if images > 0 {
                return DropVeil {
                    message: refusal,
                    refused: true,
                };
            }
            if let Some(remote) = remote {
                return DropVeil {
                    message: remote_file_path_refusal(remote),
                    refused: true,
                };
            }
        }

        // Images alone, for a Provider taking none, are refused before they drop.
        if images > 0
            && others == 0
            && let Some(refusal) = self.model.image_attachment_refusal()
        {
            return DropVeil {
                message: refusal,
                refused: true,
            };
        }

        if let Some(remote) = remote {
            return match (images, others) {
                (0, _) => DropVeil {
                    message: remote_file_path_refusal(remote),
                    refused: true,
                },
                (1, 0) => DropVeil {
                    message: "Drop to attach picture".to_owned(),
                    refused: false,
                },
                (n, 0) => DropVeil {
                    message: format!("Drop to attach {n} pictures"),
                    refused: false,
                },
                (1, _) => DropVeil {
                    message: format!(
                        "Drop to attach picture; local file paths can't be added on {remote}"
                    ),
                    refused: false,
                },
                (n, _) => DropVeil {
                    message: format!(
                        "Drop to attach {n} pictures; local file paths can't be added on {remote}"
                    ),
                    refused: false,
                },
            };
        }

        let message = match (images, others) {
            (1, 0) => "Drop to attach picture".to_owned(),
            (n, 0) => format!("Drop to attach {n} pictures"),
            (0, 1) => "Drop to insert file path".to_owned(),
            (0, n) => format!("Drop to insert {n} file paths"),
            (1, 1) => "Drop to attach picture and insert file path".to_owned(),
            (1, f) => format!("Drop to attach picture and insert {f} file paths"),
            (p, 1) => format!("Drop to attach {p} pictures and insert file path"),
            (p, f) => format!("Drop to attach {p} pictures and insert {f} file paths"),
        };
        DropVeil {
            message,
            refused: false,
        }
    }

    /// Handles files dropped on the main view or pasted from a file manager:
    /// PNG, JPEG, GIF, and WebP images become Attachments (within the Server's
    /// limits), and any other file has its path written into the draft on a
    /// Local Server or is refused with a notice toward a Remote.
    pub(crate) fn handle_dropped_files(&mut self, files: &[PathBuf]) {
        self.composer_attachments.drop_veil = None;
        if files.is_empty() || !self.composer_accepts_drops() {
            return;
        }
        self.leave_aside();
        let origin = self.target_origin();
        let mut local_paths = Vec::new();
        let mut remote_file_refused = false;

        for path in files {
            match self.services.drops.take_file(path) {
                DroppedFileRead::Picture(bytes) => {
                    self.attach_picture_bytes(bytes);
                }
                DroppedFileRead::PictureTooLarge { byte_length } => {
                    if self.refuse_picture_if_unreachable().is_none() {
                        self.model.say(image_too_large_message(Some(byte_length)));
                    }
                }
                DroppedFileRead::Unreadable(reason) => {
                    self.model.say(format!(
                        "Could not read {}: {}",
                        path.display(),
                        reason.trim().trim_end_matches('.')
                    ));
                }
                DroppedFileRead::OtherFile => {
                    if origin.remote_name().is_some() {
                        remote_file_refused = true;
                    } else {
                        local_paths.push(format_file_path_for_draft(dunce::simplified(path)));
                    }
                }
            }
        }

        if !local_paths.is_empty() {
            self.insert_dropped_file_paths(&local_paths);
        }

        if remote_file_refused
            && !self.refuse_origin_if_unreachable(&origin)
            && let Some(remote) = origin.remote_name()
        {
            self.model.say(remote_file_path_refusal(remote));
        }

        self.composer.focused = true;
    }

    /// Whether inserting a token at the current caret/selection needs a leading
    /// space to separate it from preceding non-whitespace text.
    fn needs_leading_space_before_selection(&self) -> bool {
        let (a, _) = self.composer.range();
        a > 0
            && self
                .composer
                .text
                .get(..a)
                .and_then(|before| before.chars().next_back())
                .is_some_and(|ch| !ch.is_whitespace())
    }

    /// Inserts formatted file paths into the composer at the current caret or
    /// selection, adding clean surrounding spaces.
    fn insert_dropped_file_paths(&mut self, paths: &[String]) {
        let joined = paths.join(" ");
        let mut insertion = String::with_capacity(joined.len() + 2);
        if self.needs_leading_space_before_selection() {
            insertion.push(' ');
        }
        insertion.push_str(&joined);
        insertion.push(' ');
        self.composer.insert(&insertion);
        self.composed();
    }

    /// Handles a paste event inside the focused composer field (`on_input_paste`):
    /// files from a file manager follow the drop handler, pasted images attach
    /// immediately, and text of 3+ written lines or >400 characters collapses
    /// into a Collapsed Paste when `composer.collapsePastes` is enabled.
    pub(crate) fn handle_paste_content(&mut self, content: &ClipboardContent) -> bool {
        if !content.files().is_empty() {
            self.handle_dropped_files(content.files());
            return true;
        }
        if let Some(image) = content.image() {
            self.attach_picture_bytes(image.png().to_vec());
            return true;
        }
        if !content.text().is_empty() {
            if self
                .model
                .review_paste(self.model.draft_in_view(), content.text())
            {
                self.present_invite();
                return true;
            }
            let normalized = normalize_pasted_text(content.text());
            if self.model.settings().composer.collapse_pastes && collapses(&normalized) {
                self.insert_collapsed_paste(normalized);
                return true;
            }
            return self.insert_reference_paste(&normalized, &self.model.reference_scope());
        }
        false
    }

    /// Keep the entire paste in one undo step. Let Rune handle plain text itself.
    fn insert_reference_paste(
        &mut self,
        pasted: &str,
        scope: &shaman_client_model::text_binding::ReferenceScope,
    ) -> bool {
        let (written, references) = reference_paste(pasted, scope);
        if references.is_empty() {
            return false;
        }
        self.composer.undo_group(|edit| {
            let mut offset = 0;
            for reference in references {
                let span = reference.span.range();
                if offset < span.start {
                    edit.insert(&written[offset..span.start]);
                }
                let id = self.composer_pills.register_reference(reference.target);
                offset = span.end;
                edit.insert_pill(id, &written[span]);
            }
            if offset < written.len() {
                edit.insert(&written[offset..]);
            }
        });
        self.composed();
        true
    }

    /// Inserts `pasted` into the composer as an atomic Collapsed Paste pill
    /// followed by a space, syncing the binding into the model's draft.
    fn insert_collapsed_paste(&mut self, pasted: String) {
        let key = self.model.draft_in_view();
        let number = self
            .model
            .drafts_mut()
            .draft_mut(key)
            .allocate_paste_number();
        let scope = self.model.reference_scope();
        let label = scope.paste_label(number, &pasted);
        let pill_id = self
            .composer_pills
            .register_paste(label.clone(), pasted, scope);
        self.composer.undo_group(|edit| {
            edit.insert_pill(pill_id, &label);
            edit.insert(" ");
        });
        self.composer_completion.reset();
        self.composed();
    }

    /// Attaches raw image bytes (PNG, JPEG, GIF, or WebP) into the active
    /// draft: refuses toward an Unreachable Remote, for a Provider taking no
    /// images, or beyond the Server's limits (10 per Prompt, 5 MiB each), inserts the uploading pill and
    /// local preview immediately, and dispatches `RuntimeRequest::UploadAttachment`.
    pub(crate) fn attach_picture_bytes(&mut self, bytes: Vec<u8>) {
        if self.refuse_picture_if_unreachable().is_some() {
            return;
        }
        // A Provider whose catalog says it takes no images is never sent one.
        if let Some(refusal) = self.model.image_attachment_refusal() {
            self.model.say(refusal);
            return;
        }
        let key = self.model.draft_in_view();
        let attached = self
            .model
            .drafts()
            .get(&key)
            .map_or(0, |draft| draft.bindings().attachments().count());
        let uploading = self.composer_attachments.uploads_count_for(&key);
        if attached + uploading >= MAX_ATTACHMENTS_PER_PROMPT {
            self.model.say(too_many_attachments_message());
            return;
        }
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            self.model.say(image_too_large_message(Some(bytes.len())));
            return;
        }

        let origin = self.target_origin();
        let number = self
            .model
            .drafts_mut()
            .draft_mut(key.clone())
            .allocate_image_number();
        let final_label = image_label(number);
        let uploading_label = uploading_image_label(number);
        let paste = self.composer_attachments.allocate_paste();
        let raw: Arc<[u8]> = Arc::from(bytes);
        let preview = self.pictures.decode_preview(raw.clone());
        let ready = preview.is_ready();

        self.composer_attachments.insert_upload(
            paste,
            PendingUpload {
                draft: key,
                origin: origin.clone(),
                uploading_label: uploading_label.clone(),
                final_label: final_label.clone(),
                bytes: raw.clone(),
                preview: Some(preview),
                preview_ready_reported: ready,
                visible: true,
            },
        );

        let pill_id = self
            .composer_pills
            .register_uploading_attachment(paste, final_label);
        let needs_leading_space = self.needs_leading_space_before_selection();
        self.composer.undo_group(|edit| {
            if needs_leading_space {
                edit.insert(" ");
            }
            edit.insert_pill(pill_id, &uploading_label);
            edit.insert(" ");
        });
        self.composer_completion.reset();
        self.composed();

        self.reply(vec![Ask::Runtime(RuntimeRequest::UploadAttachment {
            paste,
            origin,
            png: raw.to_vec(),
        })]);
    }

    /// Lands a completed Attachment upload from `RuntimeEvent::AttachmentUploaded`:
    /// caches the bytes for immediate thumbnail display, promotes the inline
    /// pill from uploading to its final `[Image N]` label while preserving the
    /// reader's caret, and clears any upload-blocking composer notice once all
    /// uploads for the draft are held.
    pub(crate) fn receive_uploaded_attachment(
        &mut self,
        paste: PasteId,
        descriptor: AttachmentDescriptor,
    ) {
        let Some(pending) = self.composer_attachments.uploads.remove(&paste) else {
            return;
        };
        self.model.drafts_mut().record_upload(descriptor.clone());
        self.pictures
            .cache_uploaded(descriptor.id.clone(), pending.bytes, pending.preview);

        let active_key = self.model.draft_in_view();
        if pending.draft == active_key {
            if let Some((pill_id, final_label)) = self
                .composer_pills
                .mark_attachment_uploaded(paste, descriptor.id.clone())
                && let Some(span) = self.pill_span(&pill_id)
            {
                self.replace_composer_pill_label(span, pill_id, &final_label);
                self.composed();
            }
            self.clear_upload_blocking_notice_if_settled(&active_key);
        } else if pending.visible && self.model.drafts().holds(&pending.draft) {
            let draft = self.model.drafts_mut().draft_mut(pending.draft);
            if let Some(start) = draft.text().find(&pending.uploading_label) {
                let end = start + pending.uploading_label.len();
                draft.replace(start..end, &pending.final_label);
                let final_end = start + pending.final_label.len();
                draft.bind_attachment(start..final_end, descriptor.id, pending.final_label);
            }
        }
    }

    /// Lands a failed Attachment upload from `RuntimeEvent::AttachmentUploadFailed`:
    /// marks the pill failed so Undo can never resurrect it, removes the
    /// uploading pill and tray tile from its draft, and reports why on the
    /// composer line.
    pub(crate) fn receive_upload_failed(&mut self, paste: PasteId, reason: String) {
        let Some(pending) = self.composer_attachments.uploads.remove(&paste) else {
            return;
        };
        let active_key = self.model.draft_in_view();
        if pending.draft == active_key {
            if let Some(pill_id) = self.composer_pills.mark_attachment_failed(paste)
                && self.remove_pill_span_only(&pill_id)
            {
                self.composed();
            }
            self.clear_upload_blocking_notice_if_settled(&active_key);
        } else {
            self.composer_pills.mark_attachment_failed(paste);
            self.remove_uploading_label_from_inactive_draft(
                &pending.draft,
                &pending.uploading_label,
            );
        }
        if pending.visible {
            self.model.say(reason);
        }
    }

    /// Abandons every in-flight upload belonging to `draft` (for example
    /// `DraftKey::Landing` when the Outlook turns to another Server), leaving
    /// in-flight uploads on open Sessions untouched.
    pub(crate) fn abandon_uploads_for_draft(&mut self, draft: &DraftKey) {
        let abandoned = self.composer_attachments.abandon_draft(draft);
        self.strip_abandoned_uploads(abandoned);
    }

    /// Abandons every in-flight upload belonging to the draft in view and to
    /// `DraftKey::Landing` before `SessionNew` clears both drafts.
    pub(crate) fn abandon_uploads_for_session_new(&mut self) {
        let source = self.model.draft_in_view();
        self.abandon_uploads_for_draft(&source);
        if source != DraftKey::Landing {
            self.abandon_uploads_for_draft(&DraftKey::Landing);
        }
    }

    /// Abandons every in-flight upload belonging to `origin`, removing any
    /// unfinished uploading pills so the reader is not stuck with dead pills.
    pub(crate) fn abandon_uploads_for_origin(&mut self, origin: &Outlook) {
        let abandoned = self.composer_attachments.abandon_origin(origin);
        self.strip_abandoned_uploads(abandoned);
    }

    /// Abandons every in-flight upload across all drafts when a Server run ends.
    pub(crate) fn abandon_all_uploads(&mut self) {
        let abandoned = self.composer_attachments.abandon_all();
        self.strip_abandoned_uploads(abandoned);
    }

    fn remove_uploading_label_from_inactive_draft(
        &mut self,
        draft_key: &DraftKey,
        uploading_label: &str,
    ) {
        if !self.model.drafts().holds(draft_key) {
            return;
        }
        let draft = self.model.drafts_mut().draft_mut(draft_key.clone());
        if let Some(start) = draft.text().find(uploading_label) {
            let mut end = start + uploading_label.len();
            if draft.text().get(end..end + 1) == Some(" ") {
                end += 1;
            }
            draft.replace(start..end, "");
        }
    }

    fn strip_abandoned_uploads(&mut self, abandoned: Vec<(PasteId, PendingUpload)>) {
        if abandoned.is_empty() {
            return;
        }
        let active_key = self.model.draft_in_view();
        let mut active_changed = false;
        for (paste, pending) in abandoned {
            let pill_id = self.composer_pills.mark_attachment_failed(paste);
            if pending.draft == active_key {
                if let Some(pill_id) = pill_id
                    && self.remove_pill_span_only(&pill_id)
                {
                    active_changed = true;
                }
            } else {
                self.remove_uploading_label_from_inactive_draft(
                    &pending.draft,
                    &pending.uploading_label,
                );
            }
        }
        if active_changed {
            self.composed();
        }
        self.clear_upload_blocking_notice_if_settled(&active_key);
    }

    /// Checks whether submission is blocked by in-flight Attachment uploads for
    /// the draft in view; if so, says why on the composer line and returns `true`.
    pub(crate) fn block_submit_if_uploading(&mut self) -> bool {
        if !self.has_uploading_attachments_in_view() {
            return false;
        }
        self.composer_attachments.upload_blocking_notice = true;
        self.model.say(UPLOADING_BLOCK_MESSAGE);
        true
    }

    fn clear_upload_blocking_notice_if_settled(&mut self, key: &DraftKey) {
        if self.composer_attachments.upload_blocking_notice
            && !self.composer_attachments.has_uploads_for(key)
        {
            self.composer_attachments.upload_blocking_notice = false;
            if self.model.composer_line() == Some(UPLOADING_BLOCK_MESSAGE) {
                self.model.clear_composer_line();
            }
        }
    }

    /// Synchronizes pending uploads' visibility against the active composer's
    /// surviving pills after an edit: temporarily deleted uploading pills stop
    /// blocking Send or occupying a cap slot, while staying tracked until the
    /// Server answers so Undo either resumes waiting or promotes the completed
    /// Attachment cleanly.
    pub(crate) fn reconcile_uploading_pills(&mut self) {
        let key = self.model.draft_in_view();
        let active_pastes: HashSet<PasteId> = self
            .composer
            .pills()
            .filter_map(
                |(_, pill_id)| match self.composer_pills.attachment(pill_id)?.state {
                    AttachmentPillState::Uploading { paste } => Some(paste),
                    AttachmentPillState::Uploaded { .. } | AttachmentPillState::Failed => None,
                },
            )
            .collect();
        for (paste, upload) in &mut self.composer_attachments.uploads {
            if upload.draft == key {
                upload.visible = active_pastes.contains(paste);
            }
        }
        self.clear_upload_blocking_notice_if_settled(&key);
    }

    /// Dispatches a `CheckAttachments` request for Attachments restored into
    /// `key` by Prompt history recall, plus lazy thumbnail fetches so the tray
    /// displays their previews.
    pub(crate) fn check_recalled_attachments(
        &mut self,
        key: DraftKey,
        recalled: Vec<shaman_client_model::text_binding::BoundAttachment>,
    ) {
        if recalled.is_empty() {
            return;
        }
        let Some(generation) = self.model.drafts().generation(&key) else {
            return;
        };
        let origin = key.origin(self.model.outlook()).clone();
        let ids: Vec<AttachmentId> = recalled
            .iter()
            .map(|bound| bound.attachment_id().clone())
            .collect();
        let checked: HashSet<AttachmentId> = ids.iter().cloned().collect();
        let check = self.composer_attachments.allocate_check();
        self.composer_attachments.checks.insert(
            check,
            PendingAttachmentCheck {
                draft: key,
                generation,
                checked,
            },
        );
        let mut asks = vec![Ask::Runtime(RuntimeRequest::CheckAttachments {
            check,
            origin: origin.clone(),
            attachments: ids.clone(),
        })];
        for id in ids {
            if let Some(ask) = self.pictures.ensure_fetched(origin.clone(), id) {
                asks.push(ask);
            }
        }
        self.reply(asks);
    }

    /// Requests thumbnail bytes for any uploaded Attachment bound in the
    /// active draft that is not yet in `PictureStore` (for example after
    /// editing a queued Prompt or switching back to a draft).
    pub(crate) fn fetch_draft_attachment_thumbnails(&mut self) {
        if self.replier.is_none() {
            return;
        }
        let key = self.model.draft_in_view();
        let ids = self.model.drafts().bound_attachments(&key);
        if ids.is_empty() {
            return;
        }
        let origin = self.target_origin();
        let mut asks = Vec::new();
        for id in ids {
            if let Some(ask) = self.pictures.ensure_fetched(origin.clone(), id) {
                asks.push(ask);
            }
        }
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Lands `RuntimeEvent::AttachmentsChecked`: demotes recalled Attachments
    /// no longer stored on their Server to plain text, removing their tray
    /// tiles and telling the reader on the composer line.
    pub(crate) fn receive_attachments_checked(
        &mut self,
        check: AttachmentCheckId,
        result: Result<Vec<AttachmentId>, String>,
    ) {
        let Some(pending) = self.composer_attachments.checks.remove(&check) else {
            return;
        };
        let Ok(missing) = result else {
            return;
        };
        if missing.is_empty()
            || self.model.drafts().generation(&pending.draft) != Some(pending.generation)
        {
            return;
        }
        let missing_set: HashSet<AttachmentId> = missing.into_iter().collect();
        let demoted = self
            .model
            .drafts_mut()
            .draft_mut(pending.draft.clone())
            .demote_attachments(|bound| {
                pending.checked.contains(bound.attachment_id())
                    && missing_set.contains(bound.attachment_id())
            });
        if demoted.is_empty() {
            return;
        }
        if pending.draft == self.model.draft_in_view() {
            self.hand_draft_over(super::Caret::End);
        }
        let notice = if demoted.len() == 1 {
            format!(
                "{} is no longer stored on this server; attach it again",
                attachment_name(demoted[0].label())
            )
        } else {
            format!(
                "{} attachments are no longer stored on this server; attach them again",
                demoted.len()
            )
        };
        self.model.say(notice);
    }

    /// Handles a secondary press (right-click / Ctrl-click) on an inline pill
    /// inside the composer field, opening a menu offering `"Expand paste"` (for
    /// Collapsed Pastes) and `"Remove"`.
    pub(crate) fn handle_pill_secondary(
        &mut self,
        pill_id: &str,
        press: PointerPress,
        tx: &mut Tx,
    ) -> bool {
        let Some(kind) = self.composer_pills.kind_of(pill_id) else {
            return false;
        };
        let mut menu = PopupMenu::new();
        if kind == PillKind::Paste {
            menu = menu.item(PopupItem::new(EXPAND_PASTE_ITEM.0, EXPAND_PASTE_ITEM.1));
        } else if kind == PillKind::Reference {
            menu = menu.item(PopupItem::new(COPY_LINK.0, COPY_LINK.1));
        }
        menu = menu.item(PopupItem::new(REMOVE_PILL_ITEM.0, REMOVE_PILL_ITEM.1));
        let target_id = pill_id.to_owned();
        tx.popup_menu(
            menu,
            press,
            move |window: &mut Window, picked, tx| match picked {
                Some(id) if id == COPY_LINK.0 => {
                    if let Some(target) = window.composer_pills.reference(&target_id) {
                        window.services.clipboard.copy(tx, target.url.clone());
                    }
                }
                Some(id) if id == EXPAND_PASTE_ITEM.0 => {
                    window.expand_paste_pill_by_id(&target_id);
                }
                Some(id) if id == REMOVE_PILL_ITEM.0 => {
                    window.remove_pill_by_id(&target_id);
                }
                _ => {}
            },
        );
        true
    }

    /// Handles `SemanticCommandId::ComposerPasteExpand` (`⌘E` / `Ctrl+E`):
    /// expands the Collapsed Paste covered by the selection or standing beside
    /// the caret (touching it or one space before the caret), or asks the
    /// reader to move the cursor beside one.
    pub(crate) fn expand_paste_command(&mut self) -> bool {
        let key = self.model.draft_in_view();
        let (a, b) = self.composer.range();
        let target_span = if a != b {
            self.composer
                .pills()
                .find(|(span, id)| {
                    self.composer_pills.paste(id).is_some() && span.start < b && a < span.end
                })
                .map(|(span, _)| span)
        } else {
            self.model.drafts().get(&key).and_then(|draft| {
                draft
                    .bindings()
                    .paste_beside(&self.composer.text, self.composer.focus)
            })
        };
        let Some(span) = target_span else {
            self.model.say(MOVE_BESIDE_PASTE_MESSAGE);
            return true;
        };
        let expanded = self
            .composer
            .pills()
            .find(|(r, _)| *r == span)
            .and_then(|(_, id)| {
                self.composer_pills
                    .paste(id)
                    .map(|p| (p.text.clone(), p.scope.clone()))
            })
            .or_else(|| {
                self.model.drafts().get(&key).and_then(|draft| {
                    draft
                        .bindings()
                        .paste_at(&span)
                        .map(|paste| (paste.text().to_owned(), paste.scope().clone()))
                })
            });
        let Some((expanded, scope)) = expanded else {
            self.model.say(MOVE_BESIDE_PASTE_MESSAGE);
            return true;
        };
        self.expand_paste_at(span, &expanded, &scope);
        true
    }

    /// Expands the specific Collapsed Paste pill identified by `pill_id` into
    /// its full pasted words.
    pub(crate) fn expand_paste_pill_by_id(&mut self, pill_id: &str) {
        let Some(pasted) = self.composer_pills.paste(pill_id).cloned() else {
            return;
        };
        let Some(span) = self.pill_span(pill_id) else {
            return;
        };
        self.expand_paste_at(span, &pasted.text, &pasted.scope);
    }

    fn expand_paste_at(
        &mut self,
        span: Range<usize>,
        pasted: &str,
        scope: &shaman_client_model::text_binding::ReferenceScope,
    ) {
        self.composer.set_selection(span.start, span.end);
        if !self.insert_reference_paste(pasted, scope) {
            self.composer.insert(pasted);
            self.composed();
        }
    }

    /// Removes the pill identified by `pill_id` from the composer (and, for an
    /// Attachment, removes its tray tile and cancels any in-flight upload).
    pub(crate) fn remove_pill_by_id(&mut self, pill_id: &str) {
        if self.remove_pill_span_only(pill_id) {
            self.composed();
        }
    }

    /// Deletes the pill's text span (plus one immediately trailing space if
    /// present) while preserving the reader's caret outside that span.
    fn remove_pill_span_only(&mut self, pill_id: &str) -> bool {
        let Some(span) = self.pill_span(pill_id) else {
            return false;
        };
        let mut end = span.end;
        if self.composer.text.get(end..end + 1) == Some(" ") {
            end += 1;
        }
        self.replace_composer_span(span.start..end, "");
        true
    }

    fn pill_span(&self, pill_id: &str) -> Option<Range<usize>> {
        self.composer
            .pills()
            .find(|(_, id)| *id == pill_id)
            .map(|(span, _)| span)
    }

    /// Replaces `span` in `self.composer` with plain `replacement`, keeping the
    /// reader's caret/selection anchored to the same surrounding text.
    fn replace_composer_span(&mut self, span: Range<usize>, replacement: &str) {
        let (old_anchor, old_focus) = (self.composer.anchor, self.composer.focus);
        let delta = replacement.len() as isize - (span.end - span.start) as isize;
        let shift_pos = |pos: usize| -> usize {
            if pos <= span.start {
                pos
            } else if pos >= span.end {
                (pos as isize + delta).max(0) as usize
            } else {
                span.start + replacement.len()
            }
        };
        let new_anchor = shift_pos(old_anchor);
        let new_focus = shift_pos(old_focus);
        self.composer.set_selection(span.start, span.end);
        self.composer.insert(replacement);
        self.composer.set_selection(new_anchor, new_focus);
    }

    /// Resets the undo-reconciliation baseline whenever `hand_draft_over`
    /// replaces `self.composer` with a fresh `TextEdit`.
    pub(crate) fn sync_attachment_undo_baseline(&mut self) {
        self.composer_attachments.last_history_len = self.composer.history_len();
        self.composer_attachments.last_canonical_view = self.canonical_composer_view();
    }

    /// Reconciles Attachment pills in `self.composer` after every edit, Undo,
    /// or Redo so synthetic relabel/removal steps stay transparent and failed
    /// or abandoned uploading pills can never survive in the editor.
    ///
    /// Workaround over Rune at rev `07bf8c5`: `rune_edit::TextEdit` has no
    /// undo-silent `relabel_pill` or `remove_pill` operation (mutating
    /// `self.composer.text` directly breaks `History::leads_to` and discards
    /// the entire undo stack, while `replace_with_pill` and `insert` push undo
    /// entries). Routing those updates through `TextEdit` and stepping past
    /// synthetic entries here keeps undo/redo intact; upstream Rune adding
    /// history-updating `TextEdit::relabel_pill` and
    /// `TextEdit::remove_pill_silently` removes this workaround.
    pub(crate) fn reconcile_attachment_pills_after_edit(&mut self) {
        let prev_len = self.composer_attachments.last_history_len;
        let now_len = self.composer.history_len();
        let is_undo = now_len.0 < prev_len.0 && now_len.1 > prev_len.1;
        let is_redo = now_len.0 > prev_len.0 && now_len.1 < prev_len.1;

        if is_undo {
            while self.canonical_composer_view() == self.composer_attachments.last_canonical_view
                && self.composer.history_len().0 > 0
            {
                let before = self.composer.history_len().0;
                self.composer.undo();
                if self.composer.history_len().0 >= before {
                    break;
                }
            }
        } else if is_redo {
            while self.canonical_composer_view() == self.composer_attachments.last_canonical_view
                && self.composer.history_len().1 > 0
            {
                let before = self.composer.history_len().1;
                self.composer.redo();
                if self.composer.history_len().1 >= before {
                    break;
                }
            }
            while self.has_stale_or_dead_attachment_pill() && self.composer.history_len().1 > 0 {
                let target = self.canonical_composer_view();
                let before = self.composer.history_len().1;
                self.composer.redo();
                if self.composer.history_len().1 >= before {
                    break;
                }
                if self.canonical_composer_view() != target {
                    self.composer.undo();
                    break;
                }
            }
        }

        // Never allow a failed, abandoned, or untracked uploading pill to stand
        // in the composer after any edit or Undo/Redo.
        loop {
            let dead_id = self
                .composer
                .pills()
                .find(|(_, id)| self.is_dead_attachment_pill(id))
                .map(|(_, id)| id.to_owned());
            let Some(pill_id) = dead_id else {
                break;
            };
            if !self.remove_pill_span_only(&pill_id) {
                break;
            }
        }

        // Promote any uploaded Attachment pill whose label reverted to its
        // uploading placeholder (for example when Undo restores a pill whose
        // upload finished while it was deleted).
        loop {
            let stale = self.composer.pills().find_map(|(span, id)| {
                let label = self.stale_uploaded_label(&span, id)?.to_owned();
                Some((span, id.to_owned(), label))
            });
            let Some((span, pill_id, label)) = stale else {
                break;
            };
            self.replace_composer_pill_label(span, pill_id, &label);
        }

        self.sync_attachment_undo_baseline();
    }

    fn is_dead_attachment_pill(&self, id: &str) -> bool {
        let Some(attachment) = self.composer_pills.attachment(id) else {
            return false;
        };
        match attachment.state {
            AttachmentPillState::Failed => true,
            AttachmentPillState::Uploading { paste } => {
                !self.composer_attachments.uploads.contains_key(&paste)
            }
            AttachmentPillState::Uploaded { .. } => false,
        }
    }

    fn stale_uploaded_label<'a>(&'a self, span: &Range<usize>, id: &str) -> Option<&'a str> {
        let attachment = self.composer_pills.attachment(id)?;
        matches!(attachment.state, AttachmentPillState::Uploaded { .. })
            .then_some(attachment.label.as_str())
            .filter(|label| self.composer.text.get(span.clone()) != Some(*label))
    }

    fn has_stale_or_dead_attachment_pill(&self) -> bool {
        self.composer.pills().any(|(span, id)| {
            self.is_dead_attachment_pill(id) || self.stale_uploaded_label(&span, id).is_some()
        })
    }

    /// Canonical representation of `self.composer.text` where every `Uploaded`
    /// Attachment pill reads as its final label and every failed/abandoned
    /// Attachment pill (plus its trailing space, matching `remove_pill_span_only`)
    /// is omitted. Used by `reconcile_attachment_pills_after_edit` to detect
    /// synthetic relabel/removal undo steps without breaking `TextEdit` history.
    fn canonical_composer_view(&self) -> String {
        let text = &self.composer.text;
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (span, id) in self.composer.pills() {
            if span.start < cursor {
                continue;
            }
            if self.is_dead_attachment_pill(id) {
                out.push_str(&text[cursor..span.start]);
                let mut end = span.end;
                if text.get(end..end + 1) == Some(" ") {
                    end += 1;
                }
                cursor = end;
            } else if let Some(label) = self.stale_uploaded_label(&span, id) {
                out.push_str(&text[cursor..span.start]);
                out.push_str(label);
                cursor = span.end;
            }
        }
        out.push_str(&text[cursor..]);
        out
    }

    /// Replaces `span` in `self.composer` with a pill keeping `pill_id` and
    /// `new_label`, preserving the reader's caret/selection outside `span`.
    ///
    /// Uses `TextEdit::replace_with_pill` rather than mutating
    /// `self.composer.text` directly so Rune's `History::leads_to` invariant
    /// stays intact; see `reconcile_attachment_pills_after_edit` for the Rune
    /// rev `07bf8c5` workaround comment covering the synthetic undo step.
    fn replace_composer_pill_label(
        &mut self,
        span: Range<usize>,
        pill_id: String,
        new_label: &str,
    ) {
        let (old_anchor, old_focus) = (self.composer.anchor, self.composer.focus);
        let delta = new_label.len() as isize - (span.end - span.start) as isize;
        let shift_pos = |pos: usize| -> usize {
            if pos <= span.start {
                pos
            } else if pos >= span.end {
                (pos as isize + delta).max(0) as usize
            } else {
                span.start + new_label.len()
            }
        };
        let new_anchor = shift_pos(old_anchor);
        let new_focus = shift_pos(old_focus);
        self.composer.replace_with_pill(span, pill_id, new_label);
        self.composer.set_selection(new_anchor, new_focus);
    }
}
