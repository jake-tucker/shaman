use std::sync::Arc;

use rune::{App, AppSpec, Cx, El, Key, KeyEvent, Mods, Runtime, col};
use shaman_client_model::forge_media::{ForgeMedia, ForgeMediaBytes, ForgeMediaRequest};
use shaman_client_model::integrations::ForgeFailure;
use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
use shaman_protocol::{ForgeErrorKind, Outlook};

use super::{INLINE_MAX_HEIGHT, LIGHTBOX_IMAGE_KEY, LIGHTBOX_SCRIM_KEY, fitted, image};
use crate::pictures::PictureState;
use crate::pictures::assets::solid_png;
use crate::run::Ask;
use crate::testing::{Opened, Opening, asked, element, find, hand, press, running, text_of};
use crate::window::Window;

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

/// What an issue's body shows: an image its author described, and one they did not.
fn body_images() -> [(ForgeMedia, &'static str); 2] {
    [
        (shot(), "The new sheet"),
        (media("https://github.com/o/r/raw/main/clip.mp4"), ""),
    ]
}

/// A body showing [`body_images`] under whatever the lightbox lays over it, as the surface that comes to show one will.
fn body_view(window: &Window, cx: &mut Cx<Window>) -> El {
    let styles = crate::theme::styles(window.theme, crate::theme::Form::Light);
    let mut body = col().w_full().h_full().gap(8.0);
    for (index, (media, alt)) in body_images().into_iter().enumerate() {
        body = body.child(image(
            window,
            &media,
            alt,
            format!("body-{index}"),
            600.0,
            &styles.kit,
        ));
    }
    let mut layer = Vec::new();
    super::view(window, &styles.kit, cx.is_reduced_motion(), &mut layer);
    rune_kit::root(body, layer)
}

fn opened() -> (Opened, Replies) {
    let mut opened = Opening::new().open_in(|window| {
        let spec = AppSpec {
            poll: Some(|window: &mut Window, clock, tx| window.poll_forge_media(clock, tx)),
            ..AppSpec::new(
                "Forge media",
                window.size.points(),
                || unreachable!("App::init supplies the window"),
                body_view,
            )
        };
        App::new(spec).init(move || window)
    });
    let mut replies = running(&mut opened.rt);
    asked(&mut replies);
    (opened, replies)
}

fn show(rt: &mut Runtime<Window>, shown: &[ForgeMedia]) {
    let shown = shown.to_vec();
    rt.update(move |window, _| window.show_forge_media(shown));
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

fn fail(rt: &mut Runtime<Window>, request: ForgeMediaRequest, kind: Option<ForgeErrorKind>) {
    hand(
        rt,
        RuntimeEvent::ForgeMediaFetched {
            request,
            result: Err(ForgeFailure::new(kind, "no image")),
        },
    );
}

/// The body's images asked for and answered: the first drawn, the second refused as no image.
fn shown_body() -> (Opened, Replies) {
    let (mut opened, mut replies) = opened();
    show(&mut opened.rt, &body_images().map(|(media, _)| media));
    let asked = fetches(&mut replies);
    land(
        &mut opened.rt,
        asked[0].0,
        solid_png(320, 200, [46, 125, 210]),
    );
    fail(&mut opened.rt, asked[1].0, None);
    (opened, replies)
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

#[test]
fn pressing_an_image_opens_it_in_the_lightbox_which_escape_shuts() {
    let (mut opened, _replies) = shown_body();
    let rt = &mut opened.rt;
    assert!(find(rt, LIGHTBOX_SCRIM_KEY).is_none());

    press(rt, SHOT);
    assert!(rt.state.overlay_open());
    assert!(find(rt, LIGHTBOX_SCRIM_KEY).is_some());
    let image = element(rt, LIGHTBOX_IMAGE_KEY);
    assert_eq!(image.label.as_deref(), Some("The new sheet"));
    assert_eq!(
        text_of(rt, crate::pictures::VIEWER_PILL_TEXT_KEY),
        "The new sheet"
    );

    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0);
    assert!(!rt.state.forge_media.lightbox_open());
    assert!(!rt.state.overlay_open());
}

/// What is no image, is past 10 MiB, or that the Forge would not give: each is a link by its name, opened by the
/// system's browser, and asked for no more.
#[test]
fn what_no_server_passes_on_is_a_link_by_its_name() {
    let (mut opened, mut replies) = shown_body();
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

    show(rt, &body_images().map(|(media, _)| media));
    assert_eq!(fetches(&mut replies), []);
}

#[test]
fn bytes_rune_cannot_draw_and_a_forge_s_refusal_stand_as_links_too() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    show(rt, &body_images().map(|(media, _)| media));
    let asked = fetches(&mut replies);
    land(rt, asked[0].0, b"not an image at all".to_vec());
    fail(rt, asked[1].0, Some(ForgeErrorKind::NotFound));
    assert_eq!(text_of(rt, SHOT), "The new sheet ↗");
    assert_eq!(text_of(rt, CLIP), "clip.mp4 ↗");
}

/// The bytes held stay within 64 MiB, the image shown longest ago dropped first and asked for again as it is next
/// shown; the one in the lightbox is shown all the while, so never the one dropped.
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

    let numbered = |index: usize| media(&format!("https://github.com/o/r/{index}.png"));
    show(rt, &[shot(), numbered(1)]);
    let asked = fetches(&mut replies);
    land(rt, asked[0].0, png.clone());
    land(rt, asked[1].0, png.clone());
    // The second is the last to have come, but the first the last shown.
    show(rt, &[shot()]);
    show(rt, &[numbered(2)]);
    let asked = fetches(&mut replies);
    land(rt, asked[0].0, png.clone());
    rt.update(move |window, _| {
        let held = window.forge_media.held();
        assert!(held.contains(&shot()));
        assert!(!held.contains(&numbered(1)), "shown longest ago");
        assert!(held.contains(&numbered(2)));
        assert_eq!(held.total_bytes(), size * 2);
        assert!(matches!(held.state_of(&numbered(1)), PictureState::Loading));
    });

    show(rt, &[numbered(1)]);
    let asked = fetches(&mut replies);
    assert_eq!(asked[0].1, numbered(1), "it is fetched again");
    press(rt, SHOT);
    // Shown once the lightbox stood, the other would otherwise be the later of the two.
    show(rt, &[numbered(2)]);
    land(rt, asked[0].0, png);
    rt.update(move |window, _| {
        let held = window.forge_media.held();
        assert!(held.contains(&shot()), "the lightbox shows it");
        assert!(!held.contains(&numbered(2)));
    });
}

/// A run that ended answers nothing it was asked: the next is asked afresh, and an answer late from the last lands
/// nowhere.
#[test]
fn a_run_that_ended_leaves_its_fetches_to_the_next() {
    let (mut opened, mut replies) = opened();
    let rt = &mut opened.rt;
    show(rt, &[shot()]);
    let before = fetches(&mut replies);
    rt.update(|window, _| window.end_run());
    show(rt, &[shot()]);
    let mut replies = running(rt);
    asked(&mut replies);

    show(rt, &[shot()]);
    let after = fetches(&mut replies);
    assert_eq!(after.len(), 1);
    assert_ne!(after[0].0, before[0].0);
    land(rt, before[0].0, solid_png(8, 8, [1, 2, 3]));
    assert!(matches!(
        rt.state.forge_media.held.state_of(&shot()),
        PictureState::Loading
    ));
}
