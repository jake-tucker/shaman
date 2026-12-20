//! Markdown picture rewriting, inline image/frame rendering, and thumbnail
//! tiles for Prompt Attachments and Agent Message links/code spans (spec E9).

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use rune::{Cursor, El, SurfaceFit, Tx, col, el, icon, row, text};
use rune_kit::markdown::{Block, parse_cached};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Markdown, MarkdownStyle, Spinner};
use shaman_client_model::pictures::{
    PictureSource, accessible_name, descriptor_oversize, message_tiles, not_kept_words,
    readable_dimensions,
};
use shaman_client_model::visuals::{
    MessageVisualSegmentKind, SessionVisuals, may_mention_visual_uri,
    segment_agent_message_visuals, segments_have_visual_changes,
};
use shaman_protocol::{
    AttachmentDescriptor, AttachmentId, Message, MessagePicture, Outlook, PictureNaming,
    SessionReference,
};

use super::{
    PictureState, TILE_ALONE_HEIGHT, TILE_ALONE_WIDTH, TILE_MULTI_SIZE, inline_image_key,
    message_tile_key, retry_key,
};
use crate::window::Window;

/// The CommonMark extensions matched by both the Server's picture reader and
/// Rune's Markdown view.
pub(crate) const MARKDOWN_OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

/// Returns every `(src, alt)` image that Rune's Markdown parser lifts to an
/// inline [`Block::Image`] in `markdown`, in document order (never inside
/// headings, table cells, links, emphasis, or code blocks).
pub(crate) fn drawn_images(markdown: &str) -> Vec<(String, String)> {
    if !markdown.contains("![") {
        return Vec::new();
    }
    let blocks = parse_cached(markdown);
    let mut out = Vec::new();
    collect_block_images(&blocks, &mut out);
    out
}

/// Returns every `(src, alt)` image that [`agent_message_view`] draws inline
/// for `message` (after rewriting unmatched images such as web URLs into
/// links), in exact `image_frame` occurrence order.
pub(crate) fn drawn_matched_images(message: &Message) -> Vec<(String, String)> {
    if message.pictures.is_empty() {
        return Vec::new();
    }
    let rewritten = rewrite_unmatched_images(&message.content, &message.pictures);
    drawn_images(rewritten.as_ref())
        .into_iter()
        .filter(|(src, _)| {
            message.pictures.iter().any(|entry| {
                entry.named_as() == PictureNaming::Image && entry.name() == src.as_str()
            })
        })
        .collect()
}

fn collect_block_images(blocks: &[Block], out: &mut Vec<(String, String)>) {
    for block in blocks {
        match block {
            Block::Image { src, alt, .. } => out.push((src.clone(), alt.clone())),
            Block::Quote(inner) => collect_block_images(inner, out),
            Block::List { items, .. } => {
                for item in items {
                    collect_block_images(item, out);
                }
            }
            Block::Para(_)
            | Block::Heading(_, _)
            | Block::Code(_)
            | Block::Rule
            | Block::Table(_)
            | Block::Diff(_)
            | Block::Mermaid(_) => {}
        }
    }
}

/// Rewrites every paragraph-level Markdown image `![alt](src)` that has no
/// matching [`PictureNaming::Image`] entry in `pictures` into an ordinary
/// Markdown link (`[alt](src)` or `[src](src)` when `alt` is empty).
///
/// That covers URLs (never fetched, stay clickable links), `data:` URIs, names
/// with no directory, and streaming Messages before `MessagePicturesRead`
/// lands (so a streaming row changes height once when entries arrive). Images
/// inside headings, table cells, links, emphasis, or code blocks are left
/// untouched so Rune keeps them as alt text / code.
pub(crate) fn rewrite_unmatched_images<'a>(
    markdown: &'a str,
    pictures: &[MessagePicture],
) -> Cow<'a, str> {
    if !markdown.contains("![") {
        return Cow::Borrowed(markdown);
    }

    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut in_code_block = 0usize;
    let mut heading_depth = 0usize;
    let mut table_depth = 0usize;
    let mut link_depth = 0usize;
    let mut emph_depth = 0usize;
    let mut image_depth = 0usize;

    struct ActiveImage {
        range: std::ops::Range<usize>,
        dest: String,
        has_alt: bool,
        eligible: bool,
    }
    let mut active: Option<ActiveImage> = None;

    for (event, range) in Parser::new_ext(markdown, MARKDOWN_OPTIONS).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code_block += 1,
            Event::End(TagEnd::CodeBlock) => in_code_block = in_code_block.saturating_sub(1),
            Event::Start(Tag::Heading { .. }) => heading_depth += 1,
            Event::End(TagEnd::Heading(_)) => heading_depth = heading_depth.saturating_sub(1),
            Event::Start(Tag::Table(_)) => table_depth += 1,
            Event::End(TagEnd::Table) => table_depth = table_depth.saturating_sub(1),
            Event::Start(Tag::Link { .. }) => link_depth += 1,
            Event::End(TagEnd::Link) => link_depth = link_depth.saturating_sub(1),
            Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough) => emph_depth += 1,
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => {
                emph_depth = emph_depth.saturating_sub(1);
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                image_depth += 1;
                if image_depth == 1 {
                    let liftable = in_code_block == 0
                        && heading_depth == 0
                        && table_depth == 0
                        && link_depth == 0
                        && emph_depth == 0;
                    let has_dest = !dest_url.is_empty();
                    let has_entry = has_dest
                        && pictures.iter().any(|entry| {
                            entry.named_as() == PictureNaming::Image
                                && entry.name() == dest_url.as_ref()
                        });
                    active = Some(ActiveImage {
                        range,
                        dest: dest_url.into_string(),
                        has_alt: false,
                        eligible: liftable && has_dest && !has_entry,
                    });
                }
            }
            Event::End(TagEnd::Image) => {
                if image_depth == 1
                    && let Some(image) = active.take()
                    && image.eligible
                    && markdown.get(image.range.start..image.range.start + 2) == Some("![")
                {
                    if image.has_alt {
                        edits.push((image.range.start..image.range.start + 1, String::new()));
                    } else {
                        edits.push((
                            image.range.start..image.range.start + 2,
                            format!("[{}", escape_link_label(&image.dest)),
                        ));
                    }
                }
                image_depth = image_depth.saturating_sub(1);
            }
            Event::Text(text) | Event::Code(text) if image_depth >= 1 => {
                if let Some(image) = active.as_mut()
                    && !text.trim().is_empty()
                {
                    image.has_alt = true;
                }
            }
            _ => {}
        }
    }

    if edits.is_empty() {
        return Cow::Borrowed(markdown);
    }

    let mut out = String::with_capacity(markdown.len());
    let mut cursor = 0usize;
    for (range, replacement) in edits {
        if range.start < cursor {
            continue;
        }
        out.push_str(&markdown[cursor..range.start]);
        out.push_str(&replacement);
        cursor = range.end;
    }
    out.push_str(&markdown[cursor..]);
    Cow::Owned(out)
}

fn escape_link_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for ch in label.chars() {
        match ch {
            '[' | ']' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Has `markdown` draw each image as `frame` draws it: handed what Rune would draw, its place among the images drawn,
/// and how it was written. `picture` answers, of an image's address, whether it is one of the caller's, and the picture
/// to draw of it where there is one; an address that is not is left to Rune, and counted no place.
pub(crate) fn framed_images(
    markdown: Markdown,
    sentinel: rune::Image,
    picture: impl Fn(&str) -> Option<Option<rune::Image>> + 'static,
    frame: impl Fn(El, usize, &rune_kit::ImageFrame<'_>) -> El + 'static,
) -> Markdown {
    let occurrence = Cell::new(0usize);
    markdown
        // Workaround for Rune: return the synchronously ready 1×1 transparent sentinel where there is no picture yet, so
        // `image_frame` runs and puts the caller's own frame (loading, failed, a link) in its place instead of Rune's
        // broken-image placeholder. Removed once `rune_kit::Markdown` invokes `image_frame` (or a missing/loading-image
        // callback) when `images(src)` returns `None` or an unready/errored `Image`.
        .images(move |src: &str| Some(picture(src)?.unwrap_or_else(|| sentinel.clone())))
        .image_frame(move |image, written| {
            let place = occurrence.get();
            occurrence.set(place + 1);
            // Workaround for Rune: wrap in an outer block container because `rune_kit::Markdown` overwrites the
            // top-level key on the element returned by `image_frame` with its own `b{i}` block key; keeping the caller's
            // keyed element inside preserves its key, natural width, role, and label. Removed once `rune_kit::Markdown`
            // preserves a caller-supplied key on `image_frame`'s returned element.
            col()
                .w_full()
                .min_w(0.0)
                .child(frame(image, place, written))
        })
}

/// Builds one Markdown chunk of an Agent Message (the whole message on the
/// fast path, or one prose segment around inline `shaman-visual` placements),
/// wiring Mermaid rendering, inline picture framing, and safe link handling.
#[allow(clippy::too_many_arguments)]
fn build_agent_markdown_chunk(
    chunk_markdown: &str,
    row_key: &str,
    element_key: String,
    message: &Message,
    session: &SessionReference,
    selected: Option<&str>,
    origin: &Outlook,
    markdown_style: &MarkdownStyle,
    copy_frames: crate::markdown_copy::CopyFrames<'_>,
    syntax: &SyntaxTheme,
    window: &Window,
    picture_occurrence_offset: usize,
    mermaid_index_offset: usize,
) -> El {
    let kit = copy_frames.kit;
    let streaming = message.status == shaman_protocol::MessageStatus::Streaming;
    let rewritten = rewrite_unmatched_images(chunk_markdown, &message.pictures);
    let mut labels = BTreeMap::new();
    let mentions = shaman_client_model::model_mention::spans(&rewritten).map(|range| {
        let reference = &rewritten[range.clone()];
        if let Some(label) = window.model.model_mention_label(reference) {
            labels.insert(reference.to_owned(), markdown_literal(&label));
        }
        let highlight = rune_kit::markdown::Highlight::new()
            .bg(kit.c.info.bg)
            .fg(kit.c.info.fg)
            .radius(5.0)
            .key(format!("{element_key}-model-{}", range.start));
        (range, highlight)
    });
    let mut md = Markdown::new(rewritten.as_ref())
        .highlights(mentions)
        .style(markdown_style.clone())
        .selectable(true)
        .copy_source(window.copies_markdown_selection())
        .streaming(streaming)
        .on_link_tx(|window: &mut Window, url: &str, tx: &mut Tx| {
            window.open_markdown_link(url, tx);
        })
        .on_link_secondary(|window: &mut Window, url: &str, press, tx: &mut Tx| {
            window.offer_copy(press, Some(url.to_owned()), tx);
        });

    if !labels.is_empty() {
        // Rune can parse just a streaming tail. Match again within that slice
        // so the highlights and Markdown copy still use original byte offsets.
        let labels = Rc::new(labels);
        let lookup = labels.clone();
        let transform = rune_kit::InputTransform::new(move |slice| {
            shaman_client_model::model_mention::spans(slice)
                .filter_map(|span| {
                    let label = lookup.get(&slice[span.clone()])?;
                    Some(rune_kit::InputEdit::new(span, label.clone()))
                })
                .collect()
        })
        .key(labels);
        let body = rune::TextStyle {
            line_height: kit.text_size(22.4),
            ..kit.ty.body.family(crate::icons::WITH_SYMBOLS)
        };
        md = md
            .input_transform(transform)
            .style(markdown_style.clone().body_font(body));
    }

    md = crate::mermaid::apply(
        md,
        rewritten.as_ref(),
        crate::mermaid::MermaidContext {
            scope: crate::mermaid::transcript_scope(session, row_key),
            key_prefix: row_key,
            index_offset: mermaid_index_offset,
            streaming,
            transcript_focus: Some(crate::mermaid::TranscriptFocusContext { session, selected }),
            markdown_style,
            syntax,
            copy_frames: Some(copy_frames),
            kit,
        },
        window,
    );

    if !message.pictures.is_empty() {
        let entries: Rc<[MessagePicture]> = Rc::from(message.pictures.as_slice());
        let ready_by_name: Rc<Vec<(String, rune::Image)>> = Rc::new(
            entries
                .iter()
                .filter(|entry| entry.named_as() == PictureNaming::Image)
                .filter_map(|entry| {
                    let descriptor = entry.kept()?;
                    readable_dimensions(descriptor)?;
                    let PictureState::Ready(image) = window.pictures.state_of(&descriptor.id)
                    else {
                        return None;
                    };
                    Some((entry.name().to_owned(), image.clone()))
                })
                .collect(),
        );
        let failed_ids: Rc<HashSet<AttachmentId>> = Rc::new(
            entries
                .iter()
                .filter_map(|entry| entry.kept().map(|descriptor| &descriptor.id))
                .filter(|id| matches!(window.pictures.state_of(id), PictureState::Failed))
                .cloned()
                .collect(),
        );

        let lookup_entries = entries.clone();
        let lookup_ready = ready_by_name.clone();
        let frame_entries = entries;
        let frame_ready = ready_by_name;
        let frame_failed = failed_ids;
        let frame_kit = kit.clone();
        let frame_row = row_key.to_owned();
        let frame_origin = origin.clone();
        let message_id = message.id;
        md = framed_images(
            md,
            window.pictures.sentinel(),
            move |src| {
                let entry = lookup_entries.iter().find(|entry| {
                    entry.named_as() == PictureNaming::Image && entry.name() == src
                })?;
                Some(
                    lookup_ready
                        .iter()
                        .find(|(name, _)| name == entry.name())
                        .map(|(_, image)| image.clone()),
                )
            },
            move |image_el, local_index, frame| {
                let index = picture_occurrence_offset + local_index;
                let key = inline_image_key(&frame_row, index);
                let label = accessible_name(Some(frame.alt), frame.src);
                let Some(entry) = frame_entries.iter().find(|entry| {
                    entry.named_as() == PictureNaming::Image && entry.name() == frame.src
                }) else {
                    return image_el.key(key).role("image").label(label);
                };

                let Some(descriptor) = entry.kept() else {
                    return one_line_reason_frame(
                        key,
                        label,
                        not_kept_words(entry.reason_not_kept()),
                        &frame_kit,
                    );
                };

                if let Some(over) = descriptor_oversize(descriptor) {
                    return one_line_reason_frame(key, label, over.words(), &frame_kit);
                }

                let Some(dimensions) = readable_dimensions(descriptor) else {
                    return one_line_reason_frame(key, label, not_kept_words(None), &frame_kit);
                };

                let source = PictureSource::MessageImage {
                    message_id,
                    occurrence: index,
                };

                if frame_ready.iter().any(|(name, _)| name == entry.name()) {
                    return image_el
                        .key(key)
                        .role("image")
                        .label(label)
                        .cursor(Cursor::ZoomIn)
                        .on_press(move |window: &mut Window, tx: &mut Tx| {
                            window.open_viewer(source.clone(), tx);
                        });
                }

                if frame_failed.contains(&descriptor.id) {
                    return failed_inline_frame(
                        key,
                        label,
                        dimensions,
                        frame_origin.clone(),
                        descriptor.id.clone(),
                        &frame_kit,
                    );
                }

                loading_inline_frame(key, label, dimensions, source, &frame_kit)
            },
        );
    }

    md.build(kit)
        // As built, a Markdown is a selection group of its own and a drag would stop at its end.
        .selection_group(false)
        .key(element_key)
        .w_full()
        .min_w(0.0)
}

/// Builds an Agent Message's Markdown, any inline `shaman-visual` placements or
/// unresolved visual labels between paragraphs, and any deduplicated
/// link/code-span picture tiles standing beneath it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn agent_message_view(
    row_key: &str,
    message: &Message,
    session: &SessionReference,
    selected: Option<&str>,
    origin: Outlook,
    markdown_style: &MarkdownStyle,
    copy_frames: crate::markdown_copy::CopyFrames<'_>,
    syntax: &SyntaxTheme,
    window: &Window,
) -> El {
    let kit = copy_frames.kit;
    let body = if may_mention_visual_uri(&message.content) {
        let session_visuals = window
            .model
            .open()
            .snapshot()
            .map(SessionVisuals::of)
            .unwrap_or_default();
        let segments = segment_agent_message_visuals(&message.content, &session_visuals);
        if segments_have_visual_changes(&message.content, &segments) {
            let mut container = col()
                .key(crate::transcript::text_key(row_key))
                .w_full()
                .min_w(0.0)
                .gap(8.0);
            let mut visual_index = 0usize;
            let mut unresolved_index = 0usize;
            let mut picture_offset = 0usize;
            let mut mermaid_offset = 0usize;
            for (seg_idx, segment) in segments.into_iter().enumerate() {
                let seg_key = crate::visuals::segment_key(row_key, seg_idx);
                match segment.kind {
                    MessageVisualSegmentKind::Markdown(chunk) => {
                        let chunk_images = if message.pictures.is_empty() {
                            0
                        } else {
                            let rewritten = rewrite_unmatched_images(&chunk, &message.pictures);
                            drawn_images(rewritten.as_ref()).len()
                        };
                        let chunk_code_blocks = crate::mermaid::count_code_blocks(&chunk);
                        let chunk_copy_frames = crate::markdown_copy::CopyFrames {
                            owner: &seg_key,
                            active: window.markdown_copy.active_for_owner(&seg_key),
                            ..copy_frames
                        };
                        let chunk_el = build_agent_markdown_chunk(
                            &chunk,
                            row_key,
                            seg_key.clone(),
                            message,
                            session,
                            selected,
                            &origin,
                            markdown_style,
                            chunk_copy_frames,
                            syntax,
                            window,
                            picture_offset,
                            mermaid_offset,
                        );
                        picture_offset += chunk_images;
                        mermaid_offset += chunk_code_blocks;
                        container = container.child(chunk_el);
                    }
                    MessageVisualSegmentKind::Visual(placed) => {
                        let card_key = crate::visuals::inline_card_key(row_key, visual_index);
                        let expand_key = crate::visuals::inline_expand_key(row_key, visual_index);
                        visual_index += 1;
                        let card = crate::visuals::inline_card(
                            &card_key,
                            &expand_key,
                            session,
                            &placed.visual,
                            &placed.label,
                            kit,
                            window,
                        );
                        container =
                            container.child(el().key(seg_key).w_full().min_w(0.0).child(card));
                    }
                    MessageVisualSegmentKind::Unresolved(unresolved) => {
                        let card_key =
                            crate::visuals::unresolved_card_key(row_key, unresolved_index);
                        unresolved_index += 1;
                        let card = crate::visuals::unresolved_card(&card_key, &unresolved, kit);
                        container =
                            container.child(el().key(seg_key).w_full().min_w(0.0).child(card));
                    }
                }
            }
            container
        } else {
            build_agent_markdown_chunk(
                &message.content,
                row_key,
                crate::transcript::text_key(row_key),
                message,
                session,
                selected,
                &origin,
                markdown_style,
                copy_frames,
                syntax,
                window,
                0,
                0,
            )
        }
    } else {
        build_agent_markdown_chunk(
            &message.content,
            row_key,
            crate::transcript::text_key(row_key),
            message,
            session,
            selected,
            &origin,
            markdown_style,
            copy_frames,
            syntax,
            window,
            0,
            0,
        )
    };

    if message.pictures.is_empty() {
        return body;
    }

    let rewritten = rewrite_unmatched_images(&message.content, &message.pictures);
    let drawn = drawn_images(rewritten.as_ref());
    let drawn_names: HashSet<&str> = drawn.iter().map(|(src, _)| src.as_str()).collect();
    let tiles = message_tiles(&message.pictures, &drawn_names);
    if tiles.is_empty() {
        return body;
    }

    let tile_specs: Vec<TileSpec<'_>> = tiles
        .into_iter()
        .enumerate()
        .map(|(index, tile)| TileSpec {
            key: message_tile_key(row_key, index),
            name: accessible_name(None, tile.name),
            descriptor: Some(tile.descriptor),
            source: Some(PictureSource::MessageTile {
                message_id: message.id,
                attachment_id: tile.descriptor.id.clone(),
            }),
        })
        .collect();

    col()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(body)
        .child(tiles_row(&tile_specs, origin, kit, window))
}

/// One thumbnail tile in a Prompt's Attachments or beneath an Agent Message.
pub(crate) struct TileSpec<'a> {
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) descriptor: Option<&'a AttachmentDescriptor>,
    pub(crate) source: Option<PictureSource>,
}

/// Draws a wrapping row of Attachment thumbnails or Message link/code-span
/// tiles: 220 pt wide alone, 116 pt wide among others, cropped to fill.
pub(crate) fn tiles_row(tiles: &[TileSpec<'_>], origin: Outlook, kit: &Kit, window: &Window) -> El {
    let alone = tiles.len() == 1;
    let (width, height) = if alone {
        (TILE_ALONE_WIDTH, TILE_ALONE_HEIGHT)
    } else {
        (TILE_MULTI_SIZE, TILE_MULTI_SIZE)
    };
    let mut strip = row().flex_wrap().gap(8.0).min_w(0.0);
    for tile in tiles {
        strip = strip.child(drawn_tile(tile, width, height, &origin, kit, window));
    }
    strip
}

fn drawn_tile(
    tile: &TileSpec<'_>,
    width: f32,
    height: f32,
    origin: &Outlook,
    kit: &Kit,
    window: &Window,
) -> El {
    let Some(descriptor) = tile.descriptor else {
        return tile_message_frame(
            &tile.key,
            &tile.name,
            not_kept_words(None),
            width,
            height,
            kit,
        );
    };
    if let Some(over) = descriptor_oversize(descriptor) {
        return tile_message_frame(&tile.key, &tile.name, over.words(), width, height, kit);
    }
    if readable_dimensions(descriptor).is_none() {
        return tile_message_frame(
            &tile.key,
            &tile.name,
            not_kept_words(None),
            width,
            height,
            kit,
        );
    }

    match window.pictures.state_of(&descriptor.id) {
        PictureState::Ready(image) => {
            let mut el = el()
                .key(tile.key.clone())
                .size(width, height)
                .radius(kit.radius.md)
                .border(1.0, kit.c.border_muted)
                .pixels_fit(image.pixels(), SurfaceFit::Fill)
                .role("image")
                .label(tile.name.clone());
            if let Some(source) = tile.source.clone() {
                el = el
                    .cursor(Cursor::ZoomIn)
                    .on_press(move |window: &mut Window, tx: &mut Tx| {
                        window.open_viewer(source.clone(), tx);
                    });
            }
            el
        }
        PictureState::Failed => {
            let id = descriptor.id.clone();
            let retry_origin = origin.clone();
            let retry = Button::new(crate::transcript::TRY_AGAIN)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(move |window: &mut Window| {
                    window.retry_picture(retry_origin.clone(), id.clone());
                })
                .build(kit)
                .key(retry_key(&tile.key))
                .tab_index(-1)
                .preserve_focus_on_press(true);
            col()
                .key(tile.key.clone())
                .size(width, height)
                .center()
                .gap(6.0)
                .padding(8.0)
                .radius(kit.radius.md)
                .fill(kit.c.layer_01)
                .border(1.0, kit.c.border_base)
                .role("image")
                .label(tile.name.clone())
                .child(retry)
        }
        PictureState::Loading => {
            let mut frame = col()
                .key(tile.key.clone())
                .size(width, height)
                .center()
                .radius(kit.radius.md)
                .fill(kit.c.layer_01)
                .border(1.0, kit.c.border_base)
                .role("image")
                .label(tile.name.clone())
                .child(Spinner::new().size(16.0).color(kit.c.icon_muted).build(kit));
            if let Some(source) = tile.source.clone() {
                frame = frame.cursor(Cursor::ZoomIn).on_press(
                    move |window: &mut Window, tx: &mut Tx| {
                        window.open_viewer(source.clone(), tx);
                    },
                );
            }
            frame
        }
    }
}

/// A kept Picture's loading frame at the exact natural size (up to column
/// width, preserving aspect ratio) its entry reports, so arriving bytes never
/// shift row height.
pub(crate) fn loading_inline_frame(
    key: String,
    label: String,
    dimensions: [u32; 2],
    source: PictureSource,
    kit: &Kit,
) -> El {
    let (w, h) = (dimensions[0] as f32, dimensions[1] as f32);
    col()
        .key(key)
        .w_full()
        .max_w(w)
        .aspect_ratio(w / h)
        .center()
        .radius(4.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("image")
        .label(label)
        .cursor(Cursor::ZoomIn)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.open_viewer(source.clone(), tx);
        })
        .child(Spinner::new().size(16.0).color(kit.c.icon_muted).build(kit))
}

/// A kept Picture's frame after a failed fetch: keeps the exact natural size
/// and offers `"Try again"`.
pub(crate) fn failed_inline_frame(
    key: String,
    label: String,
    dimensions: [u32; 2],
    origin: Outlook,
    id: AttachmentId,
    kit: &Kit,
) -> El {
    let (w, h) = (dimensions[0] as f32, dimensions[1] as f32);
    let retry = Button::new(crate::transcript::TRY_AGAIN)
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window| {
            window.retry_picture(origin.clone(), id.clone());
        })
        .build(kit)
        .key(retry_key(&key))
        .tab_index(-1)
        .preserve_focus_on_press(true);
    col()
        .key(key)
        .w_full()
        .max_w(w)
        .aspect_ratio(w / h)
        .min_h(44.0)
        .center()
        .gap(8.0)
        .padding(12.0)
        .radius(4.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("image")
        .label(label)
        .child(retry)
}

/// One-line frame for an image not kept or a picture exceeding 8,192 px on
/// either side.
pub(crate) fn one_line_reason_frame(key: String, label: String, reason: &str, kit: &Kit) -> El {
    row()
        .key(key)
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("image")
        .label(format!("{label}: {reason}"))
        .child(icon(kit.glyph.circle_x, 14.0).color(kit.c.icon_muted))
        .child(
            text(reason.to_owned())
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap()
                .min_w(0.0),
        )
}

fn tile_message_frame(
    key: &str,
    label: &str,
    message: &str,
    width: f32,
    height: f32,
    kit: &Kit,
) -> El {
    col()
        .key(key.to_owned())
        .size(width, height)
        .center()
        .padding(10.0)
        .radius(kit.radius.md)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("image")
        .label(format!("{label}: {message}"))
        .child(
            text(message.to_owned())
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap()
                .min_w(0.0),
        )
}

/// Catalog display names are plain text, even inside a Markdown reply.
fn markdown_literal(label: &str) -> String {
    let mut result = String::with_capacity(label.len());
    for c in label.chars() {
        if c.is_ascii_punctuation() {
            result.push('\\');
        }
        result.push(if c.is_control() { ' ' } else { c });
    }
    result
}
