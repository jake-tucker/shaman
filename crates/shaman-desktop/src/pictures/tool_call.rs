//! Tool Call pictures, grouped not-kept lines, and unentered omitted-parts
//! notes drawn beneath an opened Tool Call row (spec E9 / ADR-0088).

use rune::{Cursor, El, Tx, col, el, text};
use rune_kit::Kit;
use shaman_client_model::pictures::{
    PictureSource, descriptor_oversize, not_kept_words, omitted_parts_note, readable_dimensions,
    tool_call_not_kept_lines, tool_call_picture_name, unentered_omitted_parts,
};
use shaman_protocol::{Activity, Outlook};

use super::markdown::{failed_inline_frame, loading_inline_frame, one_line_reason_frame};
use super::{
    PictureState, tool_call_not_kept_key, tool_call_omitted_parts_key, tool_call_picture_key,
};
use crate::window::Window;

/// Builds what a Tool Call's opened row draws after its output:
/// - each kept Picture at its natural size up to column width (or loading /
///   failed / oversize frame), opening in the full-window viewer on press;
/// - one plain line of words (and no frame) per distinct reason among not-kept
///   entries;
/// - one plain line counting any non-text parts that have no Picture entry
///   (including legacy Tool Calls and older Remotes whose `pictures` is empty).
///
/// Returns `None` for non-Tool-Call activities or Tool Calls with neither
/// pictures nor unentered omitted parts.
pub(crate) fn view_under_row(
    unit_key: &str,
    activity: &Activity,
    origin: &Outlook,
    kit: &Kit,
    window: &Window,
) -> Option<El> {
    let Activity::ToolCall {
        id,
        name,
        omitted_parts,
        pictures,
        ..
    } = activity
    else {
        return None;
    };

    let mut children: Vec<El> = Vec::new();
    let label = tool_call_picture_name(name);

    for (index, outcome) in pictures.iter().enumerate() {
        let Some(descriptor) = outcome.kept_picture() else {
            continue;
        };
        let key = tool_call_picture_key(unit_key, index);

        if let Some(over) = descriptor_oversize(descriptor) {
            children.push(one_line_reason_frame(key, label.clone(), over.words(), kit));
            continue;
        }

        let Some(dimensions) = readable_dimensions(descriptor) else {
            children.push(one_line_reason_frame(
                key,
                label.clone(),
                not_kept_words(None),
                kit,
            ));
            continue;
        };

        let source = PictureSource::ToolCall {
            activity_id: *id,
            index,
        };
        let item = match window.pictures.state_of(&descriptor.id) {
            PictureState::Ready(image) => {
                let width = image.size().map_or(dimensions[0] as f32, |[w, _]| w as f32);
                el().key(key)
                    .w_full()
                    .max_w(width)
                    .pixels(image.pixels())
                    .radius(4.0)
                    .role("image")
                    .label(label.clone())
                    .cursor(Cursor::ZoomIn)
                    .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
                        window.open_viewer(source.clone(), tx);
                    })
            }
            PictureState::Failed => failed_inline_frame(
                key,
                label.clone(),
                dimensions,
                origin.clone(),
                descriptor.id.clone(),
                kit,
            ),
            PictureState::Loading => {
                loading_inline_frame(key, label.clone(), dimensions, source, kit)
            }
        };
        children.push(item);
    }

    for (index, line) in tool_call_not_kept_lines(pictures).into_iter().enumerate() {
        children.push(
            text(line)
                .key(tool_call_not_kept_key(unit_key, index))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .selectable(true)
                .wrap()
                .min_w(0.0),
        );
    }

    let unentered = unentered_omitted_parts(*omitted_parts, pictures);
    if unentered > 0 {
        children.push(
            text(omitted_parts_note(unentered))
                .key(tool_call_omitted_parts_key(unit_key))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .selectable(true)
                .wrap()
                .min_w(0.0),
        );
    }

    if children.is_empty() {
        return None;
    }

    let mut stack = col().w_full().min_w(0.0).gap(6.0);
    for child in children {
        stack = stack.child(child);
    }
    Some(stack)
}
