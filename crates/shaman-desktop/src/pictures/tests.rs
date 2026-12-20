use std::sync::Arc;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::attachments::ThumbnailRequest;
use shaman_client_model::events::SessionEvent;
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Event, RuntimeEvent};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, AttachmentBinding, AttachmentDescriptor, AttachmentId,
    AttachmentKind, GroupPosture, Message, MessageId, MessagePicture, MessageRole, MessageStatus,
    Outlook, PictureNaming, PictureNotKept, PictureOutcome, SessionChange, SessionRevision,
    SessionSnapshot, SessionUpdate, TextSpan, TranscriptItem, Turn, TurnId, TurnStatus,
};

use super::assets::{animated_gif, animated_webp, solid_png};
use super::markdown::{drawn_images, rewrite_unmatched_images};
use super::{
    TILE_ALONE_WIDTH, TILE_MULTI_SIZE, VIEWER_IMAGE_KEY, VIEWER_PILL_TEXT_KEY, VIEWER_RETRY_KEY,
    VIEWER_SCRIM_KEY, attachment_tile_key, inline_image_key, message_tile_key, retry_key,
    tool_call_not_kept_key, tool_call_omitted_parts_key, tool_call_picture_key,
};
use crate::fixtures;
use crate::run::{Ask, Handed};
use crate::start::StartEvent;
use crate::testing::{
    Opening, asked, element, find, hand, land, pose, press, rect, running, said_by, settings_as,
    text_of,
};
use crate::window::Window;

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

fn hand_thumbnail(
    rt: &mut Runtime<Window>,
    ticket: u64,
    request: ThumbnailRequest,
    attachment_id: AttachmentId,
    bytes: Option<Vec<u8>>,
) {
    land(
        rt,
        StartEvent::Handed(Box::new(Handed::for_tests(
            ticket,
            Event::Thumbnail {
                request,
                attachment_id,
                at: (),
                drawable: bytes.map(Arc::from),
            },
        ))),
    );
}

fn descriptor(id: &str, width: u32, height: u32) -> AttachmentDescriptor {
    AttachmentDescriptor {
        id: AttachmentId::new(id),
        kind: AttachmentKind::Image { width, height },
        mime_type: "image/png".to_owned(),
        byte_length: 256,
    }
}

fn descriptor_for_bytes(bytes: &[u8], width: u32, height: u32, mime: &str) -> AttachmentDescriptor {
    AttachmentDescriptor {
        id: AttachmentId::of_bytes(bytes),
        kind: AttachmentKind::Image { width, height },
        mime_type: mime.to_owned(),
        byte_length: bytes.len() as u64,
    }
}

fn session_snapshot(
    attachments: Vec<AttachmentDescriptor>,
    messages: Vec<Message>,
) -> SessionSnapshot {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Pictures test");
    let turn_ids: Vec<TurnId> = {
        let mut seen = Vec::new();
        for msg in &messages {
            if !seen.contains(&msg.turn_id) {
                seen.push(msg.turn_id);
            }
        }
        seen
    };
    snapshot.turns = turn_ids
        .into_iter()
        .map(|id| Turn {
            id,
            prompt_id: None,
            compaction_requested: None,
            agent: None,
            status: TurnStatus::Completed,
            started_at: None,
            settled_at: None,
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        })
        .collect();
    snapshot.transcript = messages
        .iter()
        .map(|message| TranscriptItem::Message {
            message_id: message.id,
        })
        .collect();
    snapshot.messages = messages;
    snapshot.attachments = attachments;
    snapshot
}

fn user_message(turn_id: TurnId, content: &str, bindings: Vec<AttachmentBinding>) -> Message {
    Message {
        id: MessageId::new(),
        turn_id,
        role: MessageRole::User,
        status: MessageStatus::Completed,
        content: content.to_owned(),
        model: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: bindings,
        pictures: Vec::new(),
        truncated: false,
        author: None,
    }
}

fn agent_message(
    turn_id: TurnId,
    content: &str,
    pictures: Vec<MessagePicture>,
    status: MessageStatus,
) -> Message {
    Message {
        id: MessageId::new(),
        turn_id,
        role: MessageRole::Agent,
        status,
        content: content.to_owned(),
        model: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        pictures,
        truncated: false,
        author: None,
    }
}

fn primary_mods(platform: crate::platform::Platform) -> Mods {
    match platform {
        crate::platform::Platform::Mac => Mods {
            cmd: true,
            ..Mods::default()
        },
        crate::platform::Platform::Windows | crate::platform::Platform::Linux => Mods {
            ctrl: true,
            ..Mods::default()
        },
    }
}

fn thumbnail_asks(replies: &mut Replies) -> Vec<(ThumbnailRequest, AttachmentId)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Thumbnail {
                request,
                attachment_id,
                ..
            } => Some((request, attachment_id)),
            _ => None,
        })
        .collect()
}

fn open_running(snapshot: SessionSnapshot) -> (Runtime<Window>, Replies, crate::os::Recorded) {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let mut replies = running(&mut rt);
    let _ = asked(&mut replies);
    rt.update(|window, _| fixtures::open(window, snapshot));
    rt.frame(0.0);
    (rt, replies, opened.recorded)
}

#[test]
fn scenes_draw_one_tile_several_tiles_and_no_tile_when_drawn_as_image() {
    let mut rt = Opening::new().open().rt;

    // 1. One tile scene: lone Prompt Attachment (220 pt) + lone Message tile (220 pt).
    pose(&mut rt, "pictures-one-tile");
    let messages = rt.state.model.open().snapshot().unwrap().messages.clone();
    let user_row = UnitKey::Message(messages[0].id).to_string();
    let agent_row = UnitKey::Message(messages[1].id).to_string();
    assert_eq!(
        rect(&rt, &attachment_tile_key(&user_row, 0)).w,
        TILE_ALONE_WIDTH
    );
    assert_eq!(
        rect(&rt, &message_tile_key(&agent_row, 0)).w,
        TILE_ALONE_WIDTH
    );
    assert!(find(&rt, &message_tile_key(&agent_row, 1)).is_none());

    // 2. Several tiles scene: 2 Prompt Attachments (116 pt each) + 3 deduplicated Message tiles (116 pt each).
    pose(&mut rt, "pictures-several-tiles");
    let messages = rt.state.model.open().snapshot().unwrap().messages.clone();
    let user_row = UnitKey::Message(messages[0].id).to_string();
    let agent_row = UnitKey::Message(messages[1].id).to_string();
    assert_eq!(
        rect(&rt, &attachment_tile_key(&user_row, 0)).w,
        TILE_MULTI_SIZE
    );
    assert_eq!(
        rect(&rt, &attachment_tile_key(&user_row, 1)).w,
        TILE_MULTI_SIZE
    );
    for i in 0..3 {
        assert_eq!(
            rect(&rt, &message_tile_key(&agent_row, i)).w,
            TILE_MULTI_SIZE
        );
    }
    assert!(
        find(&rt, &message_tile_key(&agent_row, 3)).is_none(),
        "repeated picture name must deduplicate to one tile"
    );
    assert_eq!(
        element(&rt, &message_tile_key(&agent_row, 0))
            .label
            .as_deref(),
        Some("first.png")
    );
    assert_eq!(
        element(&rt, &message_tile_key(&agent_row, 1))
            .label
            .as_deref(),
        Some("second.png")
    );
    assert_eq!(
        element(&rt, &message_tile_key(&agent_row, 2))
            .label
            .as_deref(),
        Some("third.png")
    );

    // 3. Inline image + link to same Picture: inline image drawn at own size, ZERO tiles beneath.
    pose(&mut rt, "pictures-inline-no-tile");
    let messages = rt.state.model.open().snapshot().unwrap().messages.clone();
    let agent_row = UnitKey::Message(messages[1].id).to_string();
    let inline = element(&rt, &inline_image_key(&agent_row, 0));
    assert_eq!(inline.rect[2], 420.0);
    assert_eq!(inline.label.as_deref(), Some("Architecture diagram"));
    assert!(
        find(&rt, &message_tile_key(&agent_row, 0)).is_none(),
        "no tile where the same Message already draws the Picture as an image"
    );
    // Link stays a link in the Markdown text.
    let md_text = text_of(&rt, &crate::transcript::text_key(&agent_row));
    assert!(md_text.contains("docs/architecture.png"));

    // 4. States scene draws loading, failed ("Try again"), not-kept, oversize, and URL link.
    pose(&mut rt, "pictures-states");
    let messages = rt.state.model.open().snapshot().unwrap().messages.clone();
    let agent_row = UnitKey::Message(messages[1].id).to_string();
    assert!(find(&rt, &inline_image_key(&agent_row, 0)).is_some());
    assert!(find(&rt, &retry_key(&inline_image_key(&agent_row, 1))).is_some());
    assert_eq!(
        said_by(&rt, &inline_image_key(&agent_row, 2)).as_deref(),
        Some("Picture not found")
    );
    assert_eq!(
        said_by(&rt, &inline_image_key(&agent_row, 3)).as_deref(),
        Some("Too tall to show")
    );

    // 5. Viewer scene shows the scrim, image, zoom bar, and pill.
    pose(&mut rt, "pictures-viewer");
    assert!(find(&rt, VIEWER_SCRIM_KEY).is_some());
    assert!(find(&rt, VIEWER_IMAGE_KEY).is_some());
    assert_eq!(text_of(&rt, VIEWER_PILL_TEXT_KEY), "Revenue chart · 2 of 3");
}

#[test]
fn not_kept_reasons_and_unknown_fallback_render_exact_spec_words() {
    let turn_id = TurnId::new();
    let cases = [
        ("a.png", PictureNotKept::NoFile, "Picture not found"),
        (
            "b.png",
            PictureNotKept::NotAnImage,
            "Not a PNG, JPEG, GIF or WebP picture",
        ),
        ("c.png", PictureNotKept::TooLarge, "Too large to show"),
        ("d.png", PictureNotKept::Unreadable, "Could not be read"),
        (
            "e.png",
            PictureNotKept::TooMany,
            "Too many pictures in one message",
        ),
        ("f.png", PictureNotKept::Unknown, "Could not be shown"),
    ];
    let content = cases
        .iter()
        .map(|(path, _, _)| format!("![](docs/{path})"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let pictures = cases
        .iter()
        .map(|(path, reason, _)| {
            MessagePicture::new(
                format!("docs/{path}"),
                PictureNaming::Image,
                PictureOutcome::not_kept(*reason),
            )
        })
        .collect();
    let msg = agent_message(turn_id, &content, pictures, MessageStatus::Completed);
    let row_key = UnitKey::Message(msg.id).to_string();
    let (rt, mut replies, _) = open_running(session_snapshot(Vec::new(), vec![msg]));

    for (index, (_, _, expected)) in cases.iter().enumerate() {
        let key = inline_image_key(&row_key, index);
        assert_eq!(said_by(&rt, &key).as_deref(), Some(*expected));
    }
    assert!(
        thumbnail_asks(&mut replies).is_empty(),
        "not-kept images must never fetch bytes"
    );
}

#[test]
fn picture_past_8192_px_shows_frame_never_fetches_and_is_excluded_from_viewer() {
    let turn_id = TurnId::new();
    let tall = descriptor("tall-id", 600, 8_193);
    let wide = descriptor("wide-id", 8_193, 600);
    let ok_bytes = solid_png(200, 120, [40, 120, 200]);
    let ok = descriptor_for_bytes(&ok_bytes, 200, 120, "image/png");

    let msg = agent_message(
        turn_id,
        "![Tall](docs/tall.png)\n\n![Wide](docs/wide.png)\n\n![Good](docs/good.png)",
        vec![
            MessagePicture::new(
                "docs/tall.png",
                PictureNaming::Image,
                PictureOutcome::kept(tall),
            ),
            MessagePicture::new(
                "docs/wide.png",
                PictureNaming::Image,
                PictureOutcome::kept(wide),
            ),
            MessagePicture::new(
                "docs/good.png",
                PictureNaming::Image,
                PictureOutcome::kept(ok.clone()),
            ),
        ],
        MessageStatus::Completed,
    );
    let row_key = UnitKey::Message(msg.id).to_string();
    let (rt, mut replies, _) = open_running(session_snapshot(Vec::new(), vec![msg]));

    assert_eq!(
        said_by(&rt, &inline_image_key(&row_key, 0)).as_deref(),
        Some("Too tall to show")
    );
    assert_eq!(
        said_by(&rt, &inline_image_key(&row_key, 1)).as_deref(),
        Some("Too wide to show")
    );

    let fetches = thumbnail_asks(&mut replies);
    assert_eq!(
        fetches.iter().map(|(_, id)| id).collect::<Vec<_>>(),
        vec![&ok.id],
        "only the readable picture may be fetched; >8192px pictures must never be fetched"
    );
    assert_eq!(
        rt.state
            .session_gallery()
            .into_iter()
            .map(|item| item.attachment_id)
            .collect::<Vec<_>>(),
        vec![ok.id],
        "oversize pictures must not enter the viewer gallery"
    );
}

#[test]
fn streaming_image_stays_a_link_until_entry_lands_then_fetches_and_handles_retry() {
    let turn_id = TurnId::new();
    let png_bytes = solid_png(260, 130, [32, 160, 96]);
    let pic = descriptor_for_bytes(&png_bytes, 260, 130, "image/png");

    // 1. Streaming message: no entry yet -> image is rendered as a link, zero fetches.
    let msg = agent_message(
        turn_id,
        "Look at ![chart](docs/chart.png) and ![web](https://example.com/a.png).",
        Vec::new(),
        MessageStatus::Streaming,
    );
    let msg_id = msg.id;
    let row_key = UnitKey::Message(msg_id).to_string();
    let (mut rt, mut replies, _) = open_running(session_snapshot(Vec::new(), vec![msg]));

    assert!(
        find(&rt, &inline_image_key(&row_key, 0)).is_none(),
        "unmatched streaming image renders as a link, not a picture frame"
    );
    assert!(thumbnail_asks(&mut replies).is_empty());

    // 2. Message completes and MessagePicturesRead delivers the kept entry for `docs/chart.png`
    //    (while `https://example.com/a.png` never gets an entry and stays a link).
    let session_id = rt.state.model.open().snapshot().unwrap().session.id;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id,
            revision: SessionRevision(2),
            changes: vec![
                SessionChange::MessageCompleted { message_id: msg_id },
                SessionChange::MessagePicturesRead {
                    message_id: msg_id,
                    pictures: vec![MessagePicture::new(
                        "docs/chart.png",
                        PictureNaming::Image,
                        PictureOutcome::kept(pic.clone()),
                    )],
                },
            ],
        })),
    );
    rt.frame(0.0);

    // Loading frame stands at natural size (260 x 130) immediately before bytes arrive.
    let loading_rect = rect(&rt, &inline_image_key(&row_key, 0));
    assert!((loading_rect.w - 260.0).abs() < 1.0, "{loading_rect:?}");
    assert!((loading_rect.h - 130.0).abs() < 1.0, "{loading_rect:?}");

    let fetches = thumbnail_asks(&mut replies);
    assert_eq!(fetches.len(), 1);
    let (first_req, fetched_id) = fetches[0].clone();
    assert_eq!(fetched_id, pic.id);

    // 3. First fetch fails -> frame keeps size and shows "Try again".
    hand_thumbnail(&mut rt, 2, first_req, pic.id.clone(), None);
    rt.frame(0.0);
    let retry_btn = retry_key(&inline_image_key(&row_key, 0));
    assert!(find(&rt, &retry_btn).is_some());
    let failed_rect = rect(&rt, &inline_image_key(&row_key, 0));
    assert!((failed_rect.w - 260.0).abs() < 1.0);
    assert!((failed_rect.h - 130.0).abs() < 1.0);

    // 4. Pressing "Try again" dispatches a new fetch; landing bytes draws the image at the same size.
    press(&mut rt, &retry_btn);
    let retries = thumbnail_asks(&mut replies);
    assert_eq!(retries.len(), 1);
    let (second_req, retry_id) = retries[0].clone();
    assert_eq!(retry_id, pic.id);

    hand_thumbnail(&mut rt, 3, second_req, pic.id.clone(), Some(png_bytes));
    rt.update(|window, _| window.pictures.wait_all_decoded());
    rt.frame(0.0);

    assert!(find(&rt, &retry_btn).is_none());
    let ready_rect = rect(&rt, &inline_image_key(&row_key, 0));
    assert!((ready_rect.w - 260.0).abs() < 1.0);
    assert!((ready_rect.h - 130.0).abs() < 1.0);
}

#[test]
fn accessible_names_use_alt_text_else_file_name() {
    let turn_id = TurnId::new();
    let bytes = solid_png(160, 100, [90, 90, 200]);
    let pic = descriptor_for_bytes(&bytes, 160, 100, "image/png");
    let msg = agent_message(
        turn_id,
        "![Architecture overview](docs/arch.png)\n\n![](docs/unnamed.png)",
        vec![
            MessagePicture::new(
                "docs/arch.png",
                PictureNaming::Image,
                PictureOutcome::kept(pic.clone()),
            ),
            MessagePicture::new(
                "docs/unnamed.png",
                PictureNaming::Image,
                PictureOutcome::kept(pic.clone()),
            ),
        ],
        MessageStatus::Completed,
    );
    let row_key = UnitKey::Message(msg.id).to_string();
    let (mut rt, _, _) = open_running(session_snapshot(Vec::new(), vec![msg]));
    rt.update(|window, _| window.pictures.seed_ready(pic.id.clone(), bytes));
    rt.frame(0.0);

    assert_eq!(
        element(&rt, &inline_image_key(&row_key, 0))
            .label
            .as_deref(),
        Some("Architecture overview")
    );
    assert_eq!(
        element(&rt, &inline_image_key(&row_key, 1))
            .label
            .as_deref(),
        Some("unnamed.png")
    );
}

#[test]
fn desktop_ignores_image_previews_setting_and_still_draws_pictures() {
    let turn_id = TurnId::new();
    let bytes = solid_png(180, 100, [50, 160, 120]);
    let pic = descriptor_for_bytes(&bytes, 180, 100, "image/png");
    let msg = agent_message(
        turn_id,
        "See `docs/preview.png`.",
        vec![MessagePicture::new(
            "docs/preview.png",
            PictureNaming::CodeSpan,
            PictureOutcome::kept(pic.clone()),
        )],
        MessageStatus::Completed,
    );
    let row_key = UnitKey::Message(msg.id).to_string();
    let (mut rt, _, _) = open_running(session_snapshot(Vec::new(), vec![msg]));
    land(
        &mut rt,
        settings_as(|s| s.transcript.image_previews = false),
    );
    rt.update(|window, _| window.pictures.seed_ready(pic.id.clone(), bytes));
    rt.frame(0.0);

    assert_eq!(
        rect(&rt, &message_tile_key(&row_key, 0)).w,
        TILE_ALONE_WIDTH
    );
}

#[test]
fn viewer_steps_through_attachments_and_pictures_fetches_on_step_zooms_and_esc_fits_then_closes() {
    let turn_id = TurnId::new();
    let att_bytes = solid_png(300, 200, [200, 80, 80]);
    let att = descriptor_for_bytes(&att_bytes, 300, 200, "image/png");
    let inline_bytes = solid_png(400, 300, [80, 200, 80]);
    let inline = descriptor_for_bytes(&inline_bytes, 400, 300, "image/png");
    let tile_bytes = solid_png(320, 240, [80, 80, 200]);
    let tile = descriptor_for_bytes(&tile_bytes, 320, 240, "image/png");

    let user = user_message(
        turn_id,
        "Look at [Image 1]",
        vec![AttachmentBinding {
            attachment_id: att.id.clone(),
            label: "[Image 1]".to_owned(),
            span: TextSpan::from(8..17),
        }],
    );
    let agent = agent_message(
        turn_id,
        "![Flow](docs/flow.png)\n\nAlso see `docs/summary.png`.",
        vec![
            MessagePicture::new(
                "docs/flow.png",
                PictureNaming::Image,
                PictureOutcome::kept(inline.clone()),
            ),
            MessagePicture::new(
                "docs/summary.png",
                PictureNaming::CodeSpan,
                PictureOutcome::kept(tile.clone()),
            ),
        ],
        MessageStatus::Completed,
    );
    let user_row = UnitKey::Message(user.id).to_string();
    let (mut rt, mut replies, _) =
        open_running(session_snapshot(vec![att.clone()], vec![user, agent]));
    // Drain initial visible-row fetches and seed first two pictures ready; leave the third
    // uncached (clearing in_flight so stepping into it fetches on demand).
    let _ = thumbnail_asks(&mut replies);
    rt.update(|window, _| {
        window.pictures.clear_in_flight();
        window.pictures.seed_ready(att.id.clone(), att_bytes);
        window.pictures.seed_ready(inline.id.clone(), inline_bytes);
    });
    rt.frame(0.0);

    // Press the Attachment thumbnail to open the viewer at 1 of 3.
    press(&mut rt, &attachment_tile_key(&user_row, 0));
    assert!(rt.state.viewer_open());
    assert!(rt.state.overlay_open());
    assert_eq!(text_of(&rt, VIEWER_PILL_TEXT_KEY), "Image 1 · 1 of 3");

    // Window chords (e.g. Command Palette ⇧⌘P / Ctrl+Shift+P) must not open while viewer stands over window.
    let primary = primary_mods(crate::platform::Platform::current());
    rt.key(KeyEvent {
        key: Key::Command('p'),
        mods: Mods {
            shift: true,
            ..primary
        },
    });
    rt.frame(0.0);
    assert!(!rt.state.model.command_palette().is_open());

    // Step right -> 2 of 3 ("Flow").
    rt.key(KeyEvent {
        key: Key::Right,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(text_of(&rt, VIEWER_PILL_TEXT_KEY), "Flow · 2 of 3");

    // Step right -> 3 of 3 ("summary.png"): triggers lazy fetch on step!
    rt.key(KeyEvent {
        key: Key::Right,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(text_of(&rt, VIEWER_PILL_TEXT_KEY), "summary.png · 3 of 3");
    let step_fetches = thumbnail_asks(&mut replies);
    assert_eq!(
        step_fetches.iter().map(|(_, id)| id).collect::<Vec<_>>(),
        vec![&tile.id],
        "stepping to an uncached picture fetches its bytes"
    );

    // Land the stepped picture's bytes and verify viewer draws it.
    hand_thumbnail(
        &mut rt,
        10,
        step_fetches[0].0,
        tile.id.clone(),
        Some(tile_bytes),
    );
    rt.update(|window, _| window.pictures.wait_all_decoded());
    rt.frame(0.0);
    assert!(find(&rt, VIEWER_RETRY_KEY).is_none());

    // Step left -> back to 2 of 3.
    rt.key(KeyEvent {
        key: Key::Left,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(text_of(&rt, VIEWER_PILL_TEXT_KEY), "Flow · 2 of 3");

    // Zoom in with ⌘= / Ctrl+=, then first Esc fits, second Esc closes viewer and returns focus to composer.
    rt.key(KeyEvent {
        key: Key::Command('='),
        mods: primary,
    });
    rt.frame(0.0);
    assert!(rt.state.pictures.viewer_zoom.owns_escape());

    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(
        rt.state.viewer_open() && !rt.state.pictures.viewer_zoom.owns_escape(),
        "first Esc fits a zoomed picture"
    );

    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(!rt.state.viewer_open(), "second Esc closes the viewer");
    assert!(
        rt.state.composer.focused,
        "closing the viewer returns keys to the composer"
    );
}

#[test]
fn animated_gif_and_animated_webp_decode_and_render_headlessly() {
    let gif_bytes = animated_gif(32, 24, [220, 40, 40], [40, 40, 220]);
    let webp_bytes = animated_webp(40, 28, [40, 200, 60, 255], [200, 180, 40, 255]);
    let gif_desc = descriptor_for_bytes(&gif_bytes, 32, 24, "image/gif");
    let webp_desc = descriptor_for_bytes(&webp_bytes, 40, 28, "image/webp");

    let turn_id = TurnId::new();
    let msg = agent_message(
        turn_id,
        "![Spin](docs/spin.gif)\n\n![Wave](docs/wave.webp)",
        vec![
            MessagePicture::new(
                "docs/spin.gif",
                PictureNaming::Image,
                PictureOutcome::kept(gif_desc.clone()),
            ),
            MessagePicture::new(
                "docs/wave.webp",
                PictureNaming::Image,
                PictureOutcome::kept(webp_desc.clone()),
            ),
        ],
        MessageStatus::Completed,
    );
    let row_key = UnitKey::Message(msg.id).to_string();
    let (mut rt, mut replies, _) = open_running(session_snapshot(Vec::new(), vec![msg]));

    let fetches = thumbnail_asks(&mut replies);
    assert_eq!(fetches.len(), 2);
    for (idx, (req, id)) in fetches.into_iter().enumerate() {
        let payload = if id == gif_desc.id {
            gif_bytes.clone()
        } else {
            webp_bytes.clone()
        };
        hand_thumbnail(&mut rt, (idx + 1) as u64, req, id, Some(payload));
    }
    rt.update(|window, _| window.pictures.wait_all_decoded());
    rt.frame(0.0);

    let gif_img = rt
        .state
        .pictures
        .image_for(&gif_desc.id)
        .expect("gif image");
    assert_eq!(gif_img.size(), Some([32, 24]));
    assert!(gif_img.error().is_none(), "{:?}", gif_img.error());

    let webp_img = rt
        .state
        .pictures
        .image_for(&webp_desc.id)
        .expect("webp image");
    assert_eq!(webp_img.size(), Some([40, 28]));
    assert!(webp_img.error().is_none(), "{:?}", webp_img.error());

    // Advance frames past the 100 ms animation delay and verify both stay cleanly rendered.
    for _ in 0..8 {
        rt.frame(0.05);
    }
    assert_eq!(rect(&rt, &inline_image_key(&row_key, 0)).w, 32.0);
    assert_eq!(rect(&rt, &inline_image_key(&row_key, 1)).w, 40.0);
}

#[test]
fn lru_eviction_in_picture_store_drops_least_recently_shown_and_releases_decoded_handle() {
    let mut rt = Opening::new().open().rt;
    let a = solid_png(20, 20, [255, 0, 0]);
    let b = solid_png(20, 20, [0, 255, 0]);
    let c = solid_png(20, 20, [0, 0, 255]);
    assert_eq!(a.len(), b.len());
    let id_a = AttachmentId::of_bytes(&a);
    let id_b = AttachmentId::of_bytes(&b);
    let id_c = AttachmentId::of_bytes(&c);
    let budget = a.len() * 2;

    rt.update(|window, _| {
        window.pictures.set_cache_budget(budget);
        window.pictures.seed_ready(id_a.clone(), a.clone());
        window.pictures.seed_ready(id_b.clone(), b.clone());
        // Touch A so B is least recently shown.
        let _ = window.pictures.ensure_fetched(Outlook::Local, id_a.clone());
        window.pictures.seed_ready(id_c.clone(), c.clone());
    });

    assert!(rt.state.pictures.is_cached(&id_a));
    assert!(!rt.state.pictures.is_cached(&id_b));
    assert!(rt.state.pictures.is_cached(&id_c));
    assert!(rt.state.pictures.image_for(&id_b).is_none());
    assert!(rt.state.pictures.cache_bytes() <= budget);
}

#[test]
fn spellings_fixture_image_names_match_server_names_in_order() {
    let fixture_dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/message_pictures"
    );
    let markdown =
        std::fs::read_to_string(format!("{fixture_dir}/spellings.md")).expect("read spellings.md");
    let expected_json: Vec<serde_json::Value> = serde_json::from_str(
        &std::fs::read_to_string(format!("{fixture_dir}/spellings.names.json"))
            .expect("read spellings.names.json"),
    )
    .expect("parse spellings.names.json");
    let expected_images: Vec<&str> = expected_json
        .iter()
        .filter(|entry| entry["named_as"].as_str() == Some("image"))
        .map(|entry| entry["name"].as_str().expect("name"))
        .collect();

    let drawn: Vec<String> = drawn_images(&markdown)
        .into_iter()
        .map(|(src, _)| src)
        .collect();
    assert_eq!(drawn, expected_images);

    // Every unmatched image in spellings.md rewrites cleanly to a link with zero leftover Block::Image.
    let rewritten = rewrite_unmatched_images(&markdown, &[]);
    assert!(
        drawn_images(&rewritten).is_empty(),
        "with no Picture entries, every paragraph image rewrites to a link"
    );
}

#[test]
fn offscreen_rows_fetch_lazily_only_as_they_near_view() {
    let top_bytes = solid_png(200, 120, [200, 50, 50]);
    let top_pic = descriptor_for_bytes(&top_bytes, 200, 120, "image/png");
    let foot_bytes = solid_png(200, 120, [50, 200, 50]);
    let foot_pic = descriptor_for_bytes(&foot_bytes, 200, 120, "image/png");

    let mut messages = Vec::new();
    let turn0 = TurnId::new();
    messages.push(agent_message(
        turn0,
        "![Top chart](docs/top.png)",
        vec![MessagePicture::new(
            "docs/top.png",
            PictureNaming::Image,
            PictureOutcome::kept(top_pic.clone()),
        )],
        MessageStatus::Completed,
    ));
    // Fill 30 tall messages in between so row 0 starts well above the bottom viewport.
    for i in 1..30 {
        let turn = TurnId::new();
        messages.push(agent_message(
            turn,
            &format!("Paragraph {i}\n\nLine two of message {i}.\n\nLine three of message {i}."),
            Vec::new(),
            MessageStatus::Completed,
        ));
    }
    let foot_turn = TurnId::new();
    messages.push(agent_message(
        foot_turn,
        "![Foot chart](docs/foot.png)",
        vec![MessagePicture::new(
            "docs/foot.png",
            PictureNaming::Image,
            PictureOutcome::kept(foot_pic.clone()),
        )],
        MessageStatus::Completed,
    ));

    let (mut rt, mut replies, _) = open_running(session_snapshot(Vec::new(), messages));
    let initial = thumbnail_asks(&mut replies);
    let initial_ids: Vec<AttachmentId> = initial.into_iter().map(|(_, id)| id).collect();
    assert!(
        initial_ids.contains(&foot_pic.id),
        "visible foot picture is fetched immediately: {initial_ids:?}"
    );
    assert!(
        !initial_ids.contains(&top_pic.id),
        "off-screen row 0 picture must not be fetched before nearing view: {initial_ids:?}"
    );

    // Scroll to the top of the Transcript: row 0 enters view and fetches its bytes lazily.
    let session = rt.state.model.open().reference().unwrap().clone();
    let viewport = crate::transcript::viewport_key(&session);
    rt.update(move |_, tx| tx.scroll_to(viewport, 0.0, 0.0));
    rt.frame(0.0);
    rt.frame(0.0);
    let scrolled_ids: Vec<AttachmentId> = thumbnail_asks(&mut replies)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert!(
        scrolled_ids.contains(&top_pic.id),
        "row 0 picture is fetched once scrolled into view: {scrolled_ids:?}"
    );
}

#[test]
fn large_inline_picture_caps_at_column_width_and_small_picture_is_not_stretched() {
    let turn_id = TurnId::new();
    let wide = descriptor("wide-1600", 1600, 800);
    let small = descriptor("small-120", 120, 80);
    let msg = agent_message(
        turn_id,
        "![Wide](docs/wide.png)\n\n![Small](docs/small.png)",
        vec![
            MessagePicture::new(
                "docs/wide.png",
                PictureNaming::Image,
                PictureOutcome::kept(wide),
            ),
            MessagePicture::new(
                "docs/small.png",
                PictureNaming::Image,
                PictureOutcome::kept(small),
            ),
        ],
        MessageStatus::Completed,
    );
    let row_key = UnitKey::Message(msg.id).to_string();
    let (rt, _, _) = open_running(session_snapshot(Vec::new(), vec![msg]));

    let wide_rect = rect(&rt, &inline_image_key(&row_key, 0));
    let small_rect = rect(&rt, &inline_image_key(&row_key, 1));
    assert!(
        wide_rect.w <= crate::transcript::COLUMN + 0.5 && wide_rect.w > 400.0,
        "wide picture caps at column width: {wide_rect:?}"
    );
    assert!(
        (wide_rect.w / wide_rect.h - 2.0).abs() < 0.05,
        "wide picture keeps its 2:1 aspect ratio: {wide_rect:?}"
    );
    assert!(
        (small_rect.w - 120.0).abs() < 1.0 && (small_rect.h - 80.0).abs() < 1.0,
        "small picture is not stretched: {small_rect:?}"
    );
}

#[test]
fn viewer_dims_macos_menu_bar_and_closes_on_notification_click() {
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "pictures-viewer");
    assert!(rt.state.viewer_open());
    assert!(rt.state.overlay_open());

    let entries = crate::menu_bar::build(&rt.state);
    assert!(
        entries.iter().all(|entry| match entry {
            crate::menu_bar::MenuEntry::Item(spec) => !spec.enabled,
            crate::menu_bar::MenuEntry::Separator(_) => true,
        }),
        "every macOS menu item dims while the viewer stands over the window"
    );

    let session = rt.state.model.open().reference().unwrap().clone();
    rt.update(move |window, _| window.notification_clicked(session));
    rt.frame(0.0);
    assert!(
        !rt.state.viewer_open(),
        "pressing a Notification closes the viewer cleanly as Esc would"
    );
}

#[test]
fn web_url_image_before_kept_inline_images_opens_each_on_its_exact_picture() {
    let turn_id = TurnId::new();
    let first_bytes = solid_png(220, 140, [200, 70, 70]);
    let second_bytes = solid_png(240, 160, [70, 120, 210]);
    let first = descriptor_for_bytes(&first_bytes, 220, 140, "image/png");
    let second = descriptor_for_bytes(&second_bytes, 240, 160, "image/png");

    let msg = agent_message(
        turn_id,
        "![External logo](https://example.com/logo.png)\n\n![First diagram](docs/first.png)\n\n![Second diagram](docs/second.png)",
        vec![
            MessagePicture::new(
                "docs/first.png",
                PictureNaming::Image,
                PictureOutcome::kept(first.clone()),
            ),
            MessagePicture::new(
                "docs/second.png",
                PictureNaming::Image,
                PictureOutcome::kept(second.clone()),
            ),
        ],
        MessageStatus::Completed,
    );
    let row_key = UnitKey::Message(msg.id).to_string();
    let (mut rt, mut replies, _) = open_running(session_snapshot(Vec::new(), vec![msg]));
    let _ = thumbnail_asks(&mut replies);
    rt.update(|window, _| {
        window.pictures.seed_ready(first.id.clone(), first_bytes);
        window.pictures.seed_ready(second.id.clone(), second_bytes);
    });
    rt.frame(0.0);

    // Pressing the first kept inline image opens the viewer on "First diagram · 1 of 2".
    press(&mut rt, &inline_image_key(&row_key, 0));
    assert!(rt.state.viewer_open());
    assert_eq!(text_of(&rt, VIEWER_PILL_TEXT_KEY), "First diagram · 1 of 2");

    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(!rt.state.viewer_open());

    // Pressing the second kept inline image opens the viewer on "Second diagram · 2 of 2".
    press(&mut rt, &inline_image_key(&row_key, 1));
    assert!(rt.state.viewer_open());
    assert_eq!(
        text_of(&rt, VIEWER_PILL_TEXT_KEY),
        "Second diagram · 2 of 2"
    );
}

#[test]
fn unfolding_a_turn_fold_fetches_pictures_in_revealed_intermediate_messages() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Folded pictures");
    let (turn_id, _work) = fixtures::worked(&mut snapshot);

    let mid_bytes = solid_png(180, 120, [90, 180, 120]);
    let mid_pic = descriptor_for_bytes(&mid_bytes, 180, 120, "image/png");
    let intermediate = agent_message(
        turn_id,
        "Intermediate check:\n\n![Mid chart](docs/mid.png)",
        vec![MessagePicture::new(
            "docs/mid.png",
            PictureNaming::Image,
            PictureOutcome::kept(mid_pic.clone()),
        )],
        MessageStatus::Completed,
    );
    let intermediate_id = intermediate.id;
    snapshot.messages.push(intermediate);
    // Insert the intermediate Agent Message inside the settled Turn's work (after the first Activity).
    snapshot.transcript.insert(
        2,
        TranscriptItem::Message {
            message_id: intermediate_id,
        },
    );

    let (mut rt, mut replies, _) = open_running(snapshot);
    let while_folded: Vec<AttachmentId> = thumbnail_asks(&mut replies)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert!(
        !while_folded.contains(&mid_pic.id),
        "folded intermediate Message picture must not be fetched while the fold is shut: {while_folded:?}"
    );

    // Click the Turn Fold's marker to reveal the intermediate Message.
    let fold_marker = crate::transcript::marker_key(&UnitKey::TurnFold(turn_id).to_string());
    press(&mut rt, &fold_marker);
    let after_unfold: Vec<AttachmentId> = thumbnail_asks(&mut replies)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert!(
        after_unfold.contains(&mid_pic.id),
        "unfolding the Turn Fold must dispatch Ask::Thumbnail for the revealed Message's picture: {after_unfold:?}"
    );
}

#[test]
fn viewer_closes_cleanly_when_snapshot_update_drops_viewed_picture() {
    let turn_id = TurnId::new();
    let bytes = solid_png(200, 150, [140, 90, 200]);
    let pic = descriptor_for_bytes(&bytes, 200, 150, "image/png");
    let msg = agent_message(
        turn_id,
        "![Diagram](docs/diagram.png)",
        vec![MessagePicture::new(
            "docs/diagram.png",
            PictureNaming::Image,
            PictureOutcome::kept(pic.clone()),
        )],
        MessageStatus::Completed,
    );
    let row_key = UnitKey::Message(msg.id).to_string();
    let initial = session_snapshot(Vec::new(), vec![msg]);
    let session_id = initial.session.id;
    let (mut rt, mut replies, _) = open_running(initial);
    let _ = thumbnail_asks(&mut replies);
    rt.update(|window, _| window.pictures.seed_ready(pic.id.clone(), bytes));
    rt.frame(0.0);

    press(&mut rt, &inline_image_key(&row_key, 0));
    assert!(rt.state.viewer_open());
    assert!(rt.state.overlay_open());

    // Land a replacement Snapshot for the same Session with the viewed picture gone.
    let mut replacement = session_snapshot(Vec::new(), Vec::new());
    replacement.session.id = session_id;
    replacement.revision = SessionRevision(2);
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(replacement))),
    );
    rt.frame(0.0);

    assert!(
        !rt.state.viewer_open(),
        "viewer closes when its picture disappears from the open Session"
    );
    assert!(
        !rt.state.overlay_open(),
        "overlay_open clears once the stale viewer closes"
    );
    assert!(
        rt.state.composer.focused,
        "focus returns to the composer when the stale viewer closes"
    );
}

#[test]
fn decode_failure_evicts_corrupt_bytes_from_cache_and_retry_refetches() {
    let turn_id = TurnId::new();
    let pic = descriptor("corrupt-pic", 240, 160);
    let msg = agent_message(
        turn_id,
        "![Corrupt](docs/corrupt.png)",
        vec![MessagePicture::new(
            "docs/corrupt.png",
            PictureNaming::Image,
            PictureOutcome::kept(pic.clone()),
        )],
        MessageStatus::Completed,
    );
    let row_key = UnitKey::Message(msg.id).to_string();
    let (mut rt, mut replies, _) = open_running(session_snapshot(Vec::new(), vec![msg]));

    let fetches = thumbnail_asks(&mut replies);
    assert_eq!(fetches.len(), 1);
    let (req, id) = fetches[0].clone();
    assert_eq!(id, pic.id);

    // Land corrupt bytes that fail Rune image decoding.
    hand_thumbnail(
        &mut rt,
        1,
        req,
        pic.id.clone(),
        Some(b"not-a-valid-png-payload".to_vec()),
    );
    rt.update(|window, _| window.pictures.wait_all_decoded());
    rt.frame(0.0);

    assert_eq!(
        rt.state.pictures.cache_bytes(),
        0,
        "failed-decode bytes must not stay charged against the 64 MiB cache budget"
    );
    assert!(!rt.state.pictures.is_cached(&pic.id));
    let retry_btn = retry_key(&inline_image_key(&row_key, 0));
    assert!(find(&rt, &retry_btn).is_some());

    // Pressing "Try again" must dispatch a fresh Ask::Thumbnail to the Server.
    press(&mut rt, &retry_btn);
    let retry_fetches = thumbnail_asks(&mut replies);
    assert_eq!(
        retry_fetches.len(),
        1,
        "Try again after a decode failure must re-fetch from the Server"
    );
    assert_eq!(retry_fetches[0].1, pic.id);
}

#[allow(clippy::too_many_arguments)]
fn tool_call_activity(
    turn_id: TurnId,
    status: ActivityStatus,
    name: &str,
    output: &str,
    omitted_parts: u32,
    pictures: Vec<PictureOutcome>,
) -> Activity {
    Activity::ToolCall {
        id: ActivityId::new(),
        turn_id,
        status,
        name: name.to_owned(),
        server: None,
        input: String::new(),
        input_truncated: false,
        output: output.to_owned(),
        output_truncated: false,
        omitted_parts,
        pictures,
        read: None,
        progress: None,
    }
}

fn tool_call_snapshot(
    turn_status: TurnStatus,
    messages: Vec<Message>,
    activities: Vec<Activity>,
    transcript: Vec<TranscriptItem>,
) -> SessionSnapshot {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Tool call pictures test");
    let mut turn_ids = Vec::new();
    for msg in &messages {
        if !turn_ids.contains(&msg.turn_id) {
            turn_ids.push(msg.turn_id);
        }
    }
    for act in &activities {
        if let Some(tid) = act.turn_id()
            && !turn_ids.contains(&tid)
        {
            turn_ids.push(tid);
        }
    }
    snapshot.turns = turn_ids
        .into_iter()
        .map(|id| Turn {
            id,
            prompt_id: None,
            compaction_requested: None,
            agent: None,
            status: turn_status,
            started_at: None,
            settled_at: None,
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        })
        .collect();
    snapshot.messages = messages;
    snapshot.activities = activities;
    snapshot.transcript = transcript;
    snapshot
}

fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(1.0);
    }
}

fn open_running_ungrouped(
    snapshot: SessionSnapshot,
) -> (Runtime<Window>, Replies, crate::os::Recorded) {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let mut replies = running(&mut rt);
    let _ = asked(&mut replies);
    land(
        &mut rt,
        settings_as(|settings| {
            settings.transcript.compact_progress = false;
            settings.transcript.groups = GroupPosture::Off;
        }),
    );
    let _ = asked(&mut replies);
    rt.update(|window, _| fixtures::open(window, snapshot));
    rt.frame(0.0);
    (rt, replies, opened.recorded)
}

#[test]
fn tool_call_kept_picture_stays_hidden_and_unfetched_until_row_opens_then_draws_under_output() {
    let turn_id = TurnId::new();
    let small_bytes = solid_png(160, 100, [48, 160, 110]);
    let small_pic = descriptor_for_bytes(&small_bytes, 160, 100, "image/png");
    let wide_bytes = solid_png(1_200, 600, [90, 110, 200]);
    let wide_pic = descriptor_for_bytes(&wide_bytes, 1_200, 600, "image/png");
    let fail_pic = descriptor("tool-fail", 200, 120);

    let tool = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "mcp__browser__screenshot",
        "Saved screenshots.",
        3,
        vec![
            PictureOutcome::kept(small_pic.clone()),
            PictureOutcome::kept(wide_pic.clone()),
            PictureOutcome::kept(fail_pic.clone()),
        ],
    );
    let tool_id = tool.id();
    let unit_key = UnitKey::Activity(tool_id).to_string();

    let snapshot = tool_call_snapshot(
        TurnStatus::Active,
        Vec::new(),
        vec![tool],
        vec![TranscriptItem::Activity {
            activity_id: tool_id,
        }],
    );
    let (mut rt, mut replies, _) = open_running_ungrouped(snapshot);

    // Collapsed by default: no picture elements and zero fetches.
    assert!(find(&rt, &tool_call_picture_key(&unit_key, 0)).is_none());
    assert!(
        thumbnail_asks(&mut replies).is_empty(),
        "collapsed Tool Call must not fetch pictures"
    );

    // Opening the Tool Call row triggers lazy fetches for all three readable pictures.
    press(&mut rt, &crate::transcript::line_key(&unit_key));
    settle(&mut rt);
    let fetches = thumbnail_asks(&mut replies);
    let fetched_ids: Vec<AttachmentId> = fetches.iter().map(|(_, id)| id.clone()).collect();
    assert_eq!(
        fetched_ids,
        vec![
            small_pic.id.clone(),
            wide_pic.id.clone(),
            fail_pic.id.clone()
        ]
    );

    // Loading frames stand beneath the output, sized by descriptor dimensions.
    let output_rect = rect(
        &rt,
        &crate::transcript::text_key(&crate::transcript::opened_key(&unit_key)),
    );
    let small_loading_rect = rect(&rt, &tool_call_picture_key(&unit_key, 0));
    let wide_loading_rect = rect(&rt, &tool_call_picture_key(&unit_key, 1));
    assert!(
        small_loading_rect.y > output_rect.y,
        "kept Tool Call picture stands after the output"
    );
    assert!((small_loading_rect.w - 160.0).abs() < 1.5);
    assert!((small_loading_rect.h - 100.0).abs() < 1.5);
    assert!(
        wide_loading_rect.w > 0.0 && wide_loading_rect.w <= crate::transcript::COLUMN,
        "wide Tool Call picture caps at column width: {wide_loading_rect:?}"
    );
    assert!(
        (wide_loading_rect.w / wide_loading_rect.h - 2.0).abs() < 0.05,
        "wide Tool Call picture keeps aspect ratio: {wide_loading_rect:?}"
    );

    // Deliver bytes for the first two and fail the third.
    hand_thumbnail(
        &mut rt,
        1,
        fetches[0].0,
        small_pic.id.clone(),
        Some(small_bytes),
    );
    hand_thumbnail(
        &mut rt,
        2,
        fetches[1].0,
        wide_pic.id.clone(),
        Some(wide_bytes),
    );
    hand_thumbnail(&mut rt, 3, fetches[2].0, fail_pic.id.clone(), None);
    rt.update(|window, _| window.pictures.wait_all_decoded());
    rt.frame(0.0);

    let small_ready = element(&rt, &tool_call_picture_key(&unit_key, 0));
    assert_eq!(small_ready.role, "image");
    assert_eq!(
        small_ready.label.as_deref(),
        Some("Picture from mcp__browser__screenshot")
    );
    assert!(
        (small_ready.rect[2] - 160.0).abs() < 1.5 && (small_ready.rect[3] - 100.0).abs() < 1.5,
        "small Tool Call picture is not stretched: {:?}",
        small_ready.rect
    );

    let wide_ready = element(&rt, &tool_call_picture_key(&unit_key, 1));
    assert_eq!(wide_ready.role, "image");
    assert!((wide_ready.rect[2] - wide_loading_rect.w).abs() < 1.5);
    assert!((wide_ready.rect[3] - wide_loading_rect.h).abs() < 1.5);

    // Failed picture offers "Try again" and re-fetches on press.
    let retry_btn = retry_key(&tool_call_picture_key(&unit_key, 2));
    assert_eq!(text_of(&rt, &retry_btn), "Try again");
    press(&mut rt, &retry_btn);
    let retried = thumbnail_asks(&mut replies);
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].1, fail_pic.id);
}

#[test]
fn tool_call_picture_inside_turn_fold_fetches_only_when_turn_unfolds_and_row_is_open() {
    let turn_id = TurnId::new();
    let user = user_message(turn_id, "Run checks", Vec::new());
    let failed_pic = descriptor("failed-tool-pic", 240, 160);
    let ok_pic = descriptor("ok-tool-pic", 240, 160);
    let failed_tool = tool_call_activity(
        turn_id,
        ActivityStatus::Failed,
        "capture_error",
        "Tool failed after taking screenshot",
        1,
        vec![PictureOutcome::kept(failed_pic.clone())],
    );
    let ok_tool = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "capture_ok",
        "Done",
        1,
        vec![PictureOutcome::kept(ok_pic.clone())],
    );
    let agent = agent_message(turn_id, "Finished.", Vec::new(), MessageStatus::Completed);

    let failed_id = failed_tool.id();
    let ok_id = ok_tool.id();
    let ok_unit = UnitKey::Activity(ok_id).to_string();

    let snapshot = tool_call_snapshot(
        TurnStatus::Completed,
        vec![user.clone(), agent.clone()],
        vec![failed_tool, ok_tool],
        vec![
            TranscriptItem::Message {
                message_id: user.id,
            },
            TranscriptItem::Activity {
                activity_id: failed_id,
            },
            TranscriptItem::Activity { activity_id: ok_id },
            TranscriptItem::Message {
                message_id: agent.id,
            },
        ],
    );
    let (mut rt, mut replies, _) = open_running_ungrouped(snapshot);

    // Settled Turn starts folded behind its TurnFold: neither Tool Call's picture fetches.
    assert!(
        thumbnail_asks(&mut replies).is_empty(),
        "TurnFold shut must not fetch pictures of hidden Tool Calls"
    );

    // Unfolding the TurnFold reveals both Tool Calls: the failed Tool Call defaults to Peek (open),
    // so its picture fetches immediately; the completed Tool Call stays collapsed and unfetched.
    let fold_marker = crate::transcript::marker_key(&UnitKey::TurnFold(turn_id).to_string());
    press(&mut rt, &fold_marker);
    settle(&mut rt);
    let after_unfold: Vec<AttachmentId> = thumbnail_asks(&mut replies)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert_eq!(after_unfold, vec![failed_pic.id]);

    // Opening the completed Tool Call now fetches its picture.
    press(&mut rt, &crate::transcript::line_key(&ok_unit));
    let after_open: Vec<AttachmentId> = thumbnail_asks(&mut replies)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert_eq!(after_open, vec![ok_pic.id]);
}

#[test]
fn tool_call_with_empty_output_opens_directly_onto_picture_without_empty_output_block() {
    let turn_id = TurnId::new();
    let bytes = solid_png(220, 140, [80, 140, 210]);
    let pic = descriptor_for_bytes(&bytes, 220, 140, "image/png");
    let tool = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "view_image",
        "",
        1,
        vec![PictureOutcome::kept(pic.clone())],
    );
    let tool_id = tool.id();
    let unit_key = UnitKey::Activity(tool_id).to_string();

    let snapshot = tool_call_snapshot(
        TurnStatus::Active,
        Vec::new(),
        vec![tool],
        vec![TranscriptItem::Activity {
            activity_id: tool_id,
        }],
    );
    let (mut rt, mut replies, _) = open_running_ungrouped(snapshot);
    rt.update(|window, _| window.pictures.seed_ready(pic.id.clone(), bytes));

    press(&mut rt, &crate::transcript::line_key(&unit_key));
    let _ = thumbnail_asks(&mut replies);

    assert!(
        find(
            &rt,
            &crate::transcript::text_key(&crate::transcript::opened_key(&unit_key))
        )
        .is_none(),
        "empty-output Tool Call must not render an empty output text block"
    );
    let pic_el = element(&rt, &tool_call_picture_key(&unit_key, 0));
    assert_eq!(pic_el.role, "image");
    assert_eq!(pic_el.label.as_deref(), Some("Picture from view_image"));
}

#[test]
fn tool_call_not_kept_entries_share_plain_word_lines_without_frames() {
    let turn_id = TurnId::new();
    let tool = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "browser_batch",
        "Batch complete.",
        11,
        vec![
            PictureOutcome::not_kept(PictureNotKept::NoFile),
            PictureOutcome::not_kept(PictureNotKept::NotAnImage),
            PictureOutcome::not_kept(PictureNotKept::TooLarge),
            PictureOutcome::not_kept(PictureNotKept::NotAnImage),
            PictureOutcome::not_kept(PictureNotKept::Unreadable),
            PictureOutcome::not_kept(PictureNotKept::TooMany),
            PictureOutcome::not_kept(PictureNotKept::Unreadable),
            PictureOutcome::not_kept(PictureNotKept::TooMany),
            PictureOutcome::not_kept(PictureNotKept::Unknown),
            PictureOutcome::not_kept(PictureNotKept::TooMany),
            PictureOutcome::default(),
        ],
    );
    let tool_id = tool.id();
    let unit_key = UnitKey::Activity(tool_id).to_string();

    let snapshot = tool_call_snapshot(
        TurnStatus::Active,
        Vec::new(),
        vec![tool],
        vec![TranscriptItem::Activity {
            activity_id: tool_id,
        }],
    );
    let (mut rt, mut replies, _) = open_running_ungrouped(snapshot);

    press(&mut rt, &crate::transcript::line_key(&unit_key));
    assert!(
        thumbnail_asks(&mut replies).is_empty(),
        "not-kept Tool Call entries must never trigger fetches"
    );

    let expected = [
        "1 picture not shown: file not found",
        "2 pictures not shown: not a PNG, JPEG, GIF or WebP picture",
        "1 picture not shown: too large to show",
        "2 pictures not shown: could not be read",
        "3 pictures not shown: too many for one tool call",
        "2 pictures not shown: could not be shown",
    ];
    for (index, want) in expected.iter().enumerate() {
        let key = tool_call_not_kept_key(&unit_key, index);
        let el = element(&rt, &key);
        assert_eq!(text_of(&rt, &key), *want);
        assert_ne!(
            el.role, "image",
            "not-kept Tool Call entry is a plain line of words, not an image frame"
        );
    }
    assert!(find(&rt, &tool_call_not_kept_key(&unit_key, expected.len())).is_none());
    assert!(
        find(&rt, &tool_call_picture_key(&unit_key, 0)).is_none(),
        "no picture frame is drawn for not-kept Tool Call entries"
    );
    assert!(
        find(&rt, &tool_call_omitted_parts_key(&unit_key)).is_none(),
        "all 11 omitted parts had entries so no omitted-parts count line is drawn"
    );
}

#[test]
fn tool_call_oversize_picture_shows_too_tall_and_too_wide_frames_without_fetching() {
    let turn_id = TurnId::new();
    let tall = descriptor("tool-tall", 400, 9_000);
    let wide = descriptor("tool-wide", 9_000, 400);
    let normal = descriptor("tool-normal", 200, 120);

    let tool = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "fullpage_shot",
        "",
        3,
        vec![
            PictureOutcome::kept(tall.clone()),
            PictureOutcome::kept(wide.clone()),
            PictureOutcome::kept(normal.clone()),
        ],
    );
    let tool_id = tool.id();
    let unit_key = UnitKey::Activity(tool_id).to_string();

    let snapshot = tool_call_snapshot(
        TurnStatus::Active,
        Vec::new(),
        vec![tool],
        vec![TranscriptItem::Activity {
            activity_id: tool_id,
        }],
    );
    let (mut rt, mut replies, _) = open_running_ungrouped(snapshot);

    press(&mut rt, &crate::transcript::line_key(&unit_key));
    let fetches = thumbnail_asks(&mut replies);
    let fetched_ids: Vec<AttachmentId> = fetches.into_iter().map(|(_, id)| id).collect();
    assert_eq!(
        fetched_ids,
        vec![normal.id],
        "oversize Tool Call pictures past 8,192 px must never be fetched"
    );

    let tall_key = tool_call_picture_key(&unit_key, 0);
    let tall_el = element(&rt, &tall_key);
    assert_eq!(tall_el.role, "image");
    assert_eq!(
        tall_el.label.as_deref(),
        Some("Picture from fullpage_shot: Too tall to show")
    );
    assert_eq!(said_by(&rt, &tall_key).as_deref(), Some("Too tall to show"));

    let wide_key = tool_call_picture_key(&unit_key, 1);
    let wide_el = element(&rt, &wide_key);
    assert_eq!(wide_el.role, "image");
    assert_eq!(
        wide_el.label.as_deref(),
        Some("Picture from fullpage_shot: Too wide to show")
    );
    assert_eq!(said_by(&rt, &wide_key).as_deref(), Some("Too wide to show"));
}

#[test]
fn tool_call_omitted_parts_counts_only_unentered_parts_and_preserves_legacy_count() {
    let turn_id = TurnId::new();
    let kept = descriptor("kept-a", 160, 120);

    // 3 omitted parts total, 2 entered (1 kept + 1 not kept) -> 1 unentered non-text part.
    let mixed = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "mixed_tool",
        "Done",
        3,
        vec![
            PictureOutcome::kept(kept.clone()),
            PictureOutcome::not_kept(PictureNotKept::NotAnImage),
        ],
    );
    // 2 omitted parts total, both entered -> 0 unentered (no count line).
    let all_entered = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "all_entered",
        "Done",
        2,
        vec![
            PictureOutcome::kept(kept),
            PictureOutcome::not_kept(PictureNotKept::TooMany),
        ],
    );
    // Legacy Tool Call or older Remote: empty `pictures`, `omitted_parts: 2`, empty output.
    let legacy = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "legacy_remote_tool",
        "",
        2,
        Vec::new(),
    );

    let mixed_id = mixed.id();
    let all_id = all_entered.id();
    let legacy_id = legacy.id();
    let mixed_unit = UnitKey::Activity(mixed_id).to_string();
    let all_unit = UnitKey::Activity(all_id).to_string();
    let legacy_unit = UnitKey::Activity(legacy_id).to_string();

    let snapshot = tool_call_snapshot(
        TurnStatus::Active,
        Vec::new(),
        vec![mixed, all_entered, legacy],
        vec![
            TranscriptItem::Activity {
                activity_id: mixed_id,
            },
            TranscriptItem::Activity {
                activity_id: all_id,
            },
            TranscriptItem::Activity {
                activity_id: legacy_id,
            },
        ],
    );
    let (mut rt, mut replies, _) = open_running_ungrouped(snapshot);

    press(&mut rt, &crate::transcript::line_key(&mixed_unit));
    press(&mut rt, &crate::transcript::line_key(&all_unit));
    press(&mut rt, &crate::transcript::line_key(&legacy_unit));
    let _ = thumbnail_asks(&mut replies);

    assert_eq!(
        text_of(&rt, &tool_call_omitted_parts_key(&mixed_unit)),
        "1 non-text part not shown"
    );
    assert!(
        find(&rt, &tool_call_omitted_parts_key(&all_unit)).is_none(),
        "no omitted-parts line when every omitted part has a Picture entry"
    );
    assert_eq!(
        text_of(&rt, &tool_call_omitted_parts_key(&legacy_unit)),
        "2 non-text parts not shown"
    );
}

#[test]
fn tool_call_and_message_sharing_same_file_step_twice_in_viewer_with_accessible_names() {
    let turn_id = TurnId::new();
    let shared_bytes = solid_png(320, 200, [74, 142, 198]);
    let shared = descriptor_for_bytes(&shared_bytes, 320, 200, "image/png");

    // Place a not-kept entry at index 0 so the kept picture sits at index 1 in `pictures`.
    let tool = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "view_image",
        "Opened docs/arch.png",
        2,
        vec![
            PictureOutcome::not_kept(PictureNotKept::TooLarge),
            PictureOutcome::kept(shared.clone()),
        ],
    );
    let tool_id = tool.id();
    let tool_unit = UnitKey::Activity(tool_id).to_string();

    let msg = agent_message(
        turn_id,
        "![Architecture](docs/arch.png)",
        vec![MessagePicture::new(
            "docs/arch.png",
            PictureNaming::Image,
            PictureOutcome::kept(shared.clone()),
        )],
        MessageStatus::Completed,
    );

    let snapshot = tool_call_snapshot(
        TurnStatus::Active,
        vec![msg.clone()],
        vec![tool],
        vec![
            TranscriptItem::Activity {
                activity_id: tool_id,
            },
            TranscriptItem::Message { message_id: msg.id },
        ],
    );
    let (mut rt, mut replies, _) = open_running_ungrouped(snapshot);
    rt.update(|window, _| window.pictures.seed_ready(shared.id.clone(), shared_bytes));
    let _ = thumbnail_asks(&mut replies);

    press(&mut rt, &crate::transcript::line_key(&tool_unit));
    settle(&mut rt);
    let pic_key = tool_call_picture_key(&tool_unit, 1);
    let pic_el = element(&rt, &pic_key);
    assert_eq!(pic_el.role, "image");
    assert_eq!(pic_el.label.as_deref(), Some("Picture from view_image"));

    // Press the Tool Call's picture to open the viewer at 1 of 2.
    press(&mut rt, &pic_key);
    assert!(rt.state.viewer_open());
    assert_eq!(
        text_of(&rt, VIEWER_PILL_TEXT_KEY),
        "Picture from view_image · 1 of 2"
    );

    // Step right: the Message naming the same file is stepped through as a second entry (2 of 2).
    rt.key(KeyEvent {
        key: Key::Right,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(text_of(&rt, VIEWER_PILL_TEXT_KEY), "Architecture · 2 of 2");

    // Step left: back to the Tool Call's occurrence.
    rt.key(KeyEvent {
        key: Key::Left,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        text_of(&rt, VIEWER_PILL_TEXT_KEY),
        "Picture from view_image · 1 of 2"
    );

    // Escape closes the viewer and restores focus to the composer.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.viewer_open());
    assert!(rt.state.composer.focused);
}

#[test]
fn pictures_tool_call_scene_draws_kept_oversize_not_kept_and_omitted_parts() {
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "pictures-tool-call");
    let tool_id = rt.state.model.open().snapshot().unwrap().activities[0].id();
    let unit_key = UnitKey::Activity(tool_id).to_string();

    assert_eq!(
        element(&rt, &tool_call_picture_key(&unit_key, 0))
            .label
            .as_deref(),
        Some("Picture from mcp__browser__screenshot")
    );
    assert_eq!(
        said_by(&rt, &tool_call_picture_key(&unit_key, 1)).as_deref(),
        Some("Too tall to show")
    );
    assert_eq!(
        text_of(&rt, &tool_call_not_kept_key(&unit_key, 0)),
        "3 pictures not shown: too many for one tool call"
    );
    assert_eq!(
        text_of(&rt, &tool_call_omitted_parts_key(&unit_key)),
        "1 non-text part not shown"
    );
}

#[test]
fn tool_call_inside_work_group_fetches_and_draws_only_when_group_and_member_open() {
    let turn_id = TurnId::new();
    let bytes = solid_png(180, 120, [112, 168, 92]);
    let pic = descriptor_for_bytes(&bytes, 180, 120, "image/png");
    let tool = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "mcp__browser__screenshot",
        "Captured grouped screenshot.",
        1,
        vec![PictureOutcome::kept(pic.clone())],
    );
    let tool_id = tool.id();
    let group_marker = crate::transcript::marker_key(&UnitKey::Group(tool_id).to_string());
    let member_unit = UnitKey::Activity(tool_id).to_string();

    let snapshot = tool_call_snapshot(
        TurnStatus::Active,
        Vec::new(),
        vec![tool],
        vec![TranscriptItem::Activity {
            activity_id: tool_id,
        }],
    );
    // Default GroupPosture is Collapsed.
    let (mut rt, mut replies, _) = open_running(snapshot);
    land(
        &mut rt,
        settings_as(|settings| settings.transcript.compact_progress = false),
    );
    settle(&mut rt);
    assert!(
        thumbnail_asks(&mut replies).is_empty(),
        "collapsed work Group must not fetch Tool Call pictures"
    );

    // Opening the work Group reveals the collapsed Tool Call member: still zero fetch.
    press(&mut rt, &group_marker);
    settle(&mut rt);
    assert!(
        thumbnail_asks(&mut replies).is_empty(),
        "collapsed Tool Call inside expanded work Group must not fetch pictures"
    );

    // Opening the Tool Call member fetches and draws its picture.
    press(&mut rt, &crate::transcript::line_key(&member_unit));
    settle(&mut rt);
    let fetches = thumbnail_asks(&mut replies);
    assert_eq!(fetches.len(), 1);
    assert_eq!(fetches[0].1, pic.id);

    hand_thumbnail(&mut rt, 1, fetches[0].0, pic.id.clone(), Some(bytes));
    rt.update(|window, _| window.pictures.wait_all_decoded());
    rt.frame(0.0);

    let pic_el = element(&rt, &tool_call_picture_key(&member_unit, 0));
    assert_eq!(pic_el.role, "image");
    assert_eq!(
        pic_el.label.as_deref(),
        Some("Picture from mcp__browser__screenshot")
    );
}

#[test]
fn remote_rename_rekeys_open_picture_viewer_and_visible_rows() {
    let turn_id = TurnId::new();
    let first_bytes = solid_png(160, 120, [200, 80, 60]);
    let second_bytes = solid_png(160, 120, [60, 120, 210]);
    let first = descriptor_for_bytes(&first_bytes, 160, 120, "image/png");
    let second = descriptor_for_bytes(&second_bytes, 160, 120, "image/png");

    let msg = agent_message(
        turn_id,
        "![First](docs/first.png)",
        vec![MessagePicture::new(
            "docs/first.png",
            PictureNaming::Image,
            PictureOutcome::kept(first.clone()),
        )],
        MessageStatus::Completed,
    );
    let tool = tool_call_activity(
        turn_id,
        ActivityStatus::Completed,
        "mcp__browser__screenshot",
        "Captured screenshot.",
        1,
        vec![PictureOutcome::kept(second.clone())],
    );
    let msg_id = msg.id;
    let tool_id = tool.id();
    let row_key = UnitKey::Message(msg_id).to_string();
    let tool_unit = UnitKey::Activity(tool_id).to_string();
    let snapshot = tool_call_snapshot(
        TurnStatus::Active,
        vec![msg],
        vec![tool],
        vec![
            TranscriptItem::Message { message_id: msg_id },
            TranscriptItem::Activity {
                activity_id: tool_id,
            },
        ],
    );
    let studio = Outlook::Remote("studio".to_owned());
    let workstation = Outlook::Remote("workstation".to_owned());
    let studio_ref = shaman_protocol::SessionReference::new(studio.clone(), snapshot.session.id);

    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        settings_as(|settings| settings.transcript.compact_progress = false),
    );
    let _ = asked(&mut replies);

    land(
        &mut rt,
        crate::testing::server(shaman_managed_client::ManagedEvent::Remotes(vec![
            fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available),
        ])),
    );
    rt.update(|window, _| window.open_session(studio_ref.clone()));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: studio_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut rt);
    let _ = asked(&mut replies);

    rt.update(|window, _| {
        window.pictures.seed_ready(first.id.clone(), first_bytes);
    });
    rt.frame(0.0);

    // Open the full-window viewer on the first picture of `studio`'s Session.
    press(&mut rt, &inline_image_key(&row_key, 0));
    settle(&mut rt);
    assert!(rt.state.viewer_open());
    assert_eq!(
        rt.state
            .pictures
            .viewer
            .as_ref()
            .map(|viewer| &viewer.session.origin),
        Some(&studio)
    );
    assert_eq!(
        rt.state
            .pictures
            .visible_rows
            .as_ref()
            .map(|(session, _)| &session.origin),
        Some(&studio)
    );

    // Rename paired Remote `studio` -> `workstation` (same fingerprint "aa").
    land(
        &mut rt,
        crate::testing::server(shaman_managed_client::ManagedEvent::Remotes(vec![
            fixtures::remote(
                "workstation",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            ),
        ])),
    );
    settle(&mut rt);

    // Both the open viewer and recorded visible_rows are re-keyed to `workstation`, so `poll_pictures` keeps the
    // viewer open and expanding a collapsed Tool Call row fetches its picture from `workstation` without needing a
    // scroll event to refresh `visible_rows`.
    assert!(
        rt.state.viewer_open(),
        "renaming the Remote must not close the open picture viewer"
    );
    assert_eq!(
        rt.state
            .pictures
            .viewer
            .as_ref()
            .map(|viewer| &viewer.session.origin),
        Some(&workstation)
    );
    assert_eq!(
        rt.state
            .pictures
            .visible_rows
            .as_ref()
            .map(|(session, _)| &session.origin),
        Some(&workstation)
    );

    let _ = asked(&mut replies);
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(!rt.state.viewer_open());

    let group_marker = crate::transcript::marker_key(&UnitKey::Group(tool_id).to_string());
    press(&mut rt, &group_marker);
    settle(&mut rt);
    press(&mut rt, &crate::transcript::line_key(&tool_unit));
    settle(&mut rt);
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Thumbnail { origin, attachment_id, .. }
                if *origin == workstation && *attachment_id == second.id
        )),
        "expanding a visible Tool Call after Remote rename must fetch from the renamed origin: {asks:?}"
    );
}
