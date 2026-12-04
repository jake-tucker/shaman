//! Where a Subagent works, as the TUI names it: its Workspace by the name its
//! own Server spells it with, and the Remote it lives on beside the Icon the
//! user chose for it. The Subagents Section, the Subagent Picker and the
//! Transcript name a Subagent's place alike.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use shaman_client_model::{
    checkouts_and_paths::CheckoutsAndPaths,
    pairings::{Named, Pairings, Reach},
};

use crate::protocol::{Activity, Outlook, SessionSnapshot};

/// What parts a Remote's name from the Workspace after it, as each surface
/// the spec draws a place on says it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Separator {
    /// `Remote · Workspace`: the Subagents Section and the Subagent Picker.
    Middot,
    /// `remote › workspace`: a delegation's row in the Transcript.
    Chevron,
}

impl Separator {
    pub(super) const fn text(self) -> &'static str {
        match self {
            Self::Middot => " · ",
            Self::Chevron => " › ",
        }
    }
}

/// Where a Subagent works, as the client names it: the Remote it lives on,
/// where that differs from where it is named from, and its Workspace's name,
/// empty where nothing current is known of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Place {
    pub(super) remote: Option<String>,
    pub(super) workspace: String,
}

impl Place {
    /// The place on one line: `[remote{separator}]workspace`, or the Remote
    /// alone where no Workspace is known.
    pub(super) fn joined(&self, separator: Separator) -> String {
        match (&self.remote, self.workspace.is_empty()) {
            (Some(remote), false) => format!("{remote}{}{}", separator.text(), self.workspace),
            (Some(remote), true) => remote.clone(),
            (None, _) => self.workspace.clone(),
        }
    }

    /// Whether the place names nothing at all.
    fn is_empty(&self) -> bool {
        self.remote.is_none() && self.workspace.is_empty()
    }
}

/// This Client's own name for the Remote `reach` names, where it holds a
/// Pairing with it.
fn our_name(reach: &Reach) -> Option<&str> {
    match reach {
        Reach::Paired(Outlook::Remote(ours)) => Some(ours),
        Reach::Paired(Outlook::Local) | Reach::NotPaired { .. } => None,
    }
}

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

    /// The place of a Session on the Remote named `remote`, where it names
    /// one, working in the Workspace at `workspace_path` on the Server
    /// `lives_on` names — where this Client reaches it. A Session with
    /// nothing current to say of its Workspace names none.
    pub(super) fn place(
        &self,
        remote: Option<String>,
        lives_on: Option<&Outlook>,
        workspace_path: &Path,
    ) -> Place {
        Place {
            remote,
            workspace: if workspace_path.as_os_str().is_empty() {
                String::new()
            } else {
                self.workspace_name(lives_on, workspace_path)
            },
        }
    }

    /// The glyph the Remote a Subagent lives on is named beside, as this
    /// Client reaches it: the Icon the user chose for a Remote it holds a
    /// Pairing with, and the plain monitor for one with none chosen or one
    /// it cannot reach.
    pub(super) fn remote_glyph(&self, reach: &Reach) -> char {
        our_name(reach)
            .and_then(|ours| self.remote_icons.get(ours))
            .and_then(|icon| shaman_icons::glyph(icon))
            .unwrap_or(shaman_icons::MONITOR)
    }
}

/// What a delegation's Transcript row names of where its Subagent was
/// spawned: the Origin the Transcript is held on, the Client's own Pairings,
/// through which it reaches the Remote a row names, and how it names a
/// Workspace there.
#[derive(Clone, Copy)]
pub(super) struct SpawnPlaces<'a> {
    pub(super) heading: &'a Outlook,
    pub(super) pairings: &'a Pairings,
    pub(super) places: Places<'a>,
}

impl SpawnPlaces<'_> {
    /// Where the Subagent `activity` spawned was spawned, as its row names it
    /// inline — `[remote › ]workspace` — where that differs from its
    /// delegating Session's: the Remote by this Client's own name for it
    /// where it holds a Pairing with it, and otherwise as the Session's
    /// Server names it. `None` for a row spawned where its delegating
    /// Session works, and for any other Activity.
    pub(super) fn of(&self, activity: &Activity) -> Option<String> {
        let Activity::Subagent {
            origin,
            workspace_path,
            ..
        } = activity
        else {
            return None;
        };
        let reach = self
            .pairings
            .reach(Named::spawned_by(self.heading, activity)?);
        let remote = origin
            .as_deref()
            .map(|named| our_name(&reach).unwrap_or(named).to_owned());
        let place = self.places.place(
            remote,
            reach.origin(),
            workspace_path.as_deref().unwrap_or(Path::new("")),
        );
        (!place.is_empty()).then(|| place.joined(Separator::Chevron))
    }

    /// A digest of what `snapshot`'s delegation rows name of their places, so
    /// a drawing keyed on it is drawn again once a Pairing or a Server's
    /// spelling of its paths changes what one of them says.
    pub(super) fn fingerprint(&self, snapshot: &SessionSnapshot) -> u64 {
        let mut hasher = DefaultHasher::new();
        for activity in &snapshot.activities {
            self.of(activity).hash(&mut hasher);
        }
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
    fn a_place_joins_its_remote_and_workspace_with_the_separator_its_surface_uses() {
        let place = |remote: Option<&str>, workspace: &str| Place {
            remote: remote.map(ToOwned::to_owned),
            workspace: workspace.to_owned(),
        };
        assert_eq!(
            place(Some("studio"), "ledger").joined(Separator::Middot),
            "studio · ledger"
        );
        assert_eq!(
            place(Some("studio"), "ledger").joined(Separator::Chevron),
            "studio › ledger"
        );
        assert_eq!(place(None, "api").joined(Separator::Chevron), "api");
        assert_eq!(
            place(Some("studio"), "").joined(Separator::Middot),
            "studio"
        );
    }

    #[test]
    fn a_workspace_with_no_spelling_heard_is_named_by_its_last_part_on_either_separator() {
        assert_eq!(any_workspace_name(Path::new("/srv/ledger")), "ledger");
        assert_eq!(any_workspace_name(Path::new("/srv/ledger/")), "ledger");
        assert_eq!(any_workspace_name(Path::new(r"C:\work\ledger")), "ledger");
        assert_eq!(any_workspace_name(Path::new(r"C:\work\ledger\")), "ledger");
    }
}
