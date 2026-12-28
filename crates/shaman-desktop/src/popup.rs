//! Pop-up menus drawn in the window, where the platform shows none of its own.
//!
//! A menu asked for with `Tx::popup_menu` is the system's on macOS and Windows. Linux has none, so Rune hands the
//! request over (`App::on_popup_menu`) and the window draws it with the kit's menu, the one a Sidebar row opens. That
//! covers every such menu alike: a visual's and a diagram's, the Transcript's, the Aside's, and the ones Rune itself
//! opens over a text field or selected text. Whoever asks for a menu need not know which kind the reader sees.
//!
//! Rune offers no such hook for a second window that shares this one's state, so a network map in a window of its own
//! has no pop-up menus on Linux.

use rune::{El, PopupMenuRequest, Tx};
use rune_kit::{Kit, Menu};

use crate::window::Window;

/// What the menu is keyed by, and its items after it: `popup-menu-item-<id>`.
pub(crate) const POPUP_MENU_KEY: &str = "popup-menu";

/// A menu Rune handed over to be drawn, and what held the keys as it opened.
pub(crate) struct Popup {
    request: PopupMenuRequest,
    focused: Option<String>,
}

/// Takes a menu to draw from Rune.
pub(crate) fn opened(window: &mut Window, request: PopupMenuRequest, tx: &mut Tx) {
    window.popup = Some(Popup {
        request,
        focused: tx.focused().map(str::to_owned),
    });
}

impl Window {
    /// Whether a pop-up menu drawn in the window stands open. One the system draws never counts: it takes the keys and
    /// the pointer itself. Rune may have shut the menu already, as when the window lost the keys.
    pub(crate) fn popup_open(&self) -> bool {
        self.popup
            .as_ref()
            .is_some_and(|popup| popup.request.is_open())
    }
}

/// Draws the menu open, if any, over all else in `layer`: it may have been opened from a dialog or a viewer.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let Some(popup) = &window.popup else {
        return;
    };
    let mut menu = Menu::from_popup_menu(
        POPUP_MENU_KEY,
        &popup.request,
        |window: &mut Window, picked, tx: &mut Tx| {
            window.popup = None;
            tx.resolve_popup_menu(picked);
        },
    );
    // The kit would give the keys to the button a menu hangs from. The system's menus leave them where they were.
    if let Some(focused) = &popup.focused {
        menu = menu.focus_return(focused.clone());
    }
    let _ = menu.build(kit, layer);
}
