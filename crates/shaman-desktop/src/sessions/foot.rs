//! The strip at the Sidebar's foot: the settings gear button at its left, and the Channel tag at its right where the
//! Channel is not the release one, as the window's title does ("Shaman · debug").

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

/// The foot: a strip across the Sidebar's bottom, holding the settings gear at its left and the Channel's tag at its
/// right where there is one to name.
pub(super) fn view(window: &Window, kit: &Kit) -> El {
    let mut strip = row()
        .key("sidebar-foot")
        .w_full()
        .h(32.0)
        .px(8.0)
        .gap(2.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_base)
        .child(crate::settings::gear_button(window, kit))
        .child(crate::metrics::sidebar_button(window, kit));
    #[cfg(any(debug_assertions, test))]
    if let Some(issues_btn) = crate::prototype_issues::sidebar_button(window, kit) {
        strip = strip.child(issues_btn);
    }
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
