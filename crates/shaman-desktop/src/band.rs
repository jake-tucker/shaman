//! The band: the strip above the main view and the Aside, which holds the open Session's header, with the Aside's
//! toggle at its end. The header is the open Session's Icon and Title, then its Workspace, preceded by its Remote where
//! its Origin is one, and its Checkout State; on the Landing it says "New session". Every value and word is the model's
//! (`shaman-client-model`'s open Session and its `places`), which the TUI's Session header reads too.
//!
//! Above the Sidebar the band is Rune's (`SplitView`'s): it holds the Sidebar's toggle, after the traffic lights on a
//! Mac. Where the window's own controls stand over the band is the platform's (`src/platform.rs`): the traffic lights
//! before the Sidebar's toggle on a Mac, the caption buttons over the band's trailing end on Windows, which the band
//! keeps clear, and on Linux nothing, the system's frame standing above the band.

use rune::{El, el, row, text};
use rune_kit::shell::{self, Toolbar};
use rune_kit::{IconButton, IconButtonVariant, Kit};
use shaman_client_model::places::{
    CheckoutMark, CheckoutStateForm, CheckoutStateLabel, CheckoutStateReading,
};
use shaman_protocol::{SessionReference, SessionSnapshot};

use crate::icons;
use crate::platform::Controls;
use crate::window::Window;

/// What the band says on the Landing, where no Session is open.
pub(crate) const NEW_SESSION: &str = "New session";

/// What the Aside's toggle is called while the Aside is hidden, and while it shows.
pub(crate) const SHOW_ASIDE: &str = "Show aside";
pub(crate) const HIDE_ASIDE: &str = "Hide aside";

/// What stands between the Remote a Session works on and its Workspace.
const REMOTE_SEPARATOR: &str = "›";

/// The band above the main view and the Aside: the open Session's header, then the Aside's toggle, clear of the
/// window's own controls at its trailing end.
pub(crate) fn toolbar(window: &Window, kit: &Kit, controls: Controls) -> Toolbar {
    let open = window.panes.aside.is_open();
    let label = if open { HIDE_ASIDE } else { SHOW_ASIDE };
    let toggle = IconButton::new(&shell::INSPECTOR)
        .variant(IconButtonVariant::GhostMuted)
        .expanded(open)
        .label(label)
        .help(label)
        .on_press(|window: &mut Window| window.panes.toggle_aside())
        .build(kit)
        .key("aside-toggle");
    Toolbar::new()
        .leading(header(window, kit))
        .trailing(toggle)
        // The caption buttons Rune draws over the band's trailing end on Windows, kept clear of.
        .trailing(el().key("band-clear").w(controls.trailing).a11y_hidden())
}

/// The open Session's header, or what the band says on the Landing.
fn header(window: &Window, kit: &Kit) -> El {
    let line = row()
        .key("band-header")
        .gap(8.0)
        .center_y()
        .min_w(0.0)
        .shrink();
    let open = window.model.open();
    let Some(route) = open.route() else {
        return line.child(
            text(NEW_SESSION)
                .key("band-title")
                .font(kit.ty.body_medium)
                .color(kit.c.text_base),
        );
    };
    match (open.opening_error(), open.reference(), open.snapshot()) {
        (None, Some(reference), Some(snapshot)) => session(window, line, reference, snapshot, kit),
        // On its way, or failed to open, as the main view beneath says: the band names nothing it cannot read now.
        _ => line.label(route.session_id.to_string()),
    }
}

/// The header of `snapshot`, the Session `reference` names.
fn session(
    window: &Window,
    mut line: El,
    reference: &SessionReference,
    snapshot: &SessionSnapshot,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let title = snapshot
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // The Icon draws only beside a Title it can stand beside, as in the TUI's header.
    if !title.is_empty() {
        if let Some(icon) = snapshot.icon.as_deref().and_then(shaman_icons::glyph) {
            line = line.child(icons::glyph(icon, 15.0, c.icon_base).key("band-icon"));
        }
        line = line.child(
            text(title)
                .key("band-title")
                .font(kit.ty.body_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        );
    }
    let mut place = row()
        .key("band-place")
        .gap(6.0)
        .center_y()
        .ml(4.0)
        .min_w(0.0)
        .shrink();
    if let Some(remote) = reference.origin.remote_name() {
        place = place
            .child(icons::glyph(shaman_icons::MONITOR, 13.0, c.icon_muted))
            .child(
                text(remote.to_owned())
                    .key("band-remote")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            )
            .child(
                text(REMOTE_SEPARATOR)
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .a11y_hidden(),
            );
    }
    let workspace = &snapshot.session.workspace;
    let workspace_icon = workspace
        .icon
        .as_deref()
        .and_then(shaman_icons::glyph)
        .unwrap_or(shaman_icons::FOLDER);
    let name = window
        .model
        .places()
        .workspace_name(&reference.origin, &workspace.path);
    place = place
        .child(icons::glyph(workspace_icon, 13.0, c.icon_muted))
        .child(
            text(name)
                .key("band-workspace")
                .font(kit.ty.small)
                .color(c.text_muted)
                .truncate()
                .min_w(0.0),
        );
    line.child(place)
        .children(checkout(window, reference, snapshot, kit))
}

/// The Checkout State of the Worktree the open Session works in, as its Server last read it: the branch HEAD stands
/// on, led by its glyph. A detached commit or an unreadable Worktree is not orientation, and the header names neither,
/// as the TUI's does not.
fn checkout(
    window: &Window,
    reference: &SessionReference,
    snapshot: &SessionSnapshot,
    kit: &Kit,
) -> Option<El> {
    let association = snapshot.session.checkout.as_ref()?;
    let summary = window
        .model
        .places()
        .checkout_state(&reference.origin, &association.id)?;
    let reading = CheckoutStateReading::of(summary).filter(|reading| reading.on_a_branch())?;
    let label = CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing);
    let mut line = row().key("band-checkout").gap(4.0).center_y().min_w(0.0);
    if let Some(mark) = reading.mark() {
        line = line.child(icons::glyph(mark_glyph(mark), 13.0, kit.c.icon_muted));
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

/// The Icon Catalog's glyph for what HEAD stands on.
const fn mark_glyph(mark: CheckoutMark) -> char {
    match mark {
        CheckoutMark::Branch => shaman_icons::GIT_BRANCH,
        CheckoutMark::Worktree => shaman_icons::WORKTREE,
        CheckoutMark::Commit => shaman_icons::GIT_COMMIT,
    }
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
}
