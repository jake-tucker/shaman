//! Headless tests for composer Attachments (paste & drop), the picture tray,
//! the main-view drop veil (on open Sessions and Landing), file path insertion,
//! Remote & Unreachable Remote refusals, Collapsed Pastes (create, copy/cut,
//! `⌘E`/`Ctrl+E`, secondary press), recalled Attachment checks, and sent Prompt
//! bubble thumbnails (spec E2, E4, E6, E9, E10, E14, E16).

use rune::{ClipboardContent, ClipboardImage, Key, KeyEvent, Mods, Runtime};
use shaman_client_model::attachments::PasteId;
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AdmitPromptRequest, AttachmentDescriptor, AttachmentId, AttachmentKind, MAX_ATTACHMENT_BYTES,
    Message, MessageId, MessageRole, MessageStatus, Outlook, ProviderId, SessionReference,
    SessionSnapshot, TurnId, TurnStatus,
};

use super::attachments::{
    DROP_VEIL_KEY, DROP_VEIL_TEXT_KEY, EXPAND_PASTE_ITEM, MOVE_BESIDE_PASTE_MESSAGE,
    REMOVE_PILL_ITEM, TRAY_KEY, UPLOADING_BLOCK_MESSAGE, tray_item_key, tray_remove_key,
    uploading_image_label,
};
use crate::fixtures;
use crate::os::DroppedFileRead;
use crate::pictures::{
    TILE_ALONE_WIDTH, VIEWER_IMAGE_KEY, VIEWER_SCRIM_KEY, assets, attachment_tile_key,
};
use crate::platform::Platform;
use crate::testing::{
    asked, element, find, hand, land, opened, pose, press, rect, running, said_by, settings_as,
    text_of,
};
use crate::unreachable::UNREACHABLE_LINE_KEY;
use crate::window::Window;

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

const BARE: Mods = Mods {
    shift: false,
    cmd: false,
    alt: false,
    ctrl: false,
    logo: false,
};
const CTRL: Mods = Mods { ctrl: true, ..BARE };
const CMD: Mods = Mods { cmd: true, ..BARE };

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
}

fn key_event(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

fn primary_chord(platform: Platform, ch: char) -> KeyEvent {
    let mods = match platform {
        Platform::Mac => CMD,
        Platform::Windows | Platform::Linux => CTRL,
    };
    key_event(Key::Command(ch), mods)
}

fn idle_session(title: &str) -> SessionSnapshot {
    let mut snapshot = fixtures::snapshot(&fixtures::session(), title);
    snapshot.session.agent_selection = Some(shaman_protocol::AgentSelection {
        provider: ProviderId::new("codex"),
        model: shaman_protocol::ModelId::new("gpt-5.4"),
        options: Default::default(),
    });
    fixtures::conversation(&mut snapshot, 1);
    snapshot.turns.last_mut().unwrap().status = TurnStatus::Completed;
    snapshot.messages.last_mut().unwrap().status = MessageStatus::Completed;
    snapshot.session.status = shaman_protocol::SessionStatus::Idle;
    snapshot
}

fn reference(snapshot: &SessionSnapshot) -> SessionReference {
    SessionReference::new(Outlook::Local, snapshot.session.id)
}

fn open_session(
    snapshot: &SessionSnapshot,
    platform: Platform,
) -> (Runtime<Window>, Replies, crate::os::Recorded) {
    let crate::testing::Opened {
        mut rt, recorded, ..
    } = opened();
    rt.update(move |window, _| window.platform = platform);
    let mut replies = running(&mut rt);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("window asks for sessions");
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request,
            sessions: vec![fixtures::listed(&snapshot.session, &snapshot.title)],
        },
    );
    press(&mut rt, &crate::sessions::key_of(&reference(snapshot)));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference(snapshot),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(&mut rt);
    asked(&mut replies);
    (rt, replies, recorded)
}

fn on_landing(platform: Platform) -> (Runtime<Window>, Replies, crate::os::Recorded) {
    let crate::testing::Opened {
        mut rt, recorded, ..
    } = opened();
    rt.update(move |window, _| window.platform = platform);
    let mut replies = running(&mut rt);
    rt.update(|window, _| {
        fixtures::landing_in_repository(window);
        window.composer.focused = true;
    });
    settle(&mut rt);
    asked(&mut replies);
    (rt, replies, recorded)
}

fn descriptor_for(bytes: &[u8], mime_type: &str, width: u32, height: u32) -> AttachmentDescriptor {
    AttachmentDescriptor {
        id: AttachmentId::of_bytes(bytes),
        kind: AttachmentKind::Image { width, height },
        mime_type: mime_type.to_owned(),
        byte_length: bytes.len() as u64,
    }
}

/// Minimal valid baseline JPEG header (SOI + SOF0 16x12 + EOI).
fn minimal_jpeg() -> Vec<u8> {
    vec![
        0xFF, 0xD8, // SOI
        0xFF, 0xC0, // SOF0 (baseline)
        0x00, 0x0B, // length = 11
        0x08, // precision = 8
        0x00, 0x0C, // height = 12
        0x00, 0x10, // width = 16
        0x01, // 1 component
        0x01, 0x11, 0x00, // component spec
        0xFF, 0xD9, // EOI
    ]
}

fn upload_asks(replies: &mut Replies) -> Vec<(PasteId, Outlook, Vec<u8>)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::UploadAttachment { paste, origin, png }) => {
                Some((paste, origin, png))
            }
            _ => None,
        })
        .collect()
}

fn popup_titles(rt: &Runtime<Window>) -> Vec<String> {
    rt.popup_menu()
        .map(|menu| {
            menu.entries()
                .iter()
                .filter_map(|entry| match entry {
                    rune::PopupEntry::Item(item) => Some(item.title().to_owned()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn button_disabled(rt: &Runtime<Window>) -> bool {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some("composer-button"))
        .is_some_and(|(_, node)| node.is_disabled())
}

fn pill_center_in_composer(rt: &Runtime<Window>) -> (f32, f32) {
    let r = rect(rt, "composer");
    // Single-line pill near the start of the composer text.
    (r.x + 28.0, r.y + 10.0)
}

#[test]
fn pasting_a_picture_attaches_uploading_pill_and_tray_blocks_submit_until_held_then_submits() {
    let snapshot = idle_session("Paste picture");
    let (mut rt, mut replies, _) = open_session(&snapshot, Platform::Mac);

    let png = assets::solid_png(32, 24, [40, 120, 210]);
    let clip_img = ClipboardImage::from_png(png.clone()).expect("valid PNG");
    rt.paste_content(ClipboardContent::new("").with_image(clip_img));
    settle(&mut rt);

    // Label appears at once reading as uploading, and picture tile appears in tray at head of box.
    assert!(
        rt.state.composer.text.contains(&uploading_image_label(1)),
        "expected uploading label, got {:?}",
        rt.state.composer.text
    );
    let tray = element(&rt, TRAY_KEY);
    let field = element(&rt, "composer");
    assert!(
        tray.rect[1] < field.rect[1],
        "tray must sit at the head of composer-box above the text field"
    );
    let pill_id = rt
        .state
        .composer
        .pills()
        .next()
        .expect("uploading pill present")
        .1
        .to_owned();
    let tile = element(&rt, &tray_item_key(&pill_id));
    assert_eq!(tile.label.as_deref(), Some("Image 1, uploading"));
    let remove_btn = element(&rt, &tray_remove_key(&pill_id));
    assert_eq!(remove_btn.role, "button");
    assert_eq!(remove_btn.label.as_deref(), Some("Remove Image 1"));

    // Send button is disabled while uploading, and pressing Return does not submit.
    assert!(button_disabled(&rt));
    let uploads = upload_asks(&mut replies);
    assert_eq!(uploads.len(), 1);
    let (paste, origin, uploaded_bytes) = uploads[0].clone();
    assert_eq!(origin, Outlook::Local);
    assert_eq!(uploaded_bytes, png);

    rt.key(key_event(Key::Enter, BARE));
    rt.frame(0.0);
    assert_eq!(
        said_by(&rt, "composer-line").as_deref(),
        Some(UPLOADING_BLOCK_MESSAGE)
    );
    assert!(
        asked(&mut replies).is_empty(),
        "must not submit while upload is still in flight"
    );

    // Server answers with AttachmentDescriptor -> label promotes to `[Image 1]`, submit unblocks.
    let descriptor = descriptor_for(&png, "image/png", 32, 24);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste,
            descriptor: descriptor.clone(),
        },
    );
    settle(&mut rt);

    assert_eq!(rt.state.composer.text, "[Image 1] ");
    assert_eq!(said_by(&rt, "composer-line"), None);
    assert!(!button_disabled(&rt));
    assert_eq!(
        element(&rt, &tray_item_key(&pill_id)).label.as_deref(),
        Some("Image 1")
    );

    // Submitting sends the Prompt with its bound Attachment.
    rt.key(key_event(Key::Enter, BARE));
    rt.frame(0.0);
    let submitted = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt {
                request: AdmitPromptRequest { prompt, .. },
                ..
            }) => Some(prompt),
            _ => None,
        })
        .expect("Prompt submitted once upload was held");
    assert_eq!(submitted.text, "[Image 1] ");
    assert_eq!(submitted.attachments.len(), 1);
    assert_eq!(submitted.attachments[0].attachment_id, descriptor.id);
    assert_eq!(submitted.attachments[0].label, "[Image 1]");
}

#[test]
fn dropping_png_jpeg_gif_webp_and_fake_png_uses_file_drop_service_with_veil_on_session_and_landing()
{
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("photo.png");
    let jpg_path = dir.path().join("photo.jpg");
    let gif_path = dir.path().join("anim.gif");
    let webp_path = dir.path().join("anim.webp");
    let fake_png_path = dir.path().join("fake.png");

    let png = assets::solid_png(16, 16, [10, 200, 90]);
    let jpg = minimal_jpeg();
    let gif = assets::animated_gif(8, 8, [255, 0, 0], [0, 0, 255]);
    let webp = assets::animated_webp(8, 8, [255, 0, 0, 255], [0, 255, 0, 255]);
    std::fs::write(&png_path, &png).unwrap();
    std::fs::write(&jpg_path, &jpg).unwrap();
    std::fs::write(&gif_path, &gif).unwrap();
    std::fs::write(&webp_path, &webp).unwrap();
    std::fs::write(&fake_png_path, b"not actually a png").unwrap();

    // 1. On Landing: drag hover shows drop veil over main view, drop attaches PNG.
    let (mut rt, mut replies, recorded) = on_landing(Platform::Mac);
    let main_center = rt.find("main").expect("main view exists");
    rt.drag_files(vec![png_path.clone()], Some(main_center));
    rt.frame(0.0);
    assert_eq!(text_of(&rt, DROP_VEIL_TEXT_KEY), "Drop to attach picture");
    assert_eq!(recorded.drop_hovers.borrow().len(), 1);

    rt.drop_files(vec![png_path.clone()], Some(main_center));
    settle(&mut rt);
    assert!(find(&rt, DROP_VEIL_KEY).is_none(), "veil clears on drop");
    assert_eq!(
        recorded.dropped_files.borrow().as_slice(),
        std::slice::from_ref(&png_path)
    );
    let uploads = upload_asks(&mut replies);
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].2, png);

    // 2. On an open Session: drop JPEG, GIF, WebP, and fake.png (plain text).
    let snapshot = idle_session("Drop formats");
    let (mut rt, mut replies, recorded) = open_session(&snapshot, Platform::Windows);
    let main_center = rt.find("main").expect("main view exists");
    rt.drag_files(
        vec![jpg_path.clone(), gif_path.clone(), webp_path.clone()],
        Some(main_center),
    );
    rt.frame(0.0);
    assert_eq!(
        text_of(&rt, DROP_VEIL_TEXT_KEY),
        "Drop to attach 3 pictures"
    );

    rt.drop_files(
        vec![
            jpg_path.clone(),
            gif_path.clone(),
            webp_path.clone(),
            fake_png_path.clone(),
        ],
        Some(main_center),
    );
    settle(&mut rt);

    assert_eq!(
        recorded.dropped_files.borrow().as_slice(),
        [
            jpg_path.clone(),
            gif_path.clone(),
            webp_path.clone(),
            fake_png_path.clone()
        ]
    );
    let uploads = upload_asks(&mut replies);
    assert_eq!(uploads.len(), 3, "only the 3 real images upload");
    assert_eq!(uploads[0].2, jpg);
    assert_eq!(uploads[1].2, gif);
    assert_eq!(uploads[2].2, webp);
    assert!(
        rt.state
            .composer
            .text
            .contains(dunce::simplified(&fake_png_path).to_string_lossy().as_ref()),
        "fake.png containing plain text must have its path written into draft: {:?}",
        rt.state.composer.text
    );
}

#[test]
fn attachment_limits_enforced_ten_per_prompt_and_five_mib_each() {
    let snapshot = idle_session("Limits");
    let (mut rt, mut replies, recorded) = open_session(&snapshot, Platform::Mac);

    let png = assets::solid_png(8, 8, [100, 100, 100]);
    for _ in 0..10 {
        let clip_img = ClipboardImage::from_png(png.clone()).unwrap();
        rt.paste_content(ClipboardContent::new("").with_image(clip_img));
        rt.frame(0.0);
    }
    assert_eq!(upload_asks(&mut replies).len(), 10);

    // 11th image is refused on the composer line.
    let clip_img = ClipboardImage::from_png(png).unwrap();
    rt.paste_content(ClipboardContent::new("").with_image(clip_img));
    rt.frame(0.0);
    assert_eq!(
        said_by(&rt, "composer-line").as_deref(),
        Some("A prompt may carry at most 10 attachments")
    );
    assert!(upload_asks(&mut replies).is_empty());

    // Picture over 5 MiB is refused via FileDrop stand-in without uploading.
    let snapshot = idle_session("Size limit");
    let (mut rt, mut replies, recorded_big) = open_session(&snapshot, Platform::Linux);
    let _ = recorded;
    let huge = fixtures::workspace().join("huge.png");
    recorded_big.posed_files.borrow_mut().insert(
        huge.clone(),
        DroppedFileRead::PictureTooLarge {
            byte_length: MAX_ATTACHMENT_BYTES + 1,
        },
    );
    let main_center = rt.find("main").unwrap();
    rt.drop_files(vec![huge], Some(main_center));
    rt.frame(0.0);
    assert_eq!(
        said_by(&rt, "composer-line").as_deref(),
        Some("An image may be at most 5 MiB, and this one is 5.1 MiB")
    );
    assert!(find(&rt, TRAY_KEY).is_none());
    assert!(upload_asks(&mut replies).is_empty());
}

#[test]
fn tray_cross_removes_both_tile_and_pill_keeps_focus_and_undo_restores() {
    let snapshot = idle_session("Tray remove");
    let (mut rt, mut replies, _) = open_session(&snapshot, Platform::Mac);

    let png = assets::solid_png(16, 16, [20, 180, 140]);
    rt.paste_content(
        ClipboardContent::new("").with_image(ClipboardImage::from_png(png.clone()).unwrap()),
    );
    settle(&mut rt);
    let (paste, _, _) = upload_asks(&mut replies).pop().unwrap();
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste,
            descriptor: descriptor_for(&png, "image/png", 16, 16),
        },
    );
    settle(&mut rt);

    let pill_id = rt.state.composer.pills().next().unwrap().1.to_owned();
    assert!(find(&rt, &tray_item_key(&pill_id)).is_some());
    assert_eq!(rt.state.composer.text, "[Image 1] ");

    // Press the cross on the tray tile.
    press(&mut rt, &tray_remove_key(&pill_id));
    settle(&mut rt);

    assert!(find(&rt, TRAY_KEY).is_none(), "tray disappears");
    assert_eq!(rt.state.composer.text, "", "pill label removed from draft");
    assert!(rt.state.composer.focused, "tray cross keeps composer focus");
    let key = rt.state.model.draft_in_view();
    assert!(rt.state.model.drafts().bound_attachments(&key).is_empty());

    // Undo restores both the pill in the text and its picture tile in the tray.
    rt.key(primary_chord(Platform::Mac, 'z'));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "[Image 1] ");
    assert!(find(&rt, TRAY_KEY).is_some());
    assert_eq!(rt.state.model.drafts().bound_attachments(&key).len(), 1);
}

#[test]
fn non_image_file_writes_path_locally_and_file_manager_paste_matches_drop_and_remote_refuses() {
    let snapshot = idle_session("Files");
    let (mut rt, mut replies, recorded) = open_session(&snapshot, Platform::Mac);

    let plain_path = fixtures::workspace().join("src").join("main.rs");
    let spaced_path = fixtures::workspace().join("My Docs").join("spec notes.md");
    let img_path = fixtures::workspace().join("chart.png");
    let png = assets::solid_png(12, 12, [90, 90, 220]);
    {
        let mut posed = recorded.posed_files.borrow_mut();
        posed.insert(plain_path.clone(), DroppedFileRead::OtherFile);
        posed.insert(spaced_path.clone(), DroppedFileRead::OtherFile);
        posed.insert(img_path.clone(), DroppedFileRead::Picture(png.clone()));
    }

    // Drop two non-image files: one plain, one with spaces.
    let main_center = rt.find("main").unwrap();
    rt.drop_files(
        vec![plain_path.clone(), spaced_path.clone()],
        Some(main_center),
    );
    settle(&mut rt);
    let expected_plain = plain_path.to_string_lossy();
    let expected_spaced = format!("\"{}\"", spaced_path.to_string_lossy());
    assert!(
        rt.state.composer.text.contains(expected_plain.as_ref())
            && rt.state.composer.text.contains(&expected_spaced),
        "expected both paths in draft: {:?}",
        rt.state.composer.text
    );

    // Paste files from a file manager: image attaches, non-image writes path.
    rt.paste_content(ClipboardContent::new("").with_files([img_path.clone(), plain_path.clone()]));
    settle(&mut rt);
    assert_eq!(upload_asks(&mut replies).len(), 1);
    assert!(rt.state.composer.text.contains(&uploading_image_label(1)));

    // Toward a reachable Remote: non-image file is refused with a notice; picture attaches.
    let (mut rt, mut replies, recorded_remote) = on_landing(Platform::Mac);
    rt.update(|window, _| {
        fixtures::turned(window, Outlook::Remote("studio".to_owned()));
        fixtures::landing_in_repository(window);
        window.composer.focused = true;
    });
    settle(&mut rt);
    {
        let mut posed = recorded_remote.posed_files.borrow_mut();
        posed.insert(plain_path.clone(), DroppedFileRead::OtherFile);
        posed.insert(img_path.clone(), DroppedFileRead::Picture(png.clone()));
    }
    let main_center = rt.find("main").unwrap();
    rt.drag_files(vec![plain_path.clone()], Some(main_center));
    rt.frame(0.0);
    assert_eq!(
        text_of(&rt, DROP_VEIL_TEXT_KEY),
        "Local file paths can't be added to a prompt on studio"
    );

    rt.drop_files(vec![plain_path.clone()], Some(main_center));
    rt.frame(0.0);
    assert_eq!(rt.state.composer.text, "");
    assert_eq!(
        said_by(&rt, "composer-line").as_deref(),
        Some("Local file paths can't be added to a prompt on studio")
    );

    // Dropping a picture toward reachable Remote uploads to that Remote.
    rt.drop_files(vec![img_path], Some(main_center));
    settle(&mut rt);
    let uploads = upload_asks(&mut replies);
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].1, Outlook::Remote("studio".to_owned()));
}

#[test]
fn unreachable_remote_refuses_pictures_by_veil_words_and_ends_grace() {
    let (mut rt, mut replies, recorded) = on_landing(Platform::Mac);
    rt.update(|window, _| {
        let studio = Outlook::Remote("studio".to_owned());
        fixtures::turned(window, studio.clone());
        fixtures::landing_in_repository(window);
        // Inside 1-second grace: unreachable banner not yet shown.
        fixtures::mark_unreachable(window, studio);
        window.composer.focused = true;
    });
    settle(&mut rt);
    assert!(
        find(&rt, UNREACHABLE_LINE_KEY).is_none(),
        "banner waits out 1s grace before any refused act"
    );

    let img_path = fixtures::workspace().join("pic.png");
    let png = assets::solid_png(8, 8, [10, 10, 10]);
    recorded
        .posed_files
        .borrow_mut()
        .insert(img_path.clone(), DroppedFileRead::Picture(png.clone()));

    let main_center = rt.find("main").unwrap();
    rt.drag_files(vec![img_path.clone()], Some(main_center));
    rt.frame(0.0);
    let expected = "studio is unreachable; pictures can't be attached until it answers";
    assert_eq!(text_of(&rt, DROP_VEIL_TEXT_KEY), expected);

    // Pasting a picture refuses with the veil's words and immediately reveals the unreachable banner.
    rt.drag_files_leave();
    rt.paste_content(ClipboardContent::new("").with_image(ClipboardImage::from_png(png).unwrap()));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "");
    assert_eq!(said_by(&rt, "composer-line").as_deref(), Some(expected));
    assert!(
        find(&rt, UNREACHABLE_LINE_KEY).is_some(),
        "refused picture paste ends 1s grace immediately"
    );
    assert!(upload_asks(&mut replies).is_empty());

    // Dropping a picture also refuses with nothing attached.
    rt.drop_files(vec![img_path], Some(main_center));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "");
    assert!(upload_asks(&mut replies).is_empty());
}

#[test]
fn collapsed_paste_thresholds_setting_toggle_copy_cut_and_lowering() {
    let snapshot = idle_session("Collapsed pastes");
    let (mut rt, mut replies, _) = open_session(&snapshot, Platform::Mac);
    let mem = rune::clipboard::memory();
    rt.use_clipboard(&mem);

    // 2 written lines -> stays plain text.
    rt.paste("line 1\nline 2\n");
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "line 1\nline 2\n");
    assert_eq!(rt.state.composer.pills().count(), 0);

    // Clear and paste 3 written lines -> collapses to `[Paste 1: 3 lines]`.
    rt.update(|w, _| {
        w.composer = rune::TextEdit::new("");
        w.composer.focused = true;
        w.composed();
    });
    let three_lines = "alpha\nbeta\ngamma";
    rt.paste(three_lines);
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "[Paste 1: 3 lines] ");
    assert_eq!(rt.state.composer.pills().count(), 1);

    // Copying the Collapsed Paste writes its expanded words to the clipboard.
    rt.update(|w, _| w.composer.set_selection(0, "[Paste 1: 3 lines]".len()));
    rt.frame(0.0);
    rt.key(primary_chord(Platform::Mac, 'c'));
    rt.frame(0.0);
    assert_eq!(
        mem.content().expect("clipboard written").text(),
        three_lines
    );

    // Cutting the Collapsed Paste writes its expanded words and removes the pill.
    rt.key(primary_chord(Platform::Mac, 'x'));
    settle(&mut rt);
    assert_eq!(
        mem.content().expect("clipboard written on cut").text(),
        three_lines
    );
    assert_eq!(rt.state.composer.text, " ");
    assert_eq!(rt.state.composer.pills().count(), 0);

    // Undo restores the Collapsed Paste pill and its Draft binding.
    rt.key(primary_chord(Platform::Mac, 'z'));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "[Paste 1: 3 lines] ");
    assert_eq!(rt.state.composer.pills().count(), 1);

    // Submitting lowers the Collapsed Paste back into its full words.
    rt.key(key_event(Key::Enter, BARE));
    rt.frame(0.0);
    let submitted = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt {
                request: AdmitPromptRequest { prompt, .. },
                ..
            }) => Some(prompt),
            _ => None,
        })
        .expect("Prompt submitted");
    assert_eq!(submitted.text, format!("{three_lines} "));

    // Single line over 400 characters also collapses.
    let long_line = "x".repeat(401);
    rt.paste(long_line.clone());
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "[Paste 1: 401 chars] ");

    // With `composer.collapsePastes` turned off, a 4-line paste inserts raw text.
    land(&mut rt, settings_as(|s| s.composer.collapse_pastes = false));
    rt.update(|w, _| {
        w.composer = rune::TextEdit::new("");
        w.composer.focused = true;
        w.composed();
    });
    let four_lines = "one\ntwo\nthree\nfour";
    rt.paste(four_lines);
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, four_lines);
    assert_eq!(rt.state.composer.pills().count(), 0);
}

#[test]
fn secondary_press_on_labels_and_expand_chord_work_across_platforms() {
    for platform in Platform::ALL {
        let snapshot = idle_session("Expand and menus");
        let (mut rt, mut replies, _) = open_session(&snapshot, platform);

        let pasted = "first line\nsecond line\nthird line";
        rt.paste(pasted);
        settle(&mut rt);
        assert_eq!(rt.state.composer.text, "[Paste 1: 3 lines] ");

        // Move caret away from the paste -> chord asks to move cursor beside one.
        rt.update(|w, _| {
            w.composer.insert("tail text");
            w.composed();
        });
        rt.frame(0.0);
        rt.key(primary_chord(platform, 'e'));
        rt.frame(0.0);
        assert_eq!(
            said_by(&rt, "composer-line").as_deref(),
            Some(MOVE_BESIDE_PASTE_MESSAGE),
            "{}: caret away from paste",
            platform.name()
        );

        // Place caret one space after paste -> ⌘E / Ctrl+E expands it.
        rt.update(|w, _| w.composer.set_caret("[Paste 1: 3 lines] ".len()));
        rt.frame(0.0);
        rt.key(primary_chord(platform, 'e'));
        settle(&mut rt);
        assert_eq!(
            rt.state.composer.text,
            format!("{pasted} tail text"),
            "{}: chord expands paste",
            platform.name()
        );
        assert_eq!(rt.state.composer.pills().count(), 0);

        // Secondary press on a Collapsed Paste pill offers "Expand paste" and "Remove".
        rt.update(|w, _| {
            w.composer = rune::TextEdit::new("");
            w.composer.focused = true;
            w.composed();
        });
        rt.paste(pasted);
        settle(&mut rt);
        let (px, py) = pill_center_in_composer(&rt);
        rt.secondary_down(px, py);
        rt.secondary_up(px, py);
        rt.frame(0.0);
        assert_eq!(
            popup_titles(&rt),
            vec!["Expand paste", "Remove"],
            "{}: paste pill secondary menu",
            platform.name()
        );
        rt.resolve_popup(Some(EXPAND_PASTE_ITEM.0)).unwrap();
        settle(&mut rt);
        assert_eq!(rt.state.composer.text, format!("{pasted} "));

        // Secondary press on an Attachment pill offers "Remove" and removes both pill and tray.
        rt.update(|w, _| {
            w.composer = rune::TextEdit::new("");
            w.composer.focused = true;
            w.composed();
        });
        let png = assets::solid_png(10, 10, [200, 60, 60]);
        rt.paste_content(
            ClipboardContent::new("").with_image(ClipboardImage::from_png(png.clone()).unwrap()),
        );
        settle(&mut rt);
        let (paste, _, _) = upload_asks(&mut replies).pop().unwrap();
        hand(
            &mut rt,
            RuntimeEvent::AttachmentUploaded {
                paste,
                descriptor: descriptor_for(&png, "image/png", 10, 10),
            },
        );
        settle(&mut rt);
        let (ax, ay) = pill_center_in_composer(&rt);
        rt.secondary_down(ax, ay);
        rt.secondary_up(ax, ay);
        rt.frame(0.0);
        assert_eq!(
            popup_titles(&rt),
            vec!["Remove"],
            "{}: attachment pill secondary menu",
            platform.name()
        );
        rt.resolve_popup(Some(REMOVE_PILL_ITEM.0)).unwrap();
        settle(&mut rt);
        assert_eq!(rt.state.composer.text, "");
        assert!(find(&rt, TRAY_KEY).is_none());
    }
}

#[test]
fn sent_prompt_attachment_renders_thumbnail_in_bubble_and_opens_viewer() {
    let mut snapshot = idle_session("Bubble thumbnail");
    let (mut rt, mut replies, _) = open_session(&snapshot, Platform::Mac);

    let png = assets::solid_png(48, 36, [30, 160, 220]);
    rt.paste_content(
        ClipboardContent::new("").with_image(ClipboardImage::from_png(png.clone()).unwrap()),
    );
    settle(&mut rt);
    let (paste, _, _) = upload_asks(&mut replies).pop().unwrap();
    let descriptor = descriptor_for(&png, "image/png", 48, 36);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste,
            descriptor: descriptor.clone(),
        },
    );
    rt.state.pictures.wait_all_decoded();
    settle(&mut rt);

    rt.key(key_event(Key::Enter, BARE));
    rt.frame(0.0);
    let submitted = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt {
                request: AdmitPromptRequest { prompt, .. },
                ..
            }) => Some(prompt),
            _ => None,
        })
        .expect("Prompt submitted");

    // Server delivers the Prompt as a user Message carrying the Attachment in a new Turn.
    let message_id = MessageId::new();
    let turn_id = TurnId::new();
    let mut new_turn = snapshot.turns[0].clone();
    new_turn.id = turn_id;
    new_turn.status = TurnStatus::Completed;
    new_turn.prompt_id = Some(submitted.id);
    snapshot.turns.push(new_turn);
    snapshot.attachments.push(descriptor);
    snapshot.messages.push(Message {
        id: message_id,
        turn_id,
        role: MessageRole::User,
        content: submitted.text.clone(),
        status: MessageStatus::Completed,
        model: None,
        truncated: false,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: submitted.attachments.clone(),
        pictures: Vec::new(),
        author: None,
    });
    snapshot
        .transcript
        .push(shaman_protocol::TranscriptItem::Message { message_id });
    snapshot.revision = shaman_protocol::SessionRevision(snapshot.revision.0 + 1);
    hand(
        &mut rt,
        RuntimeEvent::Session(shaman_client_model::events::SessionEvent::snapshot(
            snapshot.clone(),
        )),
    );
    settle(&mut rt);

    let row_key = UnitKey::Message(message_id).to_string();
    let tile_key = attachment_tile_key(&row_key, 0);
    let tile = element(&rt, &tile_key);
    assert_eq!(tile.role, "image");
    assert_eq!(tile.label.as_deref(), Some("Image 1"));
    assert_eq!(tile.rect[2], TILE_ALONE_WIDTH);

    // Clicking the sent Prompt's thumbnail opens the full-window Picture Viewer.
    press(&mut rt, &tile_key);
    settle(&mut rt);
    assert!(find(&rt, VIEWER_SCRIM_KEY).is_some());
    assert!(find(&rt, VIEWER_IMAGE_KEY).is_some());
}

#[test]
fn recalled_prompt_attachments_checked_with_server_and_demoted_when_missing() {
    let mut snapshot = idle_session("Recall check");
    let (mut rt, mut replies, _) = open_session(&snapshot, Platform::Mac);

    let png = assets::solid_png(12, 12, [120, 40, 200]);
    rt.paste_content(
        ClipboardContent::new("").with_image(ClipboardImage::from_png(png.clone()).unwrap()),
    );
    settle(&mut rt);
    let (paste, _, _) = upload_asks(&mut replies).pop().unwrap();
    let descriptor = descriptor_for(&png, "image/png", 12, 12);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste,
            descriptor: descriptor.clone(),
        },
    );
    settle(&mut rt);

    // Submit the Prompt with its Attachment and reconcile admission via snapshot so it enters history.
    rt.key(key_event(Key::Enter, BARE));
    rt.frame(0.0);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt { request, .. }) => Some(request),
            _ => None,
        })
        .expect("Prompt submitted");
    let prompt = request.prompt.clone();

    hand(
        &mut rt,
        RuntimeEvent::PromptAdmitted {
            session: reference(&snapshot),
            prompt_id: prompt.id,
        },
    );
    snapshot.revision = shaman_protocol::SessionRevision(snapshot.revision.0 + 1);
    let order = snapshot.prompts.len() as u64 + 1;
    snapshot.prompts.push(shaman_protocol::Prompt {
        id: prompt.id,
        text: prompt.text,
        references: prompt.references,
        skill_invocations: prompt.skill_invocations,
        attachments: prompt.attachments,
        delivery: request.delivery,
        admission_order: shaman_protocol::PromptOrder(order),
        status: shaman_protocol::PromptStatus::Delivered,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(shaman_client_model::events::SessionEvent::snapshot(
            snapshot.clone(),
        )),
    );
    settle(&mut rt);
    asked(&mut replies);

    // Recall with Up arrow at caret 0 -> restores `[Image 1]` and asks Server to check it.
    rt.update(|w, _| w.composer.set_caret(0));
    rt.frame(0.0);
    rt.key(key_event(Key::Up, BARE));
    settle(&mut rt);

    assert_eq!(rt.state.composer.text, "[Image 1] ");
    assert!(find(&rt, TRAY_KEY).is_some());
    let (check_id, attachments) = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::CheckAttachments {
                check, attachments, ..
            }) => Some((check, attachments)),
            _ => None,
        })
        .expect("recall dispatches CheckAttachments");
    assert_eq!(attachments, vec![descriptor.id.clone()]);

    hand(
        &mut rt,
        RuntimeEvent::AttachmentsChecked {
            check: check_id,
            result: Ok(vec![descriptor.id]),
        },
    );
    settle(&mut rt);
    assert!(
        find(&rt, TRAY_KEY).is_none(),
        "demoted attachment leaves tray"
    );
    assert_eq!(
        rt.state.composer.pills().count(),
        0,
        "demoted attachment label stands as plain text"
    );
    assert!(
        said_by(&rt, "composer-line").is_some_and(|line| line.contains("no longer stored")),
        "composer line reports demoted attachment: {:?}",
        said_by(&rt, "composer-line")
    );
}

#[test]
fn attachment_and_drop_veil_scenes_render_with_accessible_roles() {
    let mut rt = opened().rt;
    pose(&mut rt, "composer-attachments");
    assert!(find(&rt, TRAY_KEY).is_some());
    assert_eq!(element(&rt, TRAY_KEY).role, "group");
    assert_eq!(
        element(&rt, TRAY_KEY).label.as_deref(),
        Some("Attached pictures")
    );
    assert!(button_disabled(&rt));

    for (scene_name, expected_fragment) in [
        ("drop-veil", "Drop to attach 2 pictures"),
        ("drop-veil-landing", "Drop to attach picture"),
        (
            "drop-veil-unreachable",
            "studio is unreachable; pictures can't be attached until it answers",
        ),
    ] {
        pose(&mut rt, scene_name);
        let veil = element(&rt, DROP_VEIL_KEY);
        assert_eq!(veil.role, "status", "{scene_name}");
        assert_eq!(
            text_of(&rt, DROP_VEIL_TEXT_KEY),
            expected_fragment,
            "{scene_name}"
        );
    }
}

fn type_text(rt: &mut Runtime<Window>, s: &str) {
    rt.key(key_event(Key::Text(s.to_owned()), BARE));
}

fn redo_chord(platform: Platform) -> KeyEvent {
    let mut mods = match platform {
        Platform::Mac => CMD,
        Platform::Windows | Platform::Linux => CTRL,
    };
    mods.shift = true;
    key_event(Key::Command('z'), mods)
}

#[test]
fn undo_after_completed_upload_preserves_full_history_and_redo() {
    let platform = Platform::current();
    let snapshot = idle_session("Upload undo history");
    let (mut rt, mut replies, _) = open_session(&snapshot, platform);

    type_text(&mut rt, "Check this: ");
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Check this: ");

    let png = assets::solid_png(16, 16, [40, 140, 220]);
    rt.paste_content(
        ClipboardContent::new("").with_image(ClipboardImage::from_png(png.clone()).unwrap()),
    );
    settle(&mut rt);
    let (paste, _, _) = upload_asks(&mut replies).pop().unwrap();
    let descriptor = descriptor_for(&png, "image/png", 16, 16);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste,
            descriptor: descriptor.clone(),
        },
    );
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Check this: [Image 1] ");
    assert!(find(&rt, TRAY_KEY).is_some());

    // First undo steps transparently past the synthetic relabel back to "Check this: ".
    rt.key(primary_chord(platform, 'z'));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Check this: ");
    assert_eq!(rt.state.composer.pills().count(), 0);
    assert!(find(&rt, TRAY_KEY).is_none());

    // Second undo continues all the way back to empty (history was not wiped).
    rt.key(primary_chord(platform, 'z'));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "");

    // Redo restores "Check this: " and then the uploaded `[Image 1] ` pill cleanly.
    rt.key(redo_chord(platform));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Check this: ");

    rt.key(redo_chord(platform));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Check this: [Image 1] ");
    assert!(find(&rt, TRAY_KEY).is_some());
    assert!(!button_disabled(&rt));
    let draft_key = rt.state.model.draft_in_view();
    assert_eq!(
        rt.state.model.drafts().bound_attachments(&draft_key),
        vec![descriptor.id]
    );
}

#[test]
fn undo_after_deleting_uploading_pill_resumes_upload_or_promotes_completed_attachment() {
    let platform = Platform::current();
    let snapshot = idle_session("Undo deleted upload");
    let (mut rt, mut replies, _) = open_session(&snapshot, platform);

    // Case (a1): delete uploading pill -> Undo while upload is STILL in flight.
    let png1 = assets::solid_png(12, 12, [200, 80, 60]);
    rt.paste_content(
        ClipboardContent::new("").with_image(ClipboardImage::from_png(png1.clone()).unwrap()),
    );
    settle(&mut rt);
    let (paste1, _, _) = upload_asks(&mut replies).pop().unwrap();
    let pill1_id = rt.state.composer.pills().next().unwrap().1.to_owned();
    assert!(button_disabled(&rt));

    // Delete via tray cross: Send immediately enables.
    press(&mut rt, &tray_remove_key(&pill1_id));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "");
    assert!(find(&rt, TRAY_KEY).is_none());
    assert!(!button_disabled(&rt));

    // Undo while upload is still in flight: pill returns, Send disables again, Return blocks.
    rt.key(primary_chord(platform, 'z'));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "[Image 1 · uploading…] ");
    assert!(find(&rt, TRAY_KEY).is_some());
    assert!(button_disabled(&rt));
    rt.key(key_event(Key::Enter, BARE));
    rt.frame(0.0);
    assert_eq!(
        said_by(&rt, "composer-line").as_deref(),
        Some(UPLOADING_BLOCK_MESSAGE)
    );
    assert!(asked(&mut replies).is_empty());

    // Upload now lands: promotes pill cleanly and submits with 1 Attachment.
    let desc1 = descriptor_for(&png1, "image/png", 12, 12);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste: paste1,
            descriptor: desc1.clone(),
        },
    );
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "[Image 1] ");
    assert!(!button_disabled(&rt));

    // Clear composer via submit so we can test Case (a2) cleanly.
    rt.key(key_event(Key::Enter, BARE));
    rt.frame(0.0);
    let submitted1 = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt {
                request: AdmitPromptRequest { prompt, .. },
                ..
            }) => Some(prompt),
            _ => None,
        })
        .expect("Prompt 1 submitted");
    assert_eq!(submitted1.attachments.len(), 1);
    assert_eq!(submitted1.attachments[0].attachment_id, desc1.id);

    // Case (a2): delete uploading pill -> upload succeeds while deleted -> Undo restores promoted `[Image 1]`.
    let (mut rt, mut replies, _) = open_session(&snapshot, platform);
    let png2 = assets::solid_png(14, 14, [60, 180, 90]);
    rt.paste_content(
        ClipboardContent::new("").with_image(ClipboardImage::from_png(png2.clone()).unwrap()),
    );
    settle(&mut rt);
    let (paste2, _, _) = upload_asks(&mut replies).pop().unwrap();
    let pill2_id = rt.state.composer.pills().next().unwrap().1.to_owned();

    press(&mut rt, &tray_remove_key(&pill2_id));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "");

    let desc2 = descriptor_for(&png2, "image/png", 14, 14);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste: paste2,
            descriptor: desc2.clone(),
        },
    );
    settle(&mut rt);
    assert_eq!(
        rt.state.composer.text, "",
        "completed upload does not re-insert a deleted pill until Undo"
    );

    // Undo restores the pill ALREADY promoted to its final label, bound in Draft, and ready to submit.
    rt.key(primary_chord(platform, 'z'));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "[Image 1] ");
    assert!(!button_disabled(&rt));
    assert!(find(&rt, TRAY_KEY).is_some());
    rt.key(key_event(Key::Enter, BARE));
    rt.frame(0.0);
    let submitted2 = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt {
                request: AdmitPromptRequest { prompt, .. },
                ..
            }) => Some(prompt),
            _ => None,
        })
        .expect("Prompt 2 submitted");
    assert_eq!(submitted2.text, "[Image 1] ");
    assert_eq!(submitted2.attachments.len(), 1);
    assert_eq!(submitted2.attachments[0].attachment_id, desc2.id);
}

#[test]
fn undo_after_failed_upload_never_resurrects_zombie_uploading_pill() {
    let platform = Platform::current();
    let snapshot = idle_session("Failed upload undo");
    let (mut rt, mut replies, _) = open_session(&snapshot, platform);

    type_text(&mut rt, "Before: ");
    settle(&mut rt);

    let png = assets::solid_png(8, 8, [250, 40, 40]);
    rt.paste_content(
        ClipboardContent::new("").with_image(ClipboardImage::from_png(png.clone()).unwrap()),
    );
    settle(&mut rt);
    let (paste, _, _) = upload_asks(&mut replies).pop().unwrap();
    assert_eq!(rt.state.composer.text, "Before: [Image 1 · uploading…] ");

    // Upload fails: pill and tray vanish and composer line states the reason.
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploadFailed {
            paste,
            reason: "Image is corrupt".to_owned(),
        },
    );
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Before: ");
    assert!(find(&rt, TRAY_KEY).is_none());

    // Pressing Undo must NEVER resurrect the failed uploading pill; it undoes "Before: ".
    rt.key(primary_chord(platform, 'z'));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "");
    assert_eq!(rt.state.composer.pills().count(), 0);
    assert!(find(&rt, TRAY_KEY).is_none());

    // Redoing must also never resurrect the failed uploading pill.
    rt.key(redo_chord(platform));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Before: ");
    rt.key(redo_chord(platform));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Before: ");
    assert_eq!(rt.state.composer.pills().count(), 0);
    assert!(find(&rt, TRAY_KEY).is_none());

    // Typing after a failing paste and then pressing Undo undoes only the typed text, never resurrecting the pill.
    rt.paste_content(ClipboardContent::new("").with_image(ClipboardImage::from_png(png).unwrap()));
    settle(&mut rt);
    let (paste2, _, _) = upload_asks(&mut replies).pop().unwrap();
    type_text(&mut rt, "after");
    settle(&mut rt);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploadFailed {
            paste: paste2,
            reason: "Image is corrupt".to_owned(),
        },
    );
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Before: after");

    rt.key(primary_chord(platform, 'z'));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Before: ");
    assert_eq!(rt.state.composer.pills().count(), 0);
    assert!(find(&rt, TRAY_KEY).is_none());
}

#[test]
fn outlook_turns_and_revoked_remote_reconcile_landing_and_preserve_session_uploads() {
    let platform = Platform::Mac;
    let local_snap = idle_session("Local session");
    let studio = Outlook::Remote("studio".to_owned());
    let remote_snap = {
        let mut s = idle_session("Remote session");
        s.session.id = shaman_protocol::SessionId::new();
        s
    };
    let remote_ref = SessionReference::new(studio.clone(), remote_snap.session.id);

    let crate::testing::Opened { mut rt, .. } = opened();
    rt.update(move |w, _| w.platform = platform);
    let mut replies = running(&mut rt);
    let list_req = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(req)) => Some(req),
            _ => None,
        })
        .expect("initial list sessions");
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request: list_req,
            sessions: vec![fixtures::listed(&local_snap.session, &local_snap.title)],
        },
    );
    land(
        &mut rt,
        crate::testing::server(shaman_managed_client::ManagedEvent::Remotes(vec![
            fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available),
        ])),
    );
    settle(&mut rt);
    asked(&mut replies);

    // 1. Start an upload on a Local Session, then turn Outlook to `studio`.
    // Turning Outlook abandons only `DraftKey::Landing` uploads and preserves Session uploads!
    press(&mut rt, &crate::sessions::key_of(&reference(&local_snap)));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference(&local_snap),
            snapshot: Box::new(local_snap.clone()),
        },
    );
    settle(&mut rt);
    asked(&mut replies);

    let png_session = assets::solid_png(10, 10, [10, 120, 200]);
    rt.paste_content(
        ClipboardContent::new("")
            .with_image(ClipboardImage::from_png(png_session.clone()).unwrap()),
    );
    settle(&mut rt);
    let (session_paste, _, _) = upload_asks(&mut replies).pop().unwrap();
    assert_eq!(rt.state.composer.text, "[Image 1 · uploading…] ");

    rt.update(|w, _| w.turn_outlook(studio.clone()));
    settle(&mut rt);
    asked(&mut replies);

    // Complete the Local Session upload while on `studio`'s Landing -> it still binds onto the Local Session draft!
    let session_desc = descriptor_for(&png_session, "image/png", 10, 10);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste: session_paste,
            descriptor: session_desc.clone(),
        },
    );
    settle(&mut rt);
    let local_draft_key = shaman_client_model::draft::DraftKey::Session(reference(&local_snap));
    assert_eq!(
        rt.state.model.drafts().text(&local_draft_key),
        "[Image 1] ",
        "Session upload survived Outlook turn"
    );
    assert_eq!(
        rt.state.model.drafts().bound_attachments(&local_draft_key),
        vec![session_desc.id]
    );

    // 2. Attach & complete a picture on `studio`'s Landing, then revoke `studio` while still on Landing.
    // `finish_leaving_remote_to_local` must drop the revoked Remote's pill & tray tile so Local's Landing
    // never keeps or re-binds the revoked Remote's AttachmentId!
    let png_remote = assets::solid_png(12, 12, [220, 90, 40]);
    rt.paste_content(
        ClipboardContent::new("").with_image(ClipboardImage::from_png(png_remote.clone()).unwrap()),
    );
    settle(&mut rt);
    let (remote_paste, _, _) = upload_asks(&mut replies).pop().unwrap();
    let remote_desc = descriptor_for(&png_remote, "image/png", 12, 12);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste: remote_paste,
            descriptor: remote_desc.clone(),
        },
    );
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "[Image 1] ");
    assert!(find(&rt, TRAY_KEY).is_some());

    land(
        &mut rt,
        crate::testing::server(shaman_managed_client::ManagedEvent::Remotes(vec![
            fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Revoked),
        ])),
    );
    settle(&mut rt);
    assert_eq!(*rt.state.model.outlook(), Outlook::Local);
    assert!(
        find(&rt, TRAY_KEY).is_none(),
        "revoked Remote's Landing Attachment tray tile must clear on Local's Landing"
    );
    assert_eq!(
        rt.state.composer.pills().count(),
        0,
        "revoked Remote's Landing Attachment pill must be demoted"
    );
    // Subsequent edits on Local's Landing must NOT re-bind the revoked Remote's AttachmentId.
    type_text(&mut rt, " ok");
    settle(&mut rt);
    assert!(
        rt.state
            .model
            .drafts()
            .bound_attachments(&shaman_client_model::draft::DraftKey::Landing)
            .is_empty(),
        "subsequent edit must not re-bind revoked Remote's AttachmentId"
    );

    // 3. Re-pair `studio`, start an upload on Local's Landing, then open a `studio` Session directly
    // (as opening from Everywhere does). That Outlook turn must abandon the Local Landing upload so a
    // late `AttachmentUploaded` cannot bind onto `studio`'s Landing!
    land(
        &mut rt,
        crate::testing::server(shaman_managed_client::ManagedEvent::Remotes(vec![
            fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available),
        ])),
    );
    rt.update(|w, _| {
        w.model
            .drafts_mut()
            .draft_mut(shaman_client_model::draft::DraftKey::Landing)
            .clear();
        w.hand_draft_over(crate::composer::Caret::End);
        w.composer.focused = true;
    });
    settle(&mut rt);
    asked(&mut replies);

    let png_landing = assets::solid_png(10, 10, [90, 200, 90]);
    rt.paste_content(
        ClipboardContent::new("")
            .with_image(ClipboardImage::from_png(png_landing.clone()).unwrap()),
    );
    settle(&mut rt);
    let (landing_paste, _, _) = upload_asks(&mut replies).pop().unwrap();
    assert_eq!(rt.state.composer.text, "[Image 1 · uploading…] ");

    rt.update(|w, _| w.open_session(remote_ref.clone()));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: remote_ref,
            snapshot: Box::new(remote_snap),
        },
    );
    settle(&mut rt);
    assert_eq!(*rt.state.model.outlook(), studio);

    let late_desc = descriptor_for(&png_landing, "image/png", 10, 10);
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste: landing_paste,
            descriptor: late_desc,
        },
    );
    settle(&mut rt);
    assert!(
        rt.state
            .model
            .drafts()
            .bound_attachments(&shaman_client_model::draft::DraftKey::Landing)
            .is_empty(),
        "abandoned Local Landing upload must not bind onto Remote's Landing"
    );
}

#[test]
fn new_session_leave_session_and_leave_for_landing_abandon_in_flight_uploads() {
    use shaman_client_model::draft::DraftKey;

    // 1. In-flight upload on the Landing: `new_session` abandons it so the fresh Landing draft is immediately
    // sendable (Send enabled and Enter submits) and a late upload answer is ignored.
    let (mut rt, mut replies, _) = on_landing(Platform::Mac);
    let png_landing = assets::solid_png(16, 16, [40, 120, 210]);
    rt.paste_content(
        ClipboardContent::new("")
            .with_image(ClipboardImage::from_png(png_landing.clone()).unwrap()),
    );
    settle(&mut rt);
    let (landing_paste, _, _) = upload_asks(&mut replies).pop().expect("upload requested");
    assert!(
        rt.state
            .composer_attachments
            .has_uploads_for(&DraftKey::Landing)
    );
    assert!(button_disabled(&rt));

    rt.update(|w, _| w.new_session());
    settle(&mut rt);
    assert!(
        !rt.state
            .composer_attachments
            .has_uploads_for(&DraftKey::Landing),
        "new_session must abandon in-flight Landing uploads"
    );
    assert!(rt.state.composer.text.is_empty());

    // A late upload completion for the abandoned paste does not re-attach or block anything.
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste: landing_paste,
            descriptor: descriptor_for(&png_landing, "image/png", 16, 16),
        },
    );
    settle(&mut rt);

    type_text(&mut rt, "Fresh start");
    settle(&mut rt);
    assert!(
        !button_disabled(&rt),
        "Send must be enabled on fresh Landing draft after new_session"
    );
    rt.key(key_event(Key::Enter, BARE));
    settle(&mut rt);
    let submitted = asked(&mut replies)
        .into_iter()
        .any(|ask| matches!(ask, Ask::Model(ClientTransition::CreateSession { .. })));
    assert!(
        submitted,
        "Enter must submit immediately on fresh Landing draft after new_session"
    );

    // 2. In-flight uploads on an open Session (and on Landing): `leave_session` abandons both so the fresh Landing
    // draft is immediately sendable and revisiting the Session has no stuck uploads.
    let snapshot = idle_session("Uploading on session");
    let session_ref = reference(&snapshot);
    let session_key = DraftKey::Session(session_ref.clone());
    let (mut rt, mut replies, _) = open_session(&snapshot, Platform::Mac);
    rt.update(|w, _| fixtures::landing_in_repository(w));
    let png_session = assets::solid_png(16, 16, [210, 80, 50]);
    rt.paste_content(
        ClipboardContent::new("")
            .with_image(ClipboardImage::from_png(png_session.clone()).unwrap()),
    );
    settle(&mut rt);
    let (session_paste, _, _) = upload_asks(&mut replies)
        .pop()
        .expect("session upload requested");
    assert!(rt.state.composer_attachments.has_uploads_for(&session_key));
    assert!(button_disabled(&rt));

    rt.update(|w, _| w.leave_session());
    settle(&mut rt);
    assert!(
        !rt.state.composer_attachments.has_uploads_for(&session_key),
        "leave_session must abandon in-flight uploads on the left Session"
    );
    assert!(
        !rt.state
            .composer_attachments
            .has_uploads_for(&DraftKey::Landing),
        "leave_session must abandon in-flight uploads on the Landing"
    );
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste: session_paste,
            descriptor: descriptor_for(&png_session, "image/png", 16, 16),
        },
    );
    settle(&mut rt);

    type_text(&mut rt, "After leaving");
    settle(&mut rt);
    assert!(
        !button_disabled(&rt),
        "Send must be enabled on fresh Landing draft after leave_session"
    );
    rt.key(key_event(Key::Enter, BARE));
    settle(&mut rt);
    let submitted = asked(&mut replies)
        .into_iter()
        .any(|ask| matches!(ask, Ask::Model(ClientTransition::CreateSession { .. })));
    assert!(
        submitted,
        "Enter must submit immediately on fresh Landing draft after leave_session"
    );

    // 3. `open_sidekick` (which calls `leave_for_landing`) from an open Session also abandons in-flight uploads on
    // both the open Session and the Landing.
    let snapshot2 = idle_session("Leave for sidekick");
    let session2_key = DraftKey::Session(reference(&snapshot2));
    let (mut rt, mut replies, _) = open_session(&snapshot2, Platform::Mac);
    let png_sidekick = assets::solid_png(16, 16, [70, 180, 120]);
    rt.paste_content(
        ClipboardContent::new("").with_image(ClipboardImage::from_png(png_sidekick).unwrap()),
    );
    settle(&mut rt);
    assert_eq!(upload_asks(&mut replies).len(), 1);
    assert!(rt.state.composer_attachments.has_uploads_for(&session2_key));

    rt.update(|w, _| w.open_sidekick());
    settle(&mut rt);
    assert!(
        !rt.state.composer_attachments.has_uploads_for(&session2_key),
        "leave_for_landing must abandon in-flight uploads on the open Session"
    );
    assert!(
        !rt.state
            .composer_attachments
            .has_uploads_for(&DraftKey::Landing),
        "leave_for_landing must abandon in-flight uploads on the Landing"
    );
}

/// This machine's Server lists Codex, taking images, beside Gemini, an ACP Provider taking none.
fn hear_codex_and_imageless_gemini(rt: &mut Runtime<Window>) {
    let listed =
        |provider: &str, name: &str, kind, capabilities| shaman_protocol::ProviderModelCatalog {
            provider: ProviderId::new(provider),
            display_name: name.to_owned(),
            models: Vec::new(),
            status: shaman_protocol::ProviderCatalogStatus::Fresh,
            approval_posture: None,
            kind: Some(kind),
            capabilities,
        };
    hand(
        rt,
        RuntimeEvent::Catalog {
            origin: Outlook::Local,
            event: shaman_client_model::events::ManagedEvent::ModelCatalog(
                shaman_protocol::ModelCatalog {
                    providers: vec![
                        listed(
                            "codex",
                            "Codex",
                            shaman_protocol::ProviderKind::Native,
                            None,
                        ),
                        listed(
                            "gemini",
                            "Gemini",
                            shaman_protocol::ProviderKind::Acp,
                            Some(shaman_protocol::ProviderCapabilities {
                                supports_image_attachments: false,
                                ..shaman_protocol::ProviderCapabilities::default()
                            }),
                        ),
                    ],
                },
            ),
        },
    );
    settle(rt);
}

/// The reader chooses one of `provider`'s Models for the Landing.
fn choose_for_landing(rt: &mut Runtime<Window>, provider: &str) {
    let selection = shaman_protocol::AgentSelection {
        provider: ProviderId::new(provider),
        model: shaman_protocol::ModelId::new("model"),
        options: Vec::new(),
    };
    rt.update(move |w, _| {
        let _ = w.apply(shaman_client_model::entrance::ClientEvent::Reader(
            shaman_client_model::entrance::ReaderAct::ChooseAgentSelection(selection),
        ));
    });
    settle(rt);
}

#[test]
fn the_drop_veil_refuses_images_for_a_provider_taking_none_and_the_drop_uploads_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("photo.png");
    std::fs::write(&png_path, assets::solid_png(16, 16, [10, 200, 90])).unwrap();
    let (mut rt, mut replies, _) = on_landing(Platform::Mac);
    hear_codex_and_imageless_gemini(&mut rt);
    choose_for_landing(&mut rt, "gemini");
    asked(&mut replies);

    let refusal = "Gemini takes no images, so this one can't be attached";
    let main_center = rt.find("main").expect("main view exists");
    rt.drag_files(vec![png_path.clone()], Some(main_center));
    rt.frame(0.0);
    assert_eq!(text_of(&rt, DROP_VEIL_TEXT_KEY), refusal);

    rt.drop_files(vec![png_path], Some(main_center));
    settle(&mut rt);
    assert!(upload_asks(&mut replies).is_empty(), "nothing is uploaded");
    assert_eq!(said_by(&rt, "composer-line").as_deref(), Some(refusal));
}

#[test]
fn a_landing_turned_to_a_provider_taking_no_images_keeps_its_image_under_a_standing_warning() {
    let (mut rt, mut replies, _) = on_landing(Platform::Mac);
    hear_codex_and_imageless_gemini(&mut rt);
    choose_for_landing(&mut rt, "codex");
    asked(&mut replies);

    let png = assets::solid_png(32, 24, [40, 120, 210]);
    rt.paste_content(
        ClipboardContent::new("")
            .with_image(ClipboardImage::from_png(png.clone()).expect("valid PNG")),
    );
    settle(&mut rt);
    let (paste, _, _) = upload_asks(&mut replies).pop().expect("the image uploads");
    hand(
        &mut rt,
        RuntimeEvent::AttachmentUploaded {
            paste,
            descriptor: descriptor_for(&png, "image/png", 32, 24),
        },
    );
    settle(&mut rt);
    assert!(
        rt.state.composer.text.contains("[Image 1]"),
        "{:?}",
        rt.state.composer.text
    );

    choose_for_landing(&mut rt, "gemini");
    let warning = "Gemini takes no images; remove the image or switch provider";
    assert_eq!(said_by(&rt, "composer-line").as_deref(), Some(warning));
    asked(&mut replies);
    rt.key(key_event(Key::Enter, BARE));
    settle(&mut rt);
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Model(ClientTransition::CreateSession { .. }))),
        "the draft is not sent"
    );
    assert!(
        rt.state.composer.text.contains("[Image 1]"),
        "the image stays"
    );
    assert_eq!(said_by(&rt, "composer-line").as_deref(), Some(warning));

    choose_for_landing(&mut rt, "codex");
    assert_ne!(said_by(&rt, "composer-line").as_deref(), Some(warning));
    assert!(rt.state.composer.text.contains("[Image 1]"));
}

#[test]
fn pasted_reference_copies_the_deep_link_and_undo_restores_its_identity_after_backspace() {
    let (mut rt, mut replies, _) = open_session(&idle_session("Pasted reference"), Platform::Mac);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    let url = "https://github.com/other/tools/pull/123#discussion_r789";
    rt.paste(format!("compare #123 with {url}"));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "compare #123 with other/tools#123");
    assert_eq!(rt.state.composer.pills().count(), 1);
    rt.key(key_event(Key::Backspace, BARE));
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "compare #123 with ");
    rt.key(primary_chord(Platform::Mac, 'z'));
    settle(&mut rt);
    rt.key(primary_chord(Platform::Mac, 'a'));
    rt.frame(0.0);
    rt.key(primary_chord(Platform::Mac, 'c'));
    rt.frame(0.0);
    assert_eq!(
        clipboard.content().unwrap().text(),
        format!("compare #123 with {url}")
    );

    rt.key(key_event(Key::Enter, BARE));
    settle(&mut rt);
    let prompt = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt { request, .. }) => Some(request.prompt),
            _ => None,
        })
        .expect("prompt submitted");
    assert_eq!(prompt.references.len(), 1);
    assert_eq!(prompt.references[0].target.url, url);
    assert_eq!(
        prompt.references[0].span.range().start,
        "compare #123 with ".len()
    );
}

#[test]
fn expanding_a_collapsed_paste_restores_each_reference_and_keeps_code_literal() {
    let (mut rt, mut replies, _) =
        open_session(&idle_session("Collapsed references"), Platform::Mac);
    let pasted = "> https://github.com/other/tools/issues/3\n- https://github.com/other/tools/pull/6\n`https://github.com/other/tools/issues/7`";
    rt.paste(pasted);
    settle(&mut rt);
    assert!(rt.state.composer.text.contains("2 references"));
    rt.key(primary_chord(Platform::Mac, 'e'));
    settle(&mut rt);
    assert_eq!(
        rt.state.composer.text,
        "> other/tools#3\n- other/tools#6\n`https://github.com/other/tools/issues/7` "
    );
    assert_eq!(rt.state.composer.pills().count(), 2);
    rt.key(primary_chord(Platform::Mac, 'z'));
    settle(&mut rt);
    assert!(rt.state.composer.text.contains("2 references"));
    rt.key(key_event(Key::Enter, BARE));
    rt.frame(0.0);
    let prompt = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt { request, .. }) => Some(request.prompt),
            _ => None,
        })
        .expect("prompt submitted");
    assert_eq!(prompt.references.len(), 2);
    assert_eq!(prompt.references[0].target.display_key, "#3");
    assert_eq!(prompt.references[1].target.display_key, "#6");
}

#[test]
fn copying_a_reference_from_its_pill_menu_keeps_the_fragment_and_draft_intact() {
    let (mut rt, _, recorded) = open_session(&idle_session("Copy link"), Platform::Mac);
    let url = "https://github.com/other/tools/issues/123#issuecomment-45";
    rt.paste(url);
    settle(&mut rt);
    let (x, y) = pill_center_in_composer(&rt);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(popup_titles(&rt), ["Copy link", "Remove"]);
    rt.resolve_popup(Some(crate::transcript::COPY_LINK.0))
        .unwrap();
    rt.frame(0.0);
    assert_eq!(recorded.copied.borrow().as_slice(), [url]);
    assert_eq!(rt.state.composer.text, "other/tools#123");
}
