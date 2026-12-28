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
    /// The live page that held the keys, in which case `focused` is a control beside it. Rune shuts the menu when
    /// another window takes the keys, and gives them to `focused` there and then: a page would take them back from
    /// that window.
    page: Option<String>,
}

/// Takes a menu to draw from Rune.
pub(crate) fn opened(window: &mut Window, request: PopupMenuRequest, tx: &mut Tx) {
    let focused = tx.focused().map(str::to_owned);
    let beside = focused
        .as_deref()
        .and_then(|key| window.visuals.control_beside_page(key));
    let (focused, page) = match beside {
        Some(control) => (Some(control), focused),
        None => (focused, None),
    };
    window.popup = Some(Popup {
        request,
        focused,
        page,
    });
}

/// Gives a live page its keys back as the window has them again, where they went while a menu stood open.
pub(crate) fn window_regained_keys(window: &mut Window, tx: &mut Tx) {
    if let Some(popup) = window.popup.take_if(|popup| !popup.request.is_open())
        && let Some(page) = popup.page
        && tx.focused() == popup.focused.as_deref()
    {
        tx.focus(page, false);
    }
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
            // What is picked may yet send the keys elsewhere.
            if let Some(page) = window.popup.take().and_then(|popup| popup.page) {
                tx.focus(page, false);
            }
            tx.resolve_popup_menu(picked);
        },
    );
    // The kit would give the keys to the button a menu hangs from. The system's menus leave them where they were.
    if let Some(focused) = &popup.focused {
        menu = menu.focus_return(focused.clone());
    }
    let _ = menu.build(kit, layer);
}
