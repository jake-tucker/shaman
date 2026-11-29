//! The strip at the Sidebar's foot, which names the Channel the window serves where that is not the release one, as
//! the window's title does ("Shaman · debug"). The gear that opens the settings view joins it at its left with that
//! view.

use rune::{El, row, text};
use rune_kit::Kit;
use shaman_managed_client::channel::Channel;

use crate::window::Window;

/// What the window's title calls the app.
const APP: &str = "Shaman";

/// The window's title: the app's name, and after it the Channel the window serves where that is not the release one,
/// the ordinary case, which is never named.
pub(crate) fn window_title(channel: &Channel) -> String {
    if channel.is_release() {
        APP.to_owned()
    } else {
        format!("{APP} · {}", channel.as_str())
    }
}

/// The foot: a strip across the Sidebar's bottom, holding the Channel's tag where there is one to name.
pub(super) fn view(window: &Window, kit: &Kit) -> El {
    let strip = row()
        .key("sidebar-foot")
        .w_full()
        .h(32.0)
        .px(12.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_base);
    if window.channel.is_release() {
        return strip;
    }
    strip.child(row().grow(1.0)).child(
        row()
            .key("channel-tag")
            .px(6.0)
            .py(1.0)
            .radius(kit.radius.sm)
            .border(1.0, kit.c.border_base)
            .label(format!("Channel {}", window.channel.as_str()))
            .child(
                text(window.channel.as_str().to_owned())
                    .key("channel-tag-name")
                    .font(kit.ty.small)
                    .color(kit.c.text_muted),
            ),
    )
}
