//! Where a Subagent works, as the TUI names it: its Workspace by the name its
//! own Server spells it with, and the Remote it lives on beside the Icon the
//! user chose for it. The Subagents Section, the Subagent Picker and the
//! Transcript name a Subagent's place alike.

use std::collections::HashMap;
use std::path::Path;

use shaman_client_model::{
    checkouts_and_paths::CheckoutsAndPaths,
    pairings::{Named, Pairings, Reach},
};

use crate::protocol::{Activity, Outlook};

/// What the TUI names a Subagent's place by: each Server's Workspace paths,
/// as far as the client has heard how that Server spells them, and the
/// Icons the user chose for the Remotes this Client holds a Pairing with.
#[derive(Clone, Copy)]
pub(super) struct Places<'a> {
    pub(super) paths: &'a CheckoutsAndPaths,
    /// Each Remote's chosen Icon by Icon Catalog name, keyed by this
    /// Client's own name for it.
    pub(super) remote_icons: &'a HashMap<String, String>,
}

impl Places<'_> {
    /// The name of the Workspace at `path` on the Server `origin` names: in
    /// that Server's own spelling where the client has heard it, and
    /// otherwise the last part of the path on either separator, since a
    /// Remote's paths, and one this Client cannot reach, may be another
    /// platform's.
    pub(super) fn workspace_name(&self, origin: Option<&Outlook>, path: &Path) -> String {
        origin
            .and_then(|origin| self.paths.paths_for(origin))
            .map_or_else(|| any_workspace_name(path), |paths| paths.name(path))
    }

    /// The glyph the Remote a Subagent lives on is named beside, as this
    /// Client reaches it: the Icon the user chose for a Remote it holds a
    /// Pairing with, and the plain monitor for one with none chosen or one
    /// it cannot reach.
    pub(super) fn remote_glyph(&self, reach: &Reach) -> char {
        match reach {
            Reach::Paired(Outlook::Remote(ours)) => self
                .remote_icons
                .get(ours)
                .and_then(|icon| shaman_icons::glyph(icon)),
            Reach::Paired(Outlook::Local) | Reach::NotPaired { .. } => None,
        }
        .unwrap_or(shaman_icons::MONITOR)
    }
}

/// What a delegation's Transcript row names of where its Subagent was
/// spawned: the Client's own Pairings, through which it reaches the Remote
/// the row names, and how it names a Workspace there.
#[derive(Clone, Copy)]
pub(super) struct SpawnPlaces<'a> {
    pub(super) pairings: &'a Pairings,
    pub(super) places: Places<'a>,
}

impl SpawnPlaces<'_> {
    /// Where the Subagent a row of a Transcript held on `heading` spawned
    /// was spawned, as the row names it inline — `[remote › ]workspace` —
    /// where that differs from its delegating Session's: the Remote by this
    /// Client's own name for it where it holds a Pairing with it, and
    /// otherwise as the Session's Server names it. `None` for a row spawned
    /// where its delegating Session works, and for any other Activity.
    pub(super) fn of(&self, heading: &Outlook, activity: &Activity) -> Option<String> {
        let Activity::Subagent {
            origin,
            workspace_path,
            ..
        } = activity
        else {
            return None;
        };
        let named = Named::spawned_by(heading, activity)?;
        let reach = self.pairings.reach(named);
        let lives_on = match &reach {
            Reach::Paired(origin) => Some(origin),
            Reach::NotPaired { .. } => None,
        };
        let remote = origin.as_deref().map(|named| match &reach {
            Reach::Paired(Outlook::Remote(ours)) => ours.as_str(),
            Reach::Paired(Outlook::Local) | Reach::NotPaired { .. } => named,
        });
        let workspace = workspace_path
            .as_deref()
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| self.places.workspace_name(lives_on, path));
        match (remote, workspace) {
            (Some(remote), Some(workspace)) => Some(format!("{remote} › {workspace}")),
            (Some(remote), None) => Some(remote.to_owned()),
            (None, Some(workspace)) => Some(workspace),
            (None, None) => None,
        }
    }

    /// A digest of the Pairings these places are named through, so a drawing
    /// keyed on it is drawn again once they change.
    pub(super) fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.pairings.hash(&mut hasher);
        hasher.finish()
    }
}

/// The name of the Workspace at `path` where the client has not heard how its
/// Server spells paths: the last part of it, on either separator.
pub(super) fn any_workspace_name(path: &Path) -> String {
    let spelled = path.to_string_lossy();
    let trimmed = spelled.trim_end_matches(['/', '\\']);
    match trimmed.rsplit(['/', '\\']).next() {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => shaman_client_model::checkouts_and_paths::workspace_name(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_with_no_spelling_heard_is_named_by_its_last_part_on_either_separator() {
        assert_eq!(any_workspace_name(Path::new("/srv/ledger")), "ledger");
        assert_eq!(any_workspace_name(Path::new("/srv/ledger/")), "ledger");
        assert_eq!(any_workspace_name(Path::new(r"C:\work\ledger")), "ledger");
        assert_eq!(any_workspace_name(Path::new(r"C:\work\ledger\")), "ledger");
    }
}
