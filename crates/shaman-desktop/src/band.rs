//! The band: the strip above the main view and the Aside, which holds the open Session's header, with what the Session
//! links and its branch's git actions ([`crate::pr::band`]), the Command Palette button and the Aside's toggle at its
//! end. The header is the open Session's Icon and Title, then its Workspace, preceded by its Remote where
//! its Origin is one, and its Checkout State; on the Landing it says "New session", then "on studio" where the Outlook
//! is turned toward the Remote "studio"; for the Provisional Session, the Title its Prompt gives and the place it
//! claims, "new worktree" while the Worktree it begins in is made. What it says, and by what rules,
//! is the model's reading of the header ([`SessionHeader`]), which the TUI's Session header reads too; how it is laid
//! out is the band's.
//!
//! Above the Sidebar the band is Rune's split view's: it holds the Sidebar's toggle, after the traffic lights on a Mac.
//! Where the window's own controls stand over the band is the platform's (`src/platform.rs`): the traffic lights before
//! the Sidebar's toggle on a Mac, the caption buttons over the band's trailing end on Windows, which the band keeps
//! clear, and on Linux nothing, the system's frame standing above the band.

use rune::{El, Tx, el, row, text};
use rune_kit::shell::{self, Toolbar};
use rune_kit::{IconButton, IconButtonVariant, Kit, Loader};
use shaman_client_model::checkouts_and_paths::{CheckoutStateForm, CheckoutStateLabel};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::header::{INITIALISING_TITLE, SessionHeader};
use shaman_client_model::subagent_tree::TrailCrumb;
use shaman_client_model::working::WorkingState;

use crate::icons;
use crate::platform::Controls;
use crate::pr::band::Fit;
use crate::pr::parts::{least_branch, width};
use crate::theme;
use crate::unreachable::UNREACHABLE;
use crate::window::Window;

/// What the band says on the Landing, where no Session is open.
pub(crate) const NEW_SESSION: &str = "New session";

/// What leads the Remote the Landing is turned toward, after "New session".
pub(crate) const ON: &str = "on";

/// What the Aside's toggle is called while the Aside is hidden, and while it shows.
pub(crate) const SHOW_ASIDE: &str = "Show aside";
pub(crate) const HIDE_ASIDE: &str = "Hide aside";

/// What stands between the Remote a Session works on and its Workspace, and
/// between steps in a Subagent's trail.
const REMOTE_SEPARATOR: &str = "›";

/// What parts what Rune's toolbar holds at the band's end.
const TRAILING_GAP: f32 = 4.0;

/// What leads the name of the Peer a peer-owned Subagent opened apart from its parent's tree belongs to.
const FROM: &str = "from";

/// The key of the crumb naming the Peer a peer-owned Subagent opened apart from its parent's tree belongs to.
pub(crate) const BAND_FROM_PEER_KEY: &str = "band-from-peer";

/// The key of the trail container drawn in the band while a Subagent's Session
/// is open.
pub(crate) const BAND_TRAIL_KEY: &str = "band-trail";

/// The key of ancestor `index` (0 = top-level Session) in the Subagent trail.
pub(crate) fn trail_crumb_key(index: usize) -> String {
    format!("band-trail-{index}")
}

/// The band above the main view and the Aside: the open Session's header, then the Command Palette button and the
/// Aside's toggle, clear of the window's own controls at its trailing end. Rune's split view lays it out across the
/// top of the two.
pub(crate) fn view(window: &Window, kit: &Kit, controls: Controls, layer: &mut Vec<El>) -> Toolbar {
    let open = window.panes.aside.is_open();
    let label = if open { HIDE_ASIDE } else { SHOW_ASIDE };
    let mut toggle = IconButton::new(&shell::INSPECTOR)
        .variant(IconButtonVariant::GhostMuted)
        .expanded(open)
        .label(label)
        .on_press(Window::toggle_aside)
        .build(kit)
        .key("aside-toggle")
        // A press leaves the keys where they were, in the composer as they rest.
        .preserve_focus_on_press(true);
    if let Some(chord) =
        crate::chords::command_label(window.platform, SemanticCommandId::AsideToggle)
    {
        toggle = toggle
            .help(crate::chords::tooltip_with_chord(label, &chord))
            .shortcut_hint(chord);
    } else {
        toggle = toggle.help(label);
    }
    let fit = Fit::of(window, kit);
    let mut toolbar = Toolbar::new().leading(
        header(window, fit, kit)
            .on_layout(|window: &mut Window, [x, ..]| window.pr.span.from = Some(x)),
    );
    if !window.metrics.is_open()
        && !window.issues_open()
        && let Some(pill) = crate::aside::context::band_fallback_pill(window, kit)
    {
        toolbar = toolbar.trailing(row().key("band-context").child(pill).on_layout(
            |window: &mut Window, [_, _, width, _]| {
                window.pr.span.between = width + TRAILING_GAP;
            },
        ));
    }
    // What the open Session links, and what its branch wants done: here whether the Aside shows or not.
    if let Some(work) = crate::pr::band::cluster(window, fit, kit, layer) {
        toolbar = toolbar.trailing(work);
    }
    // The software update's quiet pill stands directly beside the Command Palette's button.
    if let Some(pill) = crate::update::band::pill(window, kit) {
        toolbar = toolbar.trailing(pill);
    }
    toolbar
        .trailing(crate::palette::band_button(window, kit))
        .trailing(toggle)
        // The caption buttons Rune draws over the band's trailing end on Windows, kept clear of.
        .trailing(el().key("band-clear").w(controls.trailing).a11y_hidden())
}

/// Element key of the way back to the Sessions while the Sidebar that holds it is shut.
pub(crate) const BAND_SESSIONS_KEY: &str = "band-issues-back";

/// The open Session's header, saying what `fit` has room for, or what the band says on the Landing.
fn header(window: &Window, fit: Fit, kit: &Kit) -> El {
    let line = row()
        .key("band-header")
        .gap(HEADER_GAP)
        .center_y()
        .min_w(0.0)
        .shrink();
    if window.metrics.is_open() {
        return line.child(title("Metrics".to_owned(), fit, kit)).child(
            text(format!("· {}", crate::metrics::outlook_label(window)))
                .key("band-outlook")
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .truncate()
                .min_w(0.0),
        );
    }
    if window.issues_open() {
        let line = if window.panes.sidebar.is_open() {
            line
        } else {
            line.child(crate::issues::parts::act(
                crate::issues::inbox::SESSIONS,
                rune_kit::ButtonVariant::Ghost,
                BAND_SESSIONS_KEY,
                crate::issues::IssuesAct::Close,
                kit,
            ))
        };
        return line.child(title(
            shaman_client_model::issues::ISSUES.to_owned(),
            fit,
            kit,
        ));
    }
    let open = window.model.open();
    if open.route().is_none() {
        // The Provisional Session is named by the Title its Prompt gives and the place it claims, a new Worktree until
        // the one it begins in exists, and nothing it cannot read yet: the Checkout State comes as the Server answers.
        if let Some(claimed) = crate::landing::claimed(window) {
            let mut header = window.model.header_of(window.model.outlook(), &claimed);
            header.checkout = None;
            let line = session(window, line, &header, fit, kit, false);
            let making = window
                .model
                .working_indicator()
                .is_some_and(|indicator| indicator.state == WorkingState::CreatingWorktree);
            if !making {
                return line;
            }
            return line.child(
                row()
                    .key("band-checkout")
                    .gap(4.0)
                    .center_y()
                    .min_w(0.0)
                    .child(icons::glyph(shaman_icons::WORKTREE, 13.0, kit.c.icon_muted))
                    .child(
                        text(crate::landing::NEW_WORKTREE)
                            .key("band-checkout-state")
                            .font(kit.ty.small)
                            .color(kit.c.text_muted)
                            .truncate()
                            .min_w(0.0),
                    ),
            );
        }
        let line = line.child(title(NEW_SESSION.to_owned(), fit, kit));
        // Toward a Remote, the Landing says which — and `unreachable` after it when it stopped answering.
        return match window.model.outlook().remote_name() {
            Some(remote) => {
                let mut line = line.child(
                    text(format!("{ON} {remote}"))
                        .key("band-outlook")
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .truncate()
                        .min_w(0.0),
                );
                if window.model.unreachable_remote().is_some() {
                    line = line.child(unreachable_badge(kit));
                } else {
                    line =
                        line.children(crate::restricted::tag(window, window.model.outlook(), kit));
                }
                line
            }
            None => line,
        };
    }
    // On its way, or failed to open, as the main view beneath says: the band names it at once by the Title its listing
    // gives it, and nothing it cannot read yet.
    match window.model.session_header() {
        Some(header) if open.opening_error().is_none() => {
            if window.model.is_subagent_session() {
                subagent_trail(window, line, &header, fit, kit)
            } else {
                session(window, line, &header, fit, kit, true)
            }
        }
        _ => {
            let mut line = if window.model.listed_title_pending() {
                line.child(initialising_title(kit))
            } else if let Some(listed) = window.model.listed_title() {
                line.child(title(listed, fit, kit))
            } else {
                line
            };
            if let Some(remote) = open
                .waiting_for_remote()
                .or_else(|| window.model.unreachable_remote().map(|r| r.name))
            {
                let remote_icon = crate::sessions::remote_icon(window, remote);
                line = line.child(
                    row()
                        .key("band-place")
                        .gap(6.0)
                        .center_y()
                        .ml(4.0)
                        .min_w(0.0)
                        .shrink()
                        .child(icons::glyph(remote_icon, 13.0, kit.c.icon_muted))
                        .child(
                            text(remote.to_owned())
                                .key("band-remote")
                                .font(kit.ty.small)
                                .color(kit.c.text_muted),
                        )
                        .child(unreachable_badge(kit)),
                );
            }
            line
        }
    }
}

/// The muted/warning `unreachable` reading drawn in the band after an Unreachable Remote's name.
fn unreachable_badge(kit: &Kit) -> El {
    text(UNREACHABLE)
        .key("band-unreachable")
        .font(kit.ty.small)
        .color(theme::role(
            kit,
            shaman_client_model::status::StatusRole::Warning,
        ))
}

/// The band while a Subagent's Session is open: the trail of Sessions above it,
/// each a way back, ending in the Subagent's own Title, then where the
/// Subagent works and the branch it stands on, as any Session's header names
/// them. A peer-owned Subagent opened apart from its parent's tree has no
/// trail this Client reaches: a crumb saying whose it is, which opens nothing,
/// stands in its place.
fn subagent_trail(
    window: &Window,
    line: El,
    header: &SessionHeader<'_>,
    fit: Fit,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let crumbs: Vec<TrailCrumb> = window.model.band_trail();
    let mut trail = row()
        .key(BAND_TRAIL_KEY)
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .shrink();
    if crumbs.is_empty()
        && let Some(peer) = window.model.subagent_from_peer()
    {
        trail = trail.child(
            text(format!("{FROM} {peer}"))
                .key(BAND_FROM_PEER_KEY)
                .font(kit.ty.body)
                .color(c.text_faint)
                .truncate()
                .min_w(0.0),
        );
        trail = trail.child(
            text(REMOTE_SEPARATOR)
                .font(kit.ty.small)
                .color(c.text_faint)
                .a11y_hidden(),
        );
    }
    for (index, crumb) in crumbs.into_iter().enumerate() {
        let target = crumb.reference;
        let label = format!("Back to {}", crumb.title);
        let btn = kit
            .interactive(
                row()
                    .px(4.0)
                    .py(2.0)
                    .radius(kit.radius.sm)
                    .center_y()
                    .child(
                        text(crumb.title)
                            .font(kit.ty.body)
                            .color(c.text_muted)
                            .truncate()
                            .min_w(0.0),
                    ),
            )
            .key(trail_crumb_key(index))
            .role("button")
            .label(label)
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.open_tree_entry(target.clone());
                window.focus_main_foot(tx);
            });
        trail = trail.child(btn).child(
            text(REMOTE_SEPARATOR)
                .font(kit.ty.small)
                .color(c.text_faint)
                .a11y_hidden(),
        );
    }
    let own_title = if !header.title.is_empty() {
        header.title.clone()
    } else {
        window
            .model
            .subagent_bar()
            .map(|bar| bar.name)
            .unwrap_or_else(|| "Subagent".to_owned())
    };
    trail = trail.child(title(own_title, fit, kit));
    line.child(trail)
        .children(place(window, header, fit, kit))
        .children(checkout(header, kit))
}

/// What the band names the main view by: a Session's Title, or "New session" on the Landing, cut to the room it has.
fn title(said: String, fit: Fit, kit: &Kit) -> El {
    let least = title_least(&said, fit, kit);
    text(said)
        .key("band-title")
        .font(kit.ty.body_medium)
        .color(kit.c.text_base)
        .truncate()
        .min_w(least)
        .shrink_by(TITLE_GIVES)
}

/// How much sooner the Title gives way than what stands beside it.
const TITLE_GIVES: f32 = 50.0;

/// The least of the Title `said` that `fit` keeps.
fn title_least(said: &str, fit: Fit, kit: &Kit) -> f32 {
    width(said, kit.ty.body_medium).min(fit.title)
}

/// How the header is laid out: what parts what it says, what pads what may be pressed in it, and each glyph's size.
const HEADER_GAP: f32 = 8.0;
const ICON: f32 = 15.0;
const ICON_PAD: f32 = 3.0;
const TITLE_PAD: f32 = 4.0;
const PLACE_INDENT: f32 = 4.0;
const PLACE_GAP: f32 = 6.0;
const CHECKOUT_GAP: f32 = 4.0;
const GLYPH: f32 = 13.0;

/// The least the header of an open Session is told by in, saying what `fit` has room for: its Title and its branch cut
/// as far as either ever is.
pub(crate) fn least_width(window: &Window, header: &SessionHeader<'_>, fit: Fit, kit: &Kit) -> f32 {
    let small = kit.ty.small;
    let mut held = Vec::new();
    if let Some(icon) = header.icon.filter(|_| fit.icon) {
        held.push(icons::width(icon, ICON) + 2.0 * ICON_PAD);
    }
    if !header.title.is_empty() {
        held.push(title_least(&header.title, fit, kit) + 2.0 * TITLE_PAD);
    }
    let mut place = Vec::new();
    if let Some(remote) = &header.remote {
        place.push(icons::width(
            crate::sessions::remote_icon(window, remote),
            GLYPH,
        ));
        place.push(width(remote, small));
        if window.model.unreachable_remote().is_some() {
            place.push(width(UNREACHABLE, small));
        }
        if fit.workspace {
            place.push(width(REMOTE_SEPARATOR, small));
        }
    }
    if fit.workspace {
        place.push(icons::width(header.workspace_icon, GLYPH));
        place.push(width(&header.workspace_name, small));
    }
    if !place.is_empty() {
        held.push(PLACE_INDENT + parted(&place, PLACE_GAP));
    }
    if let Some(reading) = header.checkout {
        let branch = CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing).text();
        let glyph = reading
            .glyph()
            .map_or(0.0, |glyph| icons::width(glyph, GLYPH) + CHECKOUT_GAP);
        held.push(glyph + least_branch(&branch, small));
    }
    parted(&held, HEADER_GAP)
}

/// How wide `held` stands in a row, each `gap` from the next.
fn parted(held: &[f32], gap: f32) -> f32 {
    held.iter().sum::<f32>() + gap * held.len().saturating_sub(1) as f32
}

/// What the band shows in place of a Session's Title while the Session is still being created or its initial Title is
/// being derived: a muted rotating loader beside `"Initialising…"`.
fn initialising_title(kit: &Kit) -> El {
    row()
        .key("band-title")
        .gap(7.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .label(INITIALISING_TITLE)
        .child(
            Loader::new()
                .size(13.0)
                .color(kit.c.icon_muted)
                .build(kit)
                .key("band-title-loader"),
        )
        .child(
            text(INITIALISING_TITLE)
                .font(kit.ty.body)
                .color(kit.c.text_muted)
                .truncate()
                .min_w(0.0),
        )
}

/// The header the model reads of the open Session, laid out along the band.
/// When `interactive` is true (a real open Session, not a Provisional Session) and its Origin is reachable, pressing
/// the Icon opens the Icon Picker and pressing the Title opens the Rename dialog (spec E1 / E17).
fn session(
    window: &Window,
    mut line: El,
    header: &SessionHeader<'_>,
    fit: Fit,
    kit: &Kit,
    interactive: bool,
) -> El {
    let c = &kit.c;
    let open_session = interactive
        .then(|| window.model.open().reference().cloned())
        .flatten();
    let unreachable = window.model.unreachable_remote().is_some();
    let changes = !unreachable && window.model.access_in_view().operates();
    if header.title_pending {
        line = line.child(initialising_title(kit));
    } else if !header.title.is_empty() {
        if let Some(icon) = header.icon.filter(|_| fit.icon) {
            if let Some(session_ref) = open_session.clone().filter(|_| changes) {
                line = line.child(
                    kit.interactive(
                        row()
                            .px(ICON_PAD)
                            .py(2.0)
                            .radius(kit.radius.sm)
                            .center_y()
                            .child(icons::glyph(icon, ICON, c.icon_base)),
                    )
                    .key("band-icon")
                    .role("button")
                    .label("Choose icon")
                    .help("Choose icon")
                    .preserve_focus_on_press(true)
                    .on_press(move |window: &mut Window| {
                        window.open_session_icon_picker(session_ref.clone());
                    }),
                );
            } else {
                line = line.child(
                    icons::glyph(
                        icon,
                        ICON,
                        if unreachable {
                            c.icon_muted
                        } else {
                            c.icon_base
                        },
                    )
                    .key("band-icon"),
                );
            }
        }
        if let Some(session_ref) = open_session.filter(|_| changes) {
            let label = format!("Rename {}", header.title);
            line = line.child(
                kit.interactive(
                    row()
                        .px(TITLE_PAD)
                        .py(2.0)
                        .radius(kit.radius.sm)
                        .center_y()
                        .min_w(title_least(&header.title, fit, kit) + 2.0 * TITLE_PAD)
                        .shrink_by(TITLE_GIVES)
                        .child(
                            text(header.title.clone())
                                .font(kit.ty.body_medium)
                                .color(c.text_base)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .key("band-title")
                .role("button")
                .label(label)
                .help("Rename session")
                .preserve_focus_on_press(true)
                .on_press(move |window: &mut Window| {
                    window.open_rename_dialog(session_ref.clone(), None);
                }),
            );
        } else {
            line = line.child(title(header.title.clone(), fit, kit));
        }
    }
    line.children(place(window, header, fit, kit))
        .children(checkout(header, kit))
}

/// Where the open Session works, as its header names it: its Workspace beside its Icon, preceded by its Remote beside
/// the Icon the user chose for it, and `unreachable` after the Remote while it does not answer.
/// Short of room for its Workspace, its Remote alone is said.
fn place(window: &Window, header: &SessionHeader<'_>, fit: Fit, kit: &Kit) -> Option<El> {
    if !fit.workspace && header.remote.is_none() {
        return None;
    }
    let c = &kit.c;
    let mut place = row()
        .key("band-place")
        .gap(PLACE_GAP)
        .center_y()
        .ml(PLACE_INDENT)
        .min_w(0.0)
        .shrink();
    if let Some(remote) = &header.remote {
        let remote_icon = crate::sessions::remote_icon(window, remote);
        place = place
            .child(icons::glyph(remote_icon, GLYPH, c.icon_muted))
            .child(
                text(remote.clone())
                    .key("band-remote")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            );
        if window.model.unreachable_remote().is_some() {
            place = place.child(unreachable_badge(kit));
        } else {
            place = place.children(crate::restricted::tag(
                window,
                window.model.open_origin(),
                kit,
            ));
        }
        if fit.workspace {
            place = place.child(
                text(REMOTE_SEPARATOR)
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .a11y_hidden(),
            );
        }
    }
    if !fit.workspace {
        return Some(place);
    }
    Some(
        place
            .child(icons::glyph(header.workspace_icon, GLYPH, c.icon_muted))
            .child(
                text(header.workspace_name.clone())
                    .key("band-workspace")
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .truncate()
                    .min_w(0.0),
            ),
    )
}

/// The branch the open Session's Worktree stands on, led by its glyph, where the model's reading names one.
fn checkout(header: &SessionHeader<'_>, kit: &Kit) -> Option<El> {
    let reading = header.checkout?;
    let label = CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing);
    let mut line = row()
        .key("band-checkout")
        .gap(CHECKOUT_GAP)
        .center_y()
        .min_w(0.0)
        .shrink();
    if let Some(glyph) = reading.glyph() {
        line = line.child(icons::glyph(glyph, GLYPH, kit.c.icon_muted));
    }
    Some(
        line.child(
            text(label.text())
                .key("band-checkout-state")
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .truncate()
                .min_w(0.0),
        ),
    )
}

#[cfg(test)]
mod tests {
    use rune::Runtime;

    use super::*;
    use crate::scenes::{ICON, TITLES};
    use crate::testing::{Opening, element, find, pose, text_of};

    fn posed(scene: &str) -> Runtime<Window> {
        let mut rt = Opening::new().open().rt;
        pose(&mut rt, scene);
        rt
    }

    fn left(rt: &Runtime<Window>, key: &str) -> f32 {
        element(rt, key).rect[0]
    }

    #[test]
    fn the_band_holds_the_open_sessions_icon_title_workspace_and_checkout_state_in_order() {
        let rt = posed(crate::platform::Platform::current().name());
        let icon = shaman_icons::glyph(ICON).unwrap();
        assert_eq!(text_of(&rt, "band-icon"), icon.to_string());
        assert_eq!(text_of(&rt, "band-title"), TITLES[0]);
        assert_eq!(text_of(&rt, "band-workspace"), "work");
        assert_eq!(text_of(&rt, "band-checkout-state"), "desktop-app-window");
        assert!(
            find(&rt, "band-remote").is_none(),
            "this machine's Session names no Remote"
        );
        let order = [
            "band-icon",
            "band-title",
            "band-workspace",
            "band-checkout",
            crate::palette::PALETTE_BUTTON_KEY,
            "aside-toggle",
        ];
        for pair in order.windows(2) {
            assert!(
                left(&rt, pair[0]) < left(&rt, pair[1]),
                "{} before {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn a_remotes_session_names_its_remote_before_its_workspace() {
        let rt = posed("band-remote");
        assert_eq!(text_of(&rt, "band-remote"), "studio");
        assert!(left(&rt, "band-remote") < left(&rt, "band-workspace"));
        assert_eq!(
            text_of(&rt, "band-checkout-state"),
            "remote-work (worktree)",
            "a linked Worktree says so, as its Server read it"
        );
    }

    #[test]
    fn the_checkout_state_follows_what_its_server_reads() {
        let mut rt = posed(crate::platform::Platform::current().name());
        rt.update(|window, _| {
            let open = window.model.open().snapshot().unwrap().session.clone();
            let association = open.checkout.clone().unwrap();
            crate::fixtures::reads_branch(
                window,
                &shaman_protocol::Outlook::Local,
                &association,
                "moved",
            );
        });
        rt.frame(0.0);
        assert_eq!(text_of(&rt, "band-checkout-state"), "moved");
    }

    #[test]
    fn on_the_landing_the_band_says_new_session() {
        let rt = posed("landing");
        assert_eq!(text_of(&rt, "band-title"), NEW_SESSION);
        for key in ["band-icon", "band-workspace", "band-checkout"] {
            assert!(find(&rt, key).is_none(), "{key} on the Landing");
        }
        assert!(find(&rt, "aside-toggle").is_some());
    }

    #[test]
    fn the_aside_holds_its_two_sections_on_the_landing_and_in_a_session() {
        for scene in ["landing", crate::platform::Platform::current().name()] {
            let rt = posed(scene);
            let mut above = None;
            for (key, name) in crate::aside::SECTIONS {
                let section = element(&rt, key);
                assert_eq!(section.label.as_deref(), Some(name), "{scene}");
                assert_eq!(text_of(&rt, &format!("{key}-header")), name, "{scene}");
                if let Some(above) = above {
                    assert!(section.rect[1] > above, "{key} under the one before it");
                }
                above = Some(section.rect[1]);
            }
        }
    }

    #[test]
    fn a_session_deriving_its_title_shows_initialising_across_band_sidebar_and_aside_until_settled()
    {
        let mut rt = Opening::new().open().rt;
        let _replies = crate::testing::running(&mut rt);
        let session = crate::fixtures::session();
        let session_id = session.id;
        let row_key = format!("session-{session_id}");
        let raw_prompt = "Investigate why queued prompts drop after wake";

        rt.update(|window, _| {
            window.server = crate::whole_window::ServerStanding::Attached;
            let now = window.sidebar.clock.now();
            let mut item = crate::fixtures::listed_at(&session, raw_prompt, now);
            crate::fixtures::summary_of(&mut item).title_pending = true;
            crate::fixtures::listing(window, vec![item]);

            let mut snap = crate::fixtures::snapshot(&session, raw_prompt);
            snap.title_pending = true;
            crate::fixtures::open(window, snap);
        });
        rt.frame(0.0);

        assert_eq!(text_of(&rt, "band-title"), INITIALISING_TITLE);
        assert!(find(&rt, "band-title-loader").is_some());
        assert_eq!(
            text_of(&rt, &format!("{row_key}-title")),
            INITIALISING_TITLE
        );
        assert!(find(&rt, &format!("{row_key}-loader")).is_some());
        assert_eq!(
            text_of(&rt, &format!("{}-title", crate::aside::OWN_ENTRY)),
            INITIALISING_TITLE
        );

        // When derivation fails, TitlePendingChanged clears the placeholder back to the prompt text.
        rt.update(|window, _| {
            let moment = std::time::Instant::now();
            let _ = window
                .model
                .apply(shaman_client_model::entrance::ClientEvent::Session {
                    event: shaman_client_model::events::SessionEvent::Updated(
                        shaman_protocol::SessionUpdate {
                            session_id,
                            revision: shaman_protocol::SessionRevision(
                                shaman_protocol::SessionRevision::INITIAL.0 + 1,
                            ),
                            changes: vec![shaman_protocol::SessionChange::TitlePendingChanged {
                                title_pending: false,
                            }],
                        },
                    ),
                    moment,
                });
        });
        crate::testing::land(
            &mut rt,
            crate::testing::server(
                shaman_client_model::events::ManagedEvent::SessionTitlePendingChanged(
                    shaman_protocol::SessionTitlePendingChanged {
                        session_id,
                        title_pending: false,
                    },
                ),
            ),
        );
        rt.frame(0.0);

        assert_eq!(text_of(&rt, "band-title"), raw_prompt);
        assert!(find(&rt, "band-title-loader").is_none());
        assert_eq!(text_of(&rt, &format!("{row_key}-title")), raw_prompt);
        assert!(find(&rt, &format!("{row_key}-loader")).is_none());
        assert_eq!(
            text_of(&rt, &format!("{}-title", crate::aside::OWN_ENTRY)),
            raw_prompt
        );
    }
}
