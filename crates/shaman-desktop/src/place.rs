//! Where a Subagent works, as the window draws it: the shared model's place
//! (`shaman_client_model::subagent_place`), its Remote beside the Icon the
//! user chose for it and its Workspace beside that Workspace's Icon, subdued.
//! The Subagents Section and the Subagent Picker draw a place alike; a
//! delegation's Transcript row names its place inline, as text alone.

use rune::{El, row, text};
use rune_kit::Kit;
use shaman_client_model::pairings::Reach;
use shaman_client_model::subagent_place::{Separator, entry_place};
use shaman_client_model::subagent_tree::EntryLocation;

use crate::icons;
use crate::window::Window;

/// A place as the window draws it, and what a screen reader is told of it.
pub(crate) struct DrawnPlace {
    pub(crate) line: El,
    pub(crate) spoken: String,
}

/// `location`, the place of a Session that lives where `reach` says, drawn under `key`: its Remote, where it names
/// one, keyed `{key}-remote`, then its Workspace, keyed `{key}-workspace`, each beside its Icon, named as the shared
/// model names a place. Nothing where it names nothing.
pub(crate) fn drawn(
    window: &Window,
    key: String,
    location: &EntryLocation,
    reach: &Reach,
    kit: &Kit,
) -> Option<DrawnPlace> {
    let c = &kit.c;
    let place = entry_place(window.model.checkouts_and_paths(), location, reach);
    if place.is_empty() {
        return None;
    }
    let mut line = row().key(key.clone()).min_w(0.0).gap(4.0).center_y();
    if let Some(remote) = &place.remote {
        // A Remote this Client holds a Pairing with is drawn beside the Icon the user chose for it, any other beside
        // the plain monitor.
        let glyph = reach.paired_remote().map_or(shaman_icons::MONITOR, |ours| {
            crate::sessions::remote_icon(window, ours)
        });
        line = line.child(icons::glyph(glyph, 11.0, c.icon_faint)).child(
            text(remote.clone())
                .key(format!("{key}-remote"))
                .font(kit.ty.small)
                .color(c.text_faint)
                .truncate()
                .min_w(0.0),
        );
        if !place.workspace.is_empty() {
            line = line.child(
                text(Separator::Middot.glyph())
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .a11y_hidden(),
            );
        }
    }
    if !place.workspace.is_empty() {
        let glyph = location
            .workspace_icon
            .as_deref()
            .and_then(shaman_icons::glyph)
            .unwrap_or(shaman_icons::FOLDER);
        line = line.child(icons::glyph(glyph, 11.0, c.icon_faint)).child(
            text(place.workspace.clone())
                .key(format!("{key}-workspace"))
                .font(kit.ty.small)
                .color(c.text_faint)
                .truncate()
                .min_w(0.0),
        );
    }
    Some(DrawnPlace {
        line,
        spoken: place.joined(Separator::Middot),
    })
}
