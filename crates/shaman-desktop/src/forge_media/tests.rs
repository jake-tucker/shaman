use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::forge_media::{
    ForgeMedia, ForgeMediaBytes, ForgeMediaFailure, ForgeMediaRequest,
};
use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
use shaman_protocol::{ForgeErrorKind, Outlook, SessionTimestamp};

use super::{
    INLINE_MAX_HEIGHT, LIGHTBOX_IMAGE_KEY, LIGHTBOX_SCRIM_KEY, MOST_PIXELS, PREVIEW_SIDE,
    PREVIEWS_BUDGET, fitted, frame_pixels, whole_limits,
};
use crate::pictures::assets::{animated_gif, animated_webp, solid_png};
use crate::pictures::{PictureState, VIEWER_PILL_TEXT_KEY};
use crate::platform::Platform;
use crate::run::Ask;
use crate::testing::{NOW, Opened, asked, element, find, hand, press, running, text_of, within};
use crate::window::{SessionClock, Window};

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

/// Where each image of the body stands.
const SHOT: &str = "body-0";
const CLIP: &str = "body-1";

fn media(url: &str) -> ForgeMedia {
    ForgeMedia {
        origin: Outlook::Local,
        url: url.to_owned(),
        repo: Some("o/r".to_owned()),
    }
}

fn shot() -> ForgeMedia {
    media("https://github.com/user-attachments/assets/shot.png")
}

fn numbered(index: usize) -> ForgeMedia {
    media(&format!("https://github.com/o/r/{index}.png"))
}

/// What an issue's body shows: an image its author described, and one they did not.
fn body_images() -> [(ForgeMedia, &'static str); 2] {
    [
        (shot(), "The new sheet"),
        (media("https://github.com/o/r/raw/main/clip.mp4"), ""),
    ]
}

/// The app's own window, attached, showing [`body_images`] over its panes.
fn opened() -> (Opened, Replies) {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    asked(&mut replies);
    opened
        .rt
        .update(|window, _| window.forge_media.posed = body_images().to_vec());
    settle(&mut opened.rt);
    (opened, replies)
}

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..4 {
        rt.frame(0.25);
    }
}

fn show(rt: &mut Runtime<Window>, shown: &[ForgeMedia]) {
    let shown = shown.to_vec();
    rt.update(move |window, _| window.show_forge_media(shown));
}

fn show_body(rt: &mut Runtime<Window>) {
    show(rt, &body_images().map(|(media, _)| media));
}

/// The fetches asked since this was last asked, in order.
fn fetches(replies: &mut Replies) -> Vec<(ForgeMediaRequest, ForgeMedia)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchForgeMedia { request, media }) => {
                Some((request, media))
            }
            _ => None,
        })
        .collect()
}

fn land(rt: &mut Runtime<Window>, request: ForgeMediaRequest, bytes: Vec<u8>) {
    hand(
        rt,
        RuntimeEvent::ForgeMediaFetched {
            request,
            result: Ok(ForgeMediaBytes(Arc::from(bytes))),
        },
    );
    rt.update(|window, _| window.forge_media.held().wait_all_decoded());
    rt.frame(0.0);
}

fn fail(rt: &mut Runtime<Window>, request: ForgeMediaRequest, failure: ForgeMediaFailure) {
    hand(
        rt,
        RuntimeEvent::ForgeMediaFetched {
            request,
            result: Err(failure),
        },
    );
}

/// The body's images asked for and answered: the first drawn, the second refused as no image.
fn shown_body() -> (Opened, Replies) {
    let (mut opened, mut replies) = opened();
    show_body(&mut opened.rt);
    let asked = fetches(&mut replies);
    land(
        &mut opened.rt,
        asked[0].0,
        solid_png(320, 200, [46, 125, 210]),
    );
    fail(&mut opened.rt, asked[1].0, ForgeMediaFailure::Refused);
    (opened, replies)
}

/// A clock the test moves, told to the window.
fn clocked(rt: &mut Runtime<Window>) -> Rc<Cell<u64>> {
    let clock = Rc::new(Cell::new(NOW));
    let told = clock.clone();
    rt.update(move |window, _| window.session_clock = SessionClock::at(told));
    clock
}

/// A PNG of `width × height` pixels of one shade, a bit each, which compresses to next to nothing.
fn compressed_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::One);
    encoder
        .write_header()
        .and_then(|mut writer| {
            writer.write_image_data(&vec![0xff; width.div_ceil(8) as usize * height as usize])
        })
        .expect("encode the PNG");
    out
}

fn escape(rt: &mut Runtime<Window>) {
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(rt);
}

fn focused(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|element| element.focused && !element.exiting)
        .and_then(|element| element.key)
}

#[test]
fn an_image_is_asked_for_once_through_its_own_server() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    let elsewhere = ForgeMedia {
        origin: Outlook::Remote("studio".to_owned()),
        ..shot()
    };
    show(rt, &[shot(), elsewhere.clone()]);
    let first = fetches(&mut replies);
    assert_eq!(
        first
            .iter()
            .map(|(_, media)| media.clone())
            .collect::<Vec<_>>(),
        [shot(), elsewhere],
        "the same address through another server is another image"
    );
    assert_ne!(first[0].0, first[1].0);

    show(rt, &[shot()]);
    assert_eq!(fetches(&mut replies), [], "it is on its way");
    land(rt, first[0].0, solid_png(8, 8, [1, 2, 3]));
    show(rt, &[shot()]);
    assert_eq!(fetches(&mut replies), [], "it is here");
}

#[test]
fn an_image_says_it_is_on_its_way_and_then_is_drawn_at_its_size() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    show(rt, &[shot()]);
    rt.frame(0.0);
    let loading = element(rt, SHOT);
    assert_eq!(loading.role, "image");
    assert_eq!(loading.label.as_deref(), Some("The new sheet"));
    assert_eq!(text_of(rt, SHOT), "The new sheet");

    let asked = fetches(&mut replies);
    land(rt, asked[0].0, solid_png(320, 200, [46, 125, 210]));
    let drawn = element(rt, SHOT);
    assert_eq!(drawn.role, "image");
    assert_eq!(drawn.label.as_deref(), Some("The new sheet"));
    assert_eq!([drawn.rect[2], drawn.rect[3]], [320.0, 200.0]);
}

#[test]
fn an_image_past_its_room_is_drawn_smaller_and_whole() {
    assert_eq!(fitted([320, 200], 600.0), [320.0, 200.0]);
    assert_eq!(fitted([1_200, 400], 600.0), [600.0, 200.0]);
    assert_eq!(
        fitted([100, 8_000], 600.0),
        [5.25, INLINE_MAX_HEIGHT],
        "a tall one gives way by its height"
    );
}

// ---- The lightbox ----

#[test]
fn pressing_an_image_opens_it_over_the_window_and_escape_gives_the_keys_back() {
    let (mut opened, _replies) = shown_body();
    let rt = &mut opened.rt;
    assert!(find(rt, LIGHTBOX_SCRIM_KEY).is_none());
    let before = focused(rt);

    press(rt, SHOT);
    settle(rt);
    assert!(rt.state.overlay_open());
    let image = element(rt, LIGHTBOX_IMAGE_KEY);
    assert_eq!(image.label.as_deref(), Some("The new sheet"));
    assert_eq!(text_of(rt, VIEWER_PILL_TEXT_KEY), "The new sheet");
    // Nothing of the window is drawn over its backdrop but the lightbox itself.
    let keys: Vec<_> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.key)
        .collect();
    let at = |key: &str| keys.iter().position(|drawn| drawn == key).unwrap();
    assert!(at(SHOT) < at(LIGHTBOX_SCRIM_KEY));
    assert!(at("composer-box") < at(LIGHTBOX_SCRIM_KEY));
    assert!(at(LIGHTBOX_SCRIM_KEY) < at(LIGHTBOX_IMAGE_KEY));

    // It keeps the keys as the window goes on drawing, and the window's own chords do nothing under it.
    let holds = focused(rt);
    assert_ne!(holds, before);
    settle(rt);
    assert_eq!(focused(rt), holds);
    let primary = match Platform::current() {
        Platform::Mac => Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
        Platform::Windows | Platform::Linux => Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    };
    rt.key(KeyEvent {
        key: Key::Command('p'),
        mods: primary,
    });
    settle(rt);
    assert!(!rt.state.model.command_palette().is_open());

    escape(rt);
    assert!(!rt.state.forge_media.lightbox_open());
    assert!(!rt.state.overlay_open());
    assert!(find(rt, LIGHTBOX_SCRIM_KEY).is_none());
    assert_eq!(focused(rt), before);
}

/// Whatever becomes of its image, an open lightbox is drawn, and shuts: dropped from the store, still being decoded, or
/// one that could not be.
#[test]
fn an_open_lightbox_is_never_left_undrawn() {
    let (mut opened, _replies) = shown_body();
    let rt = &mut opened.rt;
    press(rt, SHOT);
    rt.update(|window, _| window.forge_media.held().forget(&shot()));
    settle(rt);
    assert_eq!(
        element(rt, LIGHTBOX_IMAGE_KEY).label.as_deref(),
        Some("The new sheet"),
        "it holds the image for itself"
    );

    // On a cache whose decode has not finished, it says it is on its way.
    let pending = rune::ImageCache::new(Arc::new(|| {})).load(compressed_png(6_000, 4_000));
    rt.update(move |window, _| window.forge_media.pose_whole(pending));
    rt.frame(0.0);
    assert!(find(rt, LIGHTBOX_SCRIM_KEY).is_some());
    assert!(find(rt, LIGHTBOX_IMAGE_KEY).is_some());

    let broken = rune::ImageCache::new(Arc::new(|| {})).load(b"not an image".to_vec());
    let _ = broken.wait();
    rt.update(move |window, _| window.forge_media.pose_whole(broken));
    rt.frame(0.0);
    let said: Vec<_> = within(rt, LIGHTBOX_IMAGE_KEY)
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    assert_eq!(said[0], "Could not load picture");
    assert!(
        said.iter().any(|text| text == "The new sheet ↗"),
        "and offers the browser: {said:?}"
    );

    escape(rt);
    assert!(!rt.state.forge_media.lightbox_open());
}

// ---- What cannot be drawn ----

/// What is no image, is past 10 MiB, or that the Forge would not give: each is a link by its name, opened by the
/// system's browser.
#[test]
fn what_no_server_passes_on_is_a_link_by_its_name() {
    let (mut opened, _replies) = shown_body();
    let rt = &mut opened.rt;
    let link = element(rt, CLIP);
    assert_eq!(link.role, "link");
    assert_eq!(text_of(rt, CLIP), "clip.mp4 ↗");
    press(rt, CLIP);
    assert_eq!(
        *opened.recorded.opened.borrow(),
        ["https://github.com/o/r/raw/main/clip.mp4"]
    );
    assert!(!rt.state.forge_media.lightbox_open());
}

#[test]
fn bytes_rune_cannot_draw_and_a_forge_s_refusal_stand_as_links_too() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    show_body(rt);
    let asked = fetches(&mut replies);
    land(rt, asked[0].0, b"not an image at all".to_vec());
    fail(
        rt,
        asked[1].0,
        ForgeMediaFailure::Forge(ForgeErrorKind::NotFound),
    );
    assert_eq!(text_of(rt, SHOT), "The new sheet ↗");
    assert_eq!(text_of(rt, CLIP), "clip.mp4 ↗");
}

/// What an image measures is read from its header, so one of few bytes and very many pixels is never decoded, and
/// stands as a link.
#[test]
fn an_image_of_few_bytes_and_too_many_pixels_is_never_decoded() {
    let huge = compressed_png(8_000, 8_000);
    assert!(huge.len() < 64 * 1024, "{} bytes", huge.len());
    const { assert!(8_000 * 8_000 > MOST_PIXELS) };
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    show(rt, &[shot()]);
    let asked = fetches(&mut replies);
    land(rt, asked[0].0, huge);
    assert_eq!(text_of(rt, SHOT), "The new sheet ↗");
    rt.update(|window, _| {
        let held = window.forge_media.held();
        assert_eq!(held.decoded_bytes(), 0);
        assert_eq!(held.total_bytes(), 0, "nor are its bytes kept");
    });
    show(rt, &[shot()]);
    assert_eq!(fetches(&mut replies), [], "it would only be refused again");
}

/// A large image a body may show costs its preview there, and its pixels only while the lightbox shows them.
#[test]
fn a_large_image_is_held_as_a_preview_and_decoded_whole_for_the_lightbox_alone() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    show(rt, &[shot()]);
    let asked = fetches(&mut replies);
    land(rt, asked[0].0, compressed_png(5_120, 2_880));
    assert_eq!(element(rt, SHOT).rect[2], 600.0);
    rt.update(|window, _| {
        let held = window.forge_media.held();
        let size = held.image(&shot()).and_then(rune::Image::size).unwrap();
        assert_eq!(size, [PREVIEW_SIDE as u32, 720]);
        assert!(held.decoded_bytes() < 8 * 1024 * 1024);
    });

    press(rt, SHOT);
    let whole = rt
        .state
        .forge_media
        .lightbox
        .as_ref()
        .unwrap()
        .whole
        .clone();
    assert_eq!(whole.wait(), Ok([5_120, 2_880]));
    drop(whole);
    settle(rt);
    assert!(find(rt, LIGHTBOX_IMAGE_KEY).is_some());
    escape(rt);
    rt.update(|window, _| {
        assert!(window.forge_media.lightbox.is_none());
        assert!(window.forge_media.held().decoded_bytes() < 8 * 1024 * 1024);
    });
}

// ---- What is held ----

/// The bytes held stay within 64 MiB, the image shown longest ago dropped first and asked for again as it is next
/// shown.
#[test]
fn the_image_shown_longest_ago_is_dropped_past_64_mib() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    rt.update(|window, _| {
        assert_eq!(window.forge_media.held().budget(), 64 * 1024 * 1024);
    });
    let png = solid_png(32, 32, [1, 2, 3]);
    let size = png.len();
    rt.update(move |window, _| window.forge_media.held().set_budget(size * 2));

    show(rt, &[shot(), numbered(1)]);
    let asked = fetches(&mut replies);
    land(rt, asked[0].0, png.clone());
    land(rt, asked[1].0, png.clone());
    // The second is the last to have come, but the first the last shown.
    show(rt, &[shot()]);
    show(rt, &[numbered(2)]);
    let asked = fetches(&mut replies);
    land(rt, asked[0].0, png);
    rt.update(move |window, _| {
        let held = window.forge_media.held();
        assert!(held.contains(&shot()));
        assert!(!held.contains(&numbered(1)), "shown longest ago");
        assert!(held.contains(&numbered(2)));
        assert_eq!(held.total_bytes(), size * 2);
        assert!(matches!(held.state_of(&numbered(1)), PictureState::Loading));
    });
    show(rt, &[numbered(1)]);
    assert_eq!(fetches(&mut replies)[0].1, numbered(1), "fetched again");
}

/// The previews decoded keep to a budget of their own, the one shown longest ago let go first, and decoded again from
/// the bytes held, with nothing fetched, as it is next shown.
#[test]
fn previews_past_their_budget_are_let_go_and_decoded_again_as_shown() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    let previews: Vec<_> = (0..4).map(numbered).collect();
    show(rt, &previews);
    let asked = fetches(&mut replies);
    land(rt, asked[0].0, compressed_png(2_000, 1_000));
    let each = rt.state.forge_media.held.decoded_bytes();
    assert!(each > 0 && each * 8 < PREVIEWS_BUDGET);
    rt.update(move |window, _| window.forge_media.held().set_preview_budget(each * 2));
    // Only the last is in view by the time the rest come.
    show(rt, &[numbered(3)]);
    // Each of its own size, so Rune decodes each for itself.
    for (index, (request, _)) in asked.iter().enumerate().skip(1) {
        land(rt, *request, compressed_png(2_000, 1_000 - index as u32));
    }
    rt.update(move |window, _| {
        let held = window.forge_media.held();
        assert!(held.decoded_bytes() <= each * 2);
        assert!(held.contains(&numbered(0)), "its bytes stay");
        assert!(held.image(&numbered(0)).is_none());
        assert!(held.image(&numbered(3)).is_some());
    });

    show(rt, &[numbered(0)]);
    assert_eq!(fetches(&mut replies), [], "nothing is fetched again");
    rt.update(move |window, _| {
        let held = window.forge_media.held();
        held.wait_all_decoded();
        assert!(matches!(
            held.state_of(&numbered(0)),
            PictureState::Ready(_)
        ));
        assert!(held.decoded_bytes() <= each * 2);
    });
}

// ---- What may be fetched again ----

/// What its Server passes on to nobody, or the Forge has not, is a link from then on; what could not be fetched just
/// then is asked for again as it is shown once a wait has passed, longer each time it fails.
#[test]
fn a_failure_that_may_pass_is_asked_for_again_and_one_that_will_not_is_not() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    let clock = clocked(rt);
    let images: Vec<_> = (0..4).map(numbered).collect();
    show(rt, &images);
    let asked = fetches(&mut replies);
    let until = SessionTimestamp(NOW + 60_000);
    for ((request, _), failure) in asked.into_iter().zip([
        ForgeMediaFailure::Refused,
        ForgeMediaFailure::Forge(ForgeErrorKind::NotFound),
        ForgeMediaFailure::Unanswered,
        ForgeMediaFailure::Forge(ForgeErrorKind::RateLimited {
            retry_at: Some(until),
            secondary: false,
        }),
    ]) {
        fail(rt, request, failure);
    }
    let mut asked_at = |rt: &mut Runtime<Window>, after: u64| {
        clock.set(NOW + after);
        show(rt, &images);
        fetches(&mut replies)
    };
    assert_eq!(asked_at(rt, 14_999), []);
    let again = asked_at(rt, 15_000);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1, numbered(2), "the server may be back");
    assert!(
        matches!(
            rt.state.forge_media.held.state_of(&numbered(2)),
            PictureState::Failed
        ),
        "a link until it comes to something"
    );
    fail(rt, again[0].0, ForgeMediaFailure::Unanswered);

    assert_eq!(asked_at(rt, 44_999), [], "twice as long a wait");
    let again = asked_at(rt, 60_000);
    let named: Vec<_> = again.iter().map(|(_, media)| media.clone()).collect();
    assert_eq!(named, [numbered(2), numbered(3)], "the limit has passed");
    land(rt, again[1].0, solid_png(8, 8, [1, 2, 3]));
    assert!(matches!(
        rt.state.forge_media.held.state_of(&numbered(3)),
        PictureState::Ready(_)
    ));
}

/// A run that ended answers nothing it was asked: the next is asked afresh, what the last could not fetch among it, and
/// an answer late from the last lands nowhere.
#[test]
fn a_run_that_ended_leaves_what_it_owed_to_the_next() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    show(rt, &[shot(), numbered(1), numbered(2)]);
    let before = fetches(&mut replies);
    fail(rt, before[1].0, ForgeMediaFailure::Unanswered);
    fail(rt, before[2].0, ForgeMediaFailure::Refused);
    rt.update(|window, _| window.end_run());
    let mut replies = running(rt);
    // Asked for as the next begins, since they are in view still, with nothing said of them again.
    let after = fetches(&mut replies);
    let named: HashSet<_> = after.iter().map(|(_, media)| media.clone()).collect();
    assert_eq!(after.len(), 2);
    assert_eq!(named, HashSet::from([shot(), numbered(1)]));
    assert!(
        after
            .iter()
            .all(|(request, _)| before.iter().all(|(was, _)| was != request))
    );
    land(rt, before[0].0, solid_png(8, 8, [1, 2, 3]));
    assert!(matches!(
        rt.state.forge_media.held.state_of(&shot()),
        PictureState::Loading
    ));
}

/// What is in view is asked for again by itself as its wait ends, the window woken for it, and no more once the surface
/// showing it went.
#[test]
fn an_image_in_view_is_asked_for_again_as_its_wait_ends() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    let clock = clocked(rt);
    show(rt, &[numbered(0), numbered(1)]);
    for (request, _) in fetches(&mut replies) {
        fail(rt, request, ForgeMediaFailure::Unanswered);
    }
    let next = |rt: &Runtime<Window>| {
        rt.state
            .forge_media
            .held
            .next_retry(SessionTimestamp(clock.get()))
            .map(|at| at.0)
    };
    assert_eq!(next(rt), Some(NOW + 15_000));
    show(rt, &[numbered(1)]);
    clock.set(NOW + 15_000);
    rt.frame(15.0);
    let again = fetches(&mut replies);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1, numbered(1), "the one still in view");
    settle(rt);
    assert_eq!(fetches(&mut replies), [], "it is on its way");
    fail(rt, again[0].0, ForgeMediaFailure::Unanswered);

    show(rt, &[]);
    assert_eq!(next(rt), None);
    clock.set(NOW + 3_600_000);
    settle(rt);
    assert_eq!(fetches(&mut replies), [], "no one looks at it");
}

/// Too many failures forget those that lapse before any that last: what will never be drawn is not fetched again to make
/// room for what may be.
#[test]
fn what_lapses_is_forgotten_before_what_lasts() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    rt.update(|window, _| {
        for index in 0..600 {
            window.forge_media.held().seed_failed(numbered(index));
        }
    });
    let lapsing: Vec<_> = (1_000..1_600).map(numbered).collect();
    show(rt, &lapsing);
    let asked = fetches(&mut replies);
    show(rt, &[]);
    rt.update(move |window, _| {
        for (request, _) in asked {
            window.land_forge_media(request, Err(ForgeMediaFailure::Unanswered));
        }
        assert_eq!(window.forge_media.held().failures(), 600 + 512);
    });
    let lasting: Vec<_> = (0..600).map(numbered).collect();
    show(rt, &lasting);
    assert_eq!(fetches(&mut replies), [], "none that lasts was forgotten");
}

/// All that is in view stays drawn however much it takes, its bytes and its previews alike, and showing it again and
/// again draws nothing afresh.
#[test]
fn what_is_in_view_is_never_let_go_for_want_of_room() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    let images: Vec<_> = (0..5).map(numbered).collect();
    let png = |index: usize| compressed_png(2_000, 1_000 - index as u32);
    let room = png(0).len() * 2;
    rt.update(move |window, _| {
        let held = window.forge_media.held();
        held.set_budget(room);
        held.set_preview_budget(1);
    });
    show(rt, &images);
    for (index, (request, _)) in fetches(&mut replies).into_iter().enumerate() {
        land(rt, request, png(index));
    }
    let all_drawn = |rt: &Runtime<Window>| {
        let held = &rt.state.forge_media.held;
        images
            .iter()
            .all(|media| matches!(held.state_of(media), PictureState::Ready(_)))
    };
    assert!(all_drawn(rt));
    assert!(
        !rt.state.forge_media.held.contains(&images[0]),
        "its bytes were dropped"
    );

    let revision = rt.state.forge_media.held.revision();
    for _ in 0..10 {
        show(rt, &images);
        rt.frame(1.0 / 60.0);
    }
    assert!(all_drawn(rt));
    assert_eq!(rt.state.forge_media.held.revision(), revision);
    assert_eq!(fetches(&mut replies), []);

    // Out of view, what is past the budget goes.
    show(rt, &images[4..]);
    rt.update(|window, _| {
        let held = window.forge_media.held();
        assert!(held.image(&numbered(0)).is_none());
        assert!(held.image(&numbered(4)).is_some());
    });
}

/// A body's previews stand still, and so does the lightbox on an animation whose frames are too large to play; a
/// smaller one plays there.
#[test]
fn an_animation_plays_in_the_lightbox_alone_and_only_where_its_frames_are_small() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    show(rt, &[shot()]);
    let request = fetches(&mut replies)[0].0;
    let gif = animated_gif(320, 200, [1, 2, 3], [200, 100, 50]);
    land(rt, request, gif.clone());
    let preview = rt.state.forge_media.held.image(&shot()).unwrap();
    assert!(!preview.is_animated());
    press(rt, SHOT);
    let whole = &rt.state.forge_media.lightbox.as_ref().unwrap().whole;
    whole.wait().unwrap();
    assert!(whole.is_animated());

    assert_eq!(frame_pixels(&gif), Some(64_000));
    let webp = animated_webp(320, 200, [1, 2, 3, 255], [200, 100, 50, 255]);
    assert_eq!(frame_pixels(&webp), Some(64_000));
    assert_eq!(frame_pixels(&solid_png(30, 20, [1, 2, 3])), Some(600));
    assert_eq!(frame_pixels(b"GIF89a"), None);
    let mut large = gif;
    large[6..10].copy_from_slice(&[0x70, 0x17, 0xa0, 0x0f]); // 6000 by 4000
    assert_eq!(frame_pixels(&large), Some(24_000_000));
    assert!(whole_limits(&large).first_frame_only());
}
