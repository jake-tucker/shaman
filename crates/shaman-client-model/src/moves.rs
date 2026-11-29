//! What a Client says of a Move it asked of a Session, and the Moves it has
//! asked and not heard back about.

use std::path::Path;

use shaman_protocol::SessionReference;

/// How the composer line begins saying a Move is waiting, which ends in the
/// Move's destination.
pub const MOVE_PENDING_SAID: &str = "The session moves once the work under way settles, to ";

/// What the composer line says of a Move waiting to take the Session to
/// `destination`. With nothing under way it applies before the Session's next
/// Turn begins, which is as soon as that reads.
pub(crate) fn move_pending_acknowledgement(destination: &Path) -> String {
    format!("{MOVE_PENDING_SAID}{}", destination.display())
}

/// The name a reader knows a directory by: its last component, or the whole
/// path where it has none.
pub(crate) fn directory_name(directory: &Path) -> String {
    directory
        .file_name()
        .map_or_else(
            || directory.as_os_str().to_string_lossy(),
            |name| name.to_string_lossy(),
        )
        .into_owned()
}

/// The Sessions this Client has asked a Move of and not been answered about,
/// one entry an ask. Making a Worktree and resuming the Agent in it can take
/// a while, and until the Server answers nothing else on screen says the Move
/// was heard.
#[derive(Clone, Debug, Default)]
pub(crate) struct MovesInFlight(Vec<SessionReference>);

impl MovesInFlight {
    pub(crate) fn ask(&mut self, session: SessionReference) {
        self.0.push(session);
    }

    pub(crate) fn answered(&mut self, session: &SessionReference) {
        if let Some(index) = self.0.iter().position(|moving| moving == session) {
            self.0.swap_remove(index);
        }
    }

    pub(crate) fn contains(&self, session: &SessionReference) -> bool {
        self.0.contains(session)
    }

    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        for session in &mut self.0 {
            renames.apply_reference(session);
        }
    }

    pub(crate) fn forget_origin(&mut self, origin: &shaman_protocol::Outlook) {
        self.0.retain(|session| session.origin != *origin);
    }
}
