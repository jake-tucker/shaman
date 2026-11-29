//! The list of this machine's Sessions, as the Sidebar's listing the model holds them: a row each, keyed by its
//! Session, which opens that Session. It is plain: how the Sidebar is drawn, its shelves, its densities and its scope,
//! comes with the window's layout and the Sidebar's own issue, which take this listing as it stands.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{El, GrowthSpec, ScrollSpec, col, el, row, text};
use rune_kit::Kit;
use shaman_client_model::listing::ListedSession;
use shaman_protocol::{SessionListItem, SessionReference};

use crate::window::Window;

/// The list's width, in points: the Sidebar's.
pub(crate) const WIDTH: f32 = 288.0;

/// A row's height before it is measured, in points.
const ROW_ESTIMATE: f32 = 36.0;

/// What the list says when the listing holds no Session.
pub(crate) const NO_SESSIONS: &str = "No sessions yet";

/// The key of the row that opens `session`.
pub(crate) fn row_key(session: &ListedSession) -> String {
    key_of(session.reference())
}

/// The key of the row that opens the Session `session` names: the one spelling of it.
pub(crate) fn key_of(session: &SessionReference) -> String {
    format!("session-{}", session.session_id)
}

/// What a row says of its Session: its Title, or, where it has none yet, the Session's id, as it is known before its
/// first Prompt titles it.
pub(crate) fn title(session: &ListedSession) -> String {
    let title = match &**session {
        SessionListItem::Readable(summary) => summary.title.trim(),
        SessionListItem::Unreadable(summary) => summary.title.trim(),
    };
    if title.is_empty() {
        session.reference().session_id.to_string()
    } else {
        title.to_owned()
    }
}

/// The list: this machine's Sessions as the listing holds them, each row its own, built only where it is in view.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    let listing = window.model.sidebar().listing();
    let count = listing.sessions().len();
    let mut list = col()
        .key("sessions")
        .w(WIDTH)
        .h_full()
        .fill(kit.c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], kit.c.border_base);
    if let Some(error) = listing.error() {
        list = list.child(
            text(error.to_owned())
                .key("sessions-error")
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap()
                .padding(12.0),
        );
    } else if count == 0 && !listing.is_loading() {
        list = list.child(
            text(NO_SESSIONS)
                .key("sessions-empty")
                .font(kit.ty.small)
                .color(kit.c.text_faint)
                .padding(12.0),
        );
    }
    let kit = Rc::new(kit.clone());
    let rows = col()
        .key("session-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            ROW_ESTIMATE,
            |window: &Window, at| {
                let sessions = window.model.sidebar().listing().sessions();
                Cow::Owned(sessions.get(at).map(row_key).unwrap_or_default())
            },
            move |window: &Window, at| {
                let sessions = window.model.sidebar().listing().sessions();
                sessions
                    .get(at)
                    .map_or_else(el, |session| session_row(window, session, &kit))
            },
        );
    list.child(
        col()
            .key("session-list")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(rows),
    )
}

/// One Session's row, which opens it; the Session the main view has open stands out.
fn session_row(window: &Window, session: &ListedSession, kit: &Kit) -> El {
    let reference = session.reference().clone();
    let open = window.model.open().route() == Some(&reference);
    let title = title(session);
    let mut row = row()
        .key(row_key(session))
        .w_full()
        .px(10.0)
        .py(8.0)
        .radius(6.0)
        .role("button")
        .label(title.clone())
        .on_press(move |window: &mut Window| window.open_session(reference.clone()))
        .child(
            text(title)
                .font(kit.ty.body)
                .color(if open {
                    kit.c.text_base
                } else {
                    kit.c.text_muted
                })
                .truncate()
                .min_w(0.0),
        );
    if open {
        row = row.fill(kit.c.layer_03);
    }
    row
}
