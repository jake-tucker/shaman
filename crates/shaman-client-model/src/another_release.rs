//! What a Client says where its machine's Server is of another release and
//! speaks a wire the Client does not: which of the two is older, and so which
//! to update. A machine's Client and Server match `PROTOCOL_VERSION` exactly
//! (ADR-0078), so no Client attaches to such a Server; it names the side to
//! update, and never either side's number.
//!
//! The words are kept here once, in a window's form and in a terminal's, so
//! the desktop app and the TUI say the same three things.

use shaman_protocol::{PROTOCOL_VERSION, ServerIdentity};

#[cfg(test)]
mod tests;

/// Which side of a Client and its machine's Server of another release is to
/// be updated, told by the build of the `shaman` the Client starts on disk
/// now and by whose wire is the newer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnotherRelease {
    /// The `shaman` on disk is the Server's own build: Shaman was updated
    /// under this Client, which is the older, and starting it again from
    /// disk meets the Server.
    Updated,
    /// A `shaman` of a newer release than this Client and the one on disk
    /// started the Server: this Client is to be updated.
    ServerNewer,
    /// A `shaman` of an older release than this Client started the Server:
    /// that `shaman` is to be updated.
    ServerOlder,
}

impl AnotherRelease {
    /// Which side to update, between the `shaman` the Client starts, whose
    /// build read on disk now is `on_disk_build` (none where it cannot be
    /// read, which is told as another build than the Server's), and the
    /// Server, which speaks a wire other than the Client's.
    pub fn between(on_disk_build: Option<&str>, server: &ServerIdentity) -> Self {
        if on_disk_build == Some(server.build_identity.as_str()) {
            Self::Updated
        } else if server.protocol_version > PROTOCOL_VERSION {
            Self::ServerNewer
        } else {
            Self::ServerOlder
        }
    }

    /// What the desktop app's window says of it.
    pub fn in_a_window(self) -> &'static str {
        match self {
            Self::Updated => "Shaman was updated. Quit and open it again.",
            Self::ServerNewer => "A newer Shaman is running on this machine. Update this app.",
            Self::ServerOlder => {
                "An older `shaman` started on this machine. Update that one, then open Shaman again."
            }
        }
    }

    /// What a terminal says of it, as the TUI leaves. A terminal runs
    /// `shaman` rather than opening an app, and has left by the time this is
    /// read, so there is nothing to quit.
    pub fn in_a_terminal(self) -> &'static str {
        match self {
            Self::Updated => "Shaman was updated. Run `shaman` again.",
            Self::ServerNewer => "A newer Shaman is running on this machine. Update this `shaman`.",
            Self::ServerOlder => {
                "An older `shaman` started on this machine. Update that one, then run `shaman` again."
            }
        }
    }
}
