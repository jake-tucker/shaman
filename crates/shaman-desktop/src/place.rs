//! Where a Subagent works, as the window draws it: the shared model's place
//! (`shaman_client_model::subagent_place`), its Remote beside the Icon the
//! user chose for it and its Workspace beside that Workspace's Icon, subdued.
//! The Subagents Section and the Subagent Picker draw a place alike; a
//! delegation's Transcript row names its place inline, as text alone.

use rune::{El, row, text};
use rune_kit::Kit;
use shaman_client_model::subagent_place::{self, Separator};
use shaman_client_model::subagent_tree::EntryLocation;
use shaman_protocol::Outlook;

use crate::icons;
use crate::window::Window;

/// What stands between a Remote's name and its Workspace's in a drawn place.
const MIDDOT: &str = "·";

/// `location`, a Session's place on the Server `lives_on` names, where this Client reaches it, drawn under `key`: its
/// Remote, where it names one, keyed `{key}-remote`, then its Workspace, keyed `{key}-workspace`, each beside its
/// Icon. Answers the drawn place and what a screen reader is told of it, or nothing where it names nothing.
pub(crate) fn drawn(
    window: &Window,
    key: String,
    location: &EntryLocation,
    lives_on: Option<&Outlook>,
    kit: &Kit,
) -> Option<(El, String)> {
    let c = &kit.c;
    let place = subagent_place::place(
        window.model.checkouts_and_paths(),
        location.remote.clone(),
        lives_on,
        &location.workspace_path,
    );
    if place.is_empty() {
        return None;
    }
    let mut line = row().key(key.clone()).min_w(0.0).gap(4.0).center_y();
    if let Some(remote) = &place.remote {
        // A Remote this Client holds a Pairing with is drawn beside the Icon the user chose for it, any other beside
        // the plain monitor.
        let glyph = match lives_on {
            Some(Outlook::Remote(ours)) => crate::sessions::remote_icon(window, ours),
            Some(Outlook::Local) | None => shaman_icons::MONITOR,
        };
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
                text(MIDDOT)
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
    Some((line, place.joined(Separator::Middot)))
}
