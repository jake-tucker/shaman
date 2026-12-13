//! Shaman's terminal client. The application and its event loop use the shared
//! client model and runtime, so the terminal can be built and tested without a server.

mod invite_qr;
mod terminal;
mod theme;
mod tui;

pub use invite_qr::{InviteQrCode, QrCell};
use shaman_client::relay_said;
use shaman_managed_client as managed_client;
use shaman_protocol as protocol;
use shaman_text::{ansi, shown_text};
pub use tui::*;
