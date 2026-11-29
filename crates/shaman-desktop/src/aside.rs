//! The Aside: the pane on the window's far side, beneath the band, which stands on the Landing too. It holds the
//! Subagents Section and, under it, the Changes Section, each headed by its name and how many it counts.
//!
//! On the Landing both stand empty, each saying "None yet". From the first Prompt the Subagents Section holds the
//! Session's own entry, the Provisional Session's until the Server answers and then the Session's, under one key, so
//! the one replaces the other in place and nothing beside the main view moves as a Prompt is sent or answered. The
//! Subagent tree beneath that entry and the files the Session changed are their own issues', and until each comes its
//! Section counts none.

use rune::{El, col, row, text};
use rune_kit::Kit;

use crate::window::Window;

/// Each Section the Aside holds, in the order it holds them: its key and its name.
pub(crate) const SECTIONS: [(&str, &str); 2] = [
    ("aside-subagents", "Subagents"),
    ("aside-changes", "Changes"),
];

/// What a Section with nothing in it says.
pub(crate) const NONE_YET: &str = "None yet";

/// The key of the Session's own entry in the Subagents Section, the Provisional Session's or the Session's.
pub(crate) const OWN_ENTRY: &str = "aside-own-session";

/// The Aside's contents: its Sections, one under another.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    let own = own_entry(window);
    let [(subagents, subagents_name), (changes, changes_name)] = SECTIONS;
    col()
        .key("aside")
        .w_full()
        .h_full()
        .px(12.0)
        .pt(4.0)
        .gap(16.0)
        .child(section(
            subagents,
            subagents_name,
            own.map(|title| entry(title, kit)),
            kit,
        ))
        .child(section(changes, changes_name, None, kit))
}

/// What the Session's own entry names it by: the Title its Prompt gives a Provisional Session, or the Session's, from
/// its header once it has arrived and from its listing while it is on its way. None on the Landing.
fn own_entry(window: &Window) -> Option<String> {
    let model = &window.model;
    if let Some(claim) = model.provisional() {
        return Some(one_spaced(&claim.prompt().text));
    }
    model.open().route()?;
    Some(
        model
            .session_header()
            .map(|header| header.title)
            .or_else(|| model.listed_title())
            .unwrap_or_default(),
    )
}

fn one_spaced(said: &str) -> String {
    said.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One Section, keyed `key`, headed `name` and the count of what it lists, which counts none yet: `own`, the
/// Session's own entry where it holds one, or "None yet".
fn section(key: &str, name: &'static str, own: Option<El>, kit: &Kit) -> El {
    let count = 0;
    let header = row()
        .key(format!("{key}-head"))
        .w_full()
        .gap(6.0)
        .center_y()
        .role("heading")
        .label(format!("{name} {count}"))
        .child(
            text(name)
                .key(format!("{key}-header"))
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted),
        )
        .child(
            text(count.to_string())
                .key(format!("{key}-count"))
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    let body = own.unwrap_or_else(|| {
        text(NONE_YET)
            .key(format!("{key}-none"))
            .font(kit.ty.small)
            .color(kit.c.text_faint)
    });
    col()
        .key(key)
        .w_full()
        .gap(6.0)
        .role("group")
        .label(name)
        .child(header)
        .child(body)
}

/// The Session's own entry, titled `title`.
fn entry(title: String, kit: &Kit) -> El {
    row().key(OWN_ENTRY).w_full().min_w(0.0).py(2.0).child(
        text(title)
            .key(format!("{OWN_ENTRY}-title"))
            .font(kit.ty.small)
            .color(kit.c.text_base)
            .truncate()
            .min_w(0.0),
    )
}
