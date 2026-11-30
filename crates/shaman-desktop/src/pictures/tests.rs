use std::sync::Arc;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::attachments::ThumbnailRequest;
use shaman_client_model::events::SessionEvent;
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Event, RuntimeEvent};
use shaman_protocol::{
    AttachmentBinding, AttachmentDescriptor, AttachmentId, AttachmentKind, Message, MessageId,
    MessagePicture, MessageRole, MessageStatus, Outlook, PictureNaming, PictureNotKept,
    PictureOutcome, SessionChange, SessionRevision, SessionSnapshot, SessionUpdate, TextSpan,
    TranscriptItem, Turn, TurnId, TurnStatus,
};

use super::assets::{animated_gif, animated_webp, solid_png};
use super::markdown::{drawn_images, rewrite_unmatched_images};
use super::{
    TILE_ALONE_WIDTH, TILE_MULTI_SIZE, VIEWER_IMAGE_KEY, VIEWER_PILL_TEXT_KEY, VIEWER_RETRY_KEY,
    VIEWER_SCRIM_KEY, attachment_tile_key, inline_image_key, message_tile_key, retry_key,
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
