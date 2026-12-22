//! What a reader narrows a surface listing Sessions to.

use std::path::Path;

use shaman_protocol::{Origin, Workspace};

use super::{ListedSession, rooted_at};
use crate::remotes::{RemoteRenames, machine_label};

/// What a selector calls the widest scope, whether or not a Remote is paired.
const ALL_WORKSPACES: &str = "All workspaces";

/// What a surface listing Sessions is narrowed to: every Workspace of every
/// reachable Server, one Server, or one Workspace of one.
///
/// This is the reader's own view of their work rather than a question for the
/// server, which is why it is not the
/// [`SessionListScope`](super::SessionListScope) a listing asks with. The
/// Sidebar asks every Server for its whole body of work however narrow the
/// scope, because its selector's entries are read off that listing and would
/// otherwise vanish the moment the reader narrowed to one of them: were the
/// two one type, a later hand would be free to send this one, and the selector
/// would empty itself the first time it was used.
///
/// The Sidebar's is seeded by the initial-scope Setting and moved by its
/// selector, which writes nothing back. Otherwise it moves only to keep naming
/// what it named: with a Remote renamed or gone, with the open Session's Move
/// out of the Workspace narrowed to, and with the Workspace the Client turns
/// out to have opened in. Nothing the reader opens moves it.
#[derive(Clone, Debug, Eq)]
pub enum ListingScope {
    AllWorkspaces,
    Origin(Origin),
    /// A Workspace on the Server it lives on, since a Workspace's id is unique
    /// only within one.
    Workspace {
        origin: Origin,
        workspace: Workspace,
    },
}

impl PartialEq for ListingScope {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::AllWorkspaces, Self::AllWorkspaces) => true,
            (Self::Origin(left), Self::Origin(right)) => left == right,
            (
                Self::Workspace { origin, workspace },
                Self::Workspace {
                    origin: other_origin,
                    workspace: other,
                },
            ) => origin == other_origin && workspace.id == other.id,
            _ => false,
        }
    }
}

impl ListingScope {
    /// The one Server this scope is narrowed to, where it is.
    pub fn origin(&self) -> Option<&Origin> {
        match self {
            Self::AllWorkspaces => None,
            Self::Origin(origin) | Self::Workspace { origin, .. } => Some(origin),
        }
    }

    /// Whether this scope draws anything from `origin`.
    pub fn takes_in(&self, origin: &Origin) -> bool {
        self.origin().is_none_or(|only| only == origin)
    }

    /// What a selector calls this scope: a Server by its name, and a Workspace
    /// by the name a row gives it, after its Remote's where it is on one.
    pub fn label(&self, name: &dyn Fn(&Origin, &Path) -> String) -> String {
        match self {
            Self::AllWorkspaces => ALL_WORKSPACES.to_owned(),
            Self::Origin(origin) => machine_label(origin).to_owned(),
            Self::Workspace { origin, workspace } => {
                let mut label = name(origin, &workspace.path);
                if let Some(remote) = origin.remote_name() {
                    label = format!("{remote} › {label}");
                }
                if workspace.main_unknown() {
                    label.push_str(" (main checkout unknown)");
                }
                label
            }
        }
    }

    /// Whether this Session is on the Server this scope names, and its work
    /// rooted at the Workspace it names. At it rather than under it: a
    /// Workspace is where work is rooted, so a Session in a directory beneath
    /// one belongs to its own Workspace and not to the one above.
    ///
    /// A Session whose Workspace Shaman could not read stands however narrow
    /// the listing of its Server. This is the reading the server gives a
    /// listing it narrows, and the two must agree: a Session nobody can place
    /// is one narrowing must not be the thing that hides.
    pub fn holds(&self, session: &ListedSession) -> bool {
        self.takes_in(&session.reference().origin)
            && match self {
                Self::AllWorkspaces | Self::Origin(_) => true,
                Self::Workspace { workspace, .. } => rooted_at(session, workspace),
            }
    }

    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Self::Origin(origin) | Self::Workspace { origin, .. } = self {
            renames.apply_origin(origin);
        }
    }
}
