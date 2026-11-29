//! The Aside: the pane on the window's far side, beneath the band, which stands on the Landing too. It holds the
//! Subagents Section and, under it, the Changes Section, each headed by its name. What each lists is its own issue's:
//! the Subagent tree's entries, and the files the open Session changed. Until then each stands empty under its header.

use rune::{El, col, text};
use rune_kit::Kit;

/// Each Section the Aside holds, in the order it holds them: its key and its name.
pub(crate) const SECTIONS: [(&str, &str); 2] = [
    ("aside-subagents", "Subagents"),
    ("aside-changes", "Changes"),
];

/// The Aside's contents: its Sections, one under another.
pub(crate) fn view(kit: &Kit) -> El {
    SECTIONS.into_iter().fold(
        col()
            .key("aside")
            .w_full()
            .h_full()
            .px(12.0)
            .pt(4.0)
            .gap(16.0),
        |aside, (key, name)| aside.child(section(key, name, kit)),
    )
}

/// One Section, keyed `key`, headed `name`.
fn section(key: &str, name: &'static str, kit: &Kit) -> El {
    col().key(key).w_full().role("group").label(name).child(
        text(name)
            .key(format!("{key}-header"))
            .font(kit.ty.small_medium)
            .color(kit.c.text_muted)
            .role("heading"),
    )
}
