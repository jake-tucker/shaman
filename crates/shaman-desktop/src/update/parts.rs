//! What the software update's surfaces draw alike: the release notes, the staged update's checks, the guidance for an
//! install upgraded by hand, and a download's progress.

use std::hash::{Hash as _, Hasher as _};

use rune::{Cursor, El, Icon, ScrollSpec, Tx, col, el, memo, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Markdown, MarkdownStyle, MissingImage};
use shaman_client_model::issues::plain;
use shaman_client_model::status::StatusRole;
use shaman_client_model::update::{
    ReleaseNotesReading, UpdateOffer, manual_reason_words, verification_items,
};
use shaman_protocol::update::{ManualGuidance, VerificationSummary};

use crate::issues::body::Readable;
use crate::pictures::markdown::rewrite_unmatched_images;
use crate::theme::{self, Styles};
use crate::window::Window;

/// An upward arrow in a circle: an update.
pub(crate) static UPDATE_ICON: Icon = Icon {
    name: "update-arrow",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.15" fill="none"/><path d="M8 10.75V5.25M5.5 7.5 8 5l2.5 2.5" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// A shield with a check in it: a check the staged update passed.
pub(crate) static SHIELD_CHECK_ICON: Icon = Icon {
    name: "update-shield-check",
    view: 16.0,
    body: r#"<path d="M8 2.2 13 4.2v3.6c0 3-2.1 5.1-5 6-2.9-.9-5-3-5-6V4.2L8 2.2Z" stroke="currentColor" stroke-width="1.1" stroke-linejoin="round" fill="none"/><path d="M5.75 8.1 7.3 9.65 10.4 6.55" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Two arrows chasing each other: checking again.
pub(crate) static REFRESH_ICON: Icon = Icon {
    name: "update-refresh",
    view: 16.0,
    body: r#"<path d="M12.75 6.5A5 5 0 0 0 3.9 4.9M3.25 9.5a5 5 0 0 0 8.85 1.6" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" fill="none"/><path d="M12.9 3.5v3.1H9.8M3.1 12.5V9.4h3.1" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Two sheets, one over the other: copying.
static COPY_ICON: Icon = Icon {
    name: "update-copy",
    view: 16.0,
    body: r#"<rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1.25" stroke="currentColor" stroke-width="1.1" fill="none"/><path d="M3.75 10.5H3.5a1 1 0 0 1-1-1V3.5a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v.25" stroke="currentColor" stroke-width="1.1" stroke-linecap="round" fill="none"/>"#,
};

/// The link at the foot of the release notes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NotesFoot {
    /// "View full release notes →", opening the split sheet.
    Sheet,
    /// "View full release notes on GitHub ↗", opening the release's page in the browser.
    GitHub,
}

/// Renders one release's Markdown safely under `key`: hidden characters and raw HTML stripped, images kept as links or
/// alt text without fetching, and only web URLs clickable.
fn release_markdown(
    key: String,
    markdown: &str,
    style: &MarkdownStyle,
    styles_version: u64,
    kit: &Kit,
) -> El {
    let mut hasher = std::hash::DefaultHasher::new();
    markdown.hash(&mut hasher);
    let revision = hasher.finish();
    memo(key.clone(), (styles_version, revision), || {
        let readable = Readable::of(markdown);
        let sanitized = rewrite_unmatched_images(&readable.markdown, &[]);
        col().key(key).w_full().min_w(0.0).child(
            Markdown::new(sanitized.as_ref())
                .style(style.clone())
                .missing_image(MissingImage::AltText)
                .selectable(true)
                .wrap_anywhere(true)
                .on_link_tx(|window: &mut Window, url: &str, tx: &mut Tx| {
                    if let Some(url) = plain::web_url(url) {
                        window.services.links.open(tx, url);
                    }
                })
                .on_link_secondary(|window: &mut Window, url: &str, press, tx: &mut Tx| {
                    let link = plain::web_url(url).map(str::to_owned);
                    window.offer_copy(press, link, tx);
                })
                .build(kit),
        )
    })
}

/// The release notes as the window holds them, at most `max_height` tall and scrolled within it: compact, the newest
/// release's Markdown and how many releases more there are; whole, every release's Markdown.
pub(crate) fn release_notes(
    window: &Window,
    key: &str,
    max_height: f32,
    compact: bool,
    foot: NotesFoot,
    styles: &Styles,
    styles_version: u64,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let md_style = if compact {
        &styles.release_notes_compact_markdown
    } else {
        &styles.release_notes_markdown
    };
    let mut content = col().w_full().gap(if compact { 10.0 } else { 14.0 });
    let mut skipped_line = None;
    match window.model.update().release_notes() {
        None | Some(ReleaseNotesReading::Reading) => {
            content = content.child(
                text("Reading release notes…")
                    .key(format!("{key}-reading"))
                    .font(kit.ty.small)
                    .color(c.text_muted),
            );
        }
        Some(ReleaseNotesReading::Failed(_)) => {
            content = content.child(
                text("The release notes could not be read.")
                    .key(format!("{key}-failed"))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            );
        }
        Some(ReleaseNotesReading::Read(notes)) => {
            // The Server lists them newest first.
            let entries = &notes.entries;
            for (index, entry) in entries.iter().enumerate() {
                if compact && index > 0 {
                    let more = entries.len() - 1;
                    skipped_line = Some(
                        text(if more == 1 {
                            "+ 1 skipped version".to_owned()
                        } else {
                            format!("+ {more} skipped versions")
                        })
                        .key(format!("{key}-skipped"))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                    );
                    break;
                }
                let mut block = col()
                    .key(format!("{key}-release-{}", entry.version))
                    .w_full()
                    .min_w(0.0)
                    .gap(4.0)
                    .child(
                        text(format!("v{}", entry.version))
                            .font(kit.ty.ui_medium)
                            .color(c.text_base),
                    )
                    .child(release_markdown(
                        format!("{key}-markdown-{}", entry.version),
                        &entry.markdown,
                        md_style,
                        styles_version,
                        kit,
                    ));
                if index > 0 {
                    block = block
                        .pt(10.0)
                        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base);
                }
                content = content.child(block);
            }
            if notes.truncated && !compact {
                let compare_url = notes.compare_url.clone();
                let label = format!("Older releases are left out: {compare_url}");
                let compare = if let Some(web) = plain::web_url(&compare_url).map(str::to_owned) {
                    let copy_url = web.clone();
                    kit.interactive(
                        row().px(4.0).py(2.0).radius(kit.radius.sm).child(
                            text(label.clone())
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .wrap(),
                        ),
                    )
                    .key(format!("{key}-compare"))
                    .role("link")
                    .label(label)
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .on_press(move |window: &mut Window, tx: &mut Tx| {
                        window.services.links.open(tx, &web);
                    })
                    .on_secondary_press(
                        move |window: &mut Window, press, tx| {
                            window.offer_copy(press, Some(copy_url.clone()), tx);
                        },
                    )
                } else {
                    text(label)
                        .key(format!("{key}-compare"))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap()
                        .selectable(true)
                };
                content = content.child(compare);
            }
        }
    }
    let scroll = col()
        .key(format!("{key}-scroll"))
        .w_full()
        .max_h(max_height)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content);
    let mut outer = col()
        .key(key.to_owned())
        .w_full()
        .min_h(0.0)
        .gap(6.0)
        .child(scroll);
    if let Some(skipped) = skipped_line {
        outer = outer.child(skipped);
    }
    outer.child(row().pt(2.0).child(notes_foot(foot, kit)))
}

/// The link at the foot of the release notes.
fn notes_foot(foot: NotesFoot, kit: &Kit) -> El {
    let c = &kit.c;
    let (words, label, key, role) = match foot {
        NotesFoot::Sheet => (
            "View full release notes →",
            "View full release notes",
            "update-full-notes",
            "button",
        ),
        NotesFoot::GitHub => (
            "View full release notes on GitHub ↗",
            "View full release notes on GitHub",
            "update-github-notes",
            "link",
        ),
    };
    let link = kit
        .interactive(
            row()
                .px(6.0)
                .py(3.0)
                .radius(kit.radius.sm)
                .center_y()
                .child(text(words).font(kit.ty.small_medium).color(c.text_muted)),
        )
        .key(key)
        .role(role)
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer);
    match foot {
        NotesFoot::Sheet => link.on_press(Window::open_update_sheet),
        NotesFoot::GitHub => link.on_press(Window::open_update_release_page),
    }
}

/// "Signed & verified": the staged update passed every check.
pub(crate) fn verified_pill(kit: &Kit) -> El {
    let c = &kit.c;
    row()
        .key("update-verified")
        .gap(4.0)
        .px(7.0)
        .py(2.0)
        .center_y()
        .radius(999.0)
        .fill(c.layer_02)
        .border(0.5, c.border_base)
        .child(rune::icon(&SHIELD_CHECK_ICON, 12.0).color(theme::role(kit, StatusRole::Success)))
        .child(
            text("Signed & verified")
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        )
}

/// Whether the staged update passed every check.
pub(crate) fn all_passed(checks: &VerificationSummary) -> bool {
    verification_items(checks).iter().all(|(passed, _)| *passed)
}

/// Each check the staged update was put through, with whether it passed.
pub(crate) fn verification_badges(checks: &VerificationSummary, kit: &Kit) -> El {
    let c = &kit.c;
    let mut list = col().key("update-checks").w_full().gap(4.0);
    for (index, (passed, what)) in verification_items(checks).into_iter().enumerate() {
        let mark = if passed {
            rune::icon(&SHIELD_CHECK_ICON, 12.0).color(theme::role(kit, StatusRole::Success))
        } else {
            text("×")
                .font(kit.ty.small_medium)
                .color(theme::role(kit, StatusRole::Error))
        };
        list = list.child(
            row()
                .key(format!("update-check-{index}"))
                .gap(6.0)
                .center_y()
                .child(mark)
                .child(text(what).font(kit.ty.small).color(c.text_muted)),
        );
    }
    list
}

/// The guidance for an install upgraded by hand: why, what to do, and the command that does it, with "Copy".
pub(crate) fn manual_guidance(guidance: &ManualGuidance, copied: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let mut card = col()
        .key("update-manual")
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(kit.radius.lg)
        .fill(c.layer_02)
        .border(1.0, c.border_base)
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    text("!")
                        .font(kit.ty.small_medium)
                        .color(theme::role(kit, StatusRole::Warning)),
                )
                .child(
                    text(manual_reason_words(guidance.reason))
                        .key("update-manual-reason")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                ),
        )
        .child(
            text(guidance.message.clone())
                .key("update-manual-message")
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap()
                .selectable(true),
        );
    if let Some(command) = &guidance.suggested_command {
        let words = if copied { "Copied" } else { "Copy" };
        let copy = Button::new(words)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label_with(move |font, ink| {
                row()
                    .gap(4.0)
                    .center_y()
                    .child(rune::icon(&COPY_ICON, 12.0).color(ink))
                    .child(text(words).font(font).color(ink))
            })
            .on_press(Window::copy_update_command)
            .build(kit)
            .key("update-manual-copy");
        card = card.child(
            row()
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.bg_base)
                .border(1.0, c.border_base)
                .child(
                    text(command.clone())
                        .key("update-manual-command")
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .truncate()
                        .selectable(true)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(copy),
        );
    }
    card
}

/// A bar `percent` full, `height` tall, across all the room it is given.
pub(crate) fn progress_bar(percent: u8, height: f32, kit: &Kit) -> El {
    let c = &kit.c;
    let filled = (f32::from(percent.min(100)) / 100.0).clamp(0.0, 1.0);
    let mut track = row()
        .key("update-progress")
        .role("progressbar")
        .label(format!("{percent}%"))
        .w_full()
        .h(height)
        .radius(height * 0.5)
        .clip_rounded(height * 0.5)
        .fill(c.layer_02);
    if filled > 0.0 {
        track = track.child(
            el().h_full()
                .grow(filled)
                .radius(height * 0.5)
                .fill(c.bg_accent),
        );
    }
    if filled < 1.0 {
        track = track.child(el().h_full().grow(1.0 - filled));
    }
    track
}

/// What the surfaces head themselves with: the release an update moves to, or the version running where there is
/// none newer, or Shaman alone before the updater has said.
pub(crate) fn headline(window: &Window) -> String {
    let standing = window.model.update();
    match (standing.newer_release(), standing.snapshot()) {
        (Some(release), _) => format!("Shaman {}", release.version),
        (None, Some(snapshot)) => format!("Shaman v{}", snapshot.current_version),
        (None, None) => "Shaman".to_owned(),
    }
}

/// How the updater stands, in its words, in the colour its tone takes.
pub(crate) fn status(window: &Window, key: &str, kit: &Kit) -> El {
    let status = window.model.update().status();
    let ink = status
        .tone
        .map_or(kit.c.text_muted, |tone| theme::role(kit, tone));
    text(status.words)
        .key(key.to_owned())
        .font(kit.ty.small_medium)
        .color(ink)
}

/// The offers a surface draws as its primary button, the first offered of them.
const PRIMARY: [UpdateOffer; 5] = [
    UpdateOffer::Apply,
    UpdateOffer::Download,
    UpdateOffer::RetryDownload,
    UpdateOffer::RetryCheck,
    UpdateOffer::Check,
];

/// The primary of what may be done of the update as the updater stands, where one of it is a button's.
pub(crate) fn primary_offer(window: &Window) -> Option<UpdateOffer> {
    window
        .model
        .update()
        .offers()
        .into_iter()
        .find(|offer| PRIMARY.contains(offer))
}

/// What a button does when pressed.
type Handler = fn(&mut Window);

/// What a surface's button for `offer` does, and the last part of its key.
fn offer_handler(offer: UpdateOffer) -> Option<(Handler, &'static str)> {
    Some(match offer {
        UpdateOffer::Apply => (Window::open_update_confirm, "update"),
        UpdateOffer::Download => (Window::stage_update, "download"),
        UpdateOffer::RetryDownload | UpdateOffer::RetryCheck => (Window::retry_update, "retry"),
        UpdateOffer::Check => (Window::check_for_update, "check"),
        UpdateOffer::Snooze => (Window::snooze_update, "snooze"),
        UpdateOffer::Close => (Window::close_update_surface, "close-offer"),
        UpdateOffer::CopyCommand | UpdateOffer::CopyReleaseUrl => return None,
    })
}

/// The button for `offer`, saying `words`, keyed `<surface>-<what it does>`.
pub(crate) fn offer_button(
    offer: UpdateOffer,
    words: String,
    variant: ButtonVariant,
    size: ControlSize,
    surface: &str,
    kit: &Kit,
) -> Option<El> {
    let (handler, name) = offer_handler(offer)?;
    Some(
        Button::new(words)
            .variant(variant)
            .control_size(size)
            .on_press(handler)
            .build(kit)
            .key(format!("{surface}-{name}")),
    )
}
