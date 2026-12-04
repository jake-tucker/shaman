//! Where a Subagent works, as a Client names it: its Workspace by the name
//! its own Server spells it with, and the Remote it lives on by this
//! Client's own name for it. The Subagents Section, the Subagent Picker and
//! the Transcript name a Subagent's place alike on every Client, by one
//! rule ([`entry_place`]); how a place is drawn, its Icons among it, is the
//! Client's.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use shaman_protocol::{Activity, Outlook, SessionId, SessionReference};

use crate::checkouts_and_paths::CheckoutsAndPaths;
use crate::pairings::{Named, Pairings, Reach};
use crate::subagent_tree::EntryLocation;

/// What parts a Remote's name from the Workspace after it, as each surface
/// the spec draws a place on says it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Separator {
    /// `Remote · Workspace`: the Subagents Section and the Subagent Picker.
    Middot,
    /// `remote › workspace`: a delegation's row in the Transcript.
    Chevron,
}

impl Separator {
    /// The separator as it stands between two words of one line, spaced.
    pub const fn text(self) -> &'static str {
        match self {
            Self::Middot => " · ",
            Self::Chevron => " › ",
        }
    }

    /// The separator alone, for a line whose parts are spaced by their
    /// drawing.
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Middot => "·",
            Self::Chevron => "›",
        }
    }
}

/// Where a Subagent works, as the client names it: the Remote it lives on,
/// where that differs from where it is named from, and its Workspace's name,
/// empty where nothing current is known of it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Place {
    pub remote: Option<String>,
    pub workspace: String,
}

impl Place {
    /// The place on one line: `[remote{separator}]workspace`, or the Remote
    /// alone where no Workspace is known.
    pub fn joined(&self, separator: Separator) -> String {
        match (&self.remote, self.workspace.is_empty()) {
            (Some(remote), false) => format!("{remote}{}{}", separator.text(), self.workspace),
            (Some(remote), true) => remote.clone(),
            (None, _) => self.workspace.clone(),
        }
    }

    /// Whether the place names nothing at all.
    pub fn is_empty(&self) -> bool {
        self.remote.is_none() && self.workspace.is_empty()
    }
}

/// The place `location` names, a Session's that lives where `reach` says:
/// its Remote as `location` names it, and its Workspace in the spelling of
/// the Server this Client reaches it on.
///
/// A Session this Client reaches on no Server — one on a Server it holds no
/// Pairing with — is spelled by none, not even the Server naming it, whose
/// spelling is not that Server's: its Workspace is named by the last part of
/// its path on either separator, since that Server's paths may be another
/// platform's. Every Client names every place by this one rule.
pub fn entry_place(paths: &CheckoutsAndPaths, location: &EntryLocation, reach: &Reach) -> Place {
    place(
        paths,
        location.remote.clone(),
        reach.origin(),
        &location.workspace_path,
    )
}

/// The place of a Session on the Remote named `remote`, where it names one,
/// working in the Workspace at `workspace_path` on the Server `lives_on`
/// names, where this Client reaches it. A Session with nothing current to
/// say of its Workspace names none.
fn place(
    paths: &CheckoutsAndPaths,
    remote: Option<String>,
    lives_on: Option<&Outlook>,
    workspace_path: &Path,
) -> Place {
    Place {
        remote,
        workspace: if workspace_path.as_os_str().is_empty() {
            String::new()
        } else {
            lives_on
                .and_then(|origin| paths.paths_for(origin))
                .map_or_else(
                    || any_workspace_name(workspace_path),
                    |paths| paths.name(workspace_path),
                )
        },
    }
}

/// What a Transcript held on `heading` names of where each delegation's
/// Subagent was spawned, reaching each through this Client's own `pairings`
/// and naming its Workspace through `paths`.
#[derive(Clone, Copy)]
pub struct SpawnPlaces<'a> {
    pub heading: &'a Outlook,
    pub pairings: &'a Pairings,
    pub paths: &'a CheckoutsAndPaths,
}

/// Where the Subagent a delegation's row spawned lives, as this Client
/// reaches it, and where it was spawned, where that differs from where its
/// delegating Session works.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Spawned {
    pub reach: Reach,
    pub place: Option<Place>,
}

impl Spawned {
    /// The Session the row opens: the Subagent where this Client reaches it,
    /// and none on a Server it holds no Pairing with.
    pub fn opens(&self, session_id: SessionId) -> Option<SessionReference> {
        self.reach
            .origin()
            .map(|origin| SessionReference::new(origin.clone(), session_id))
    }
}

impl SpawnPlaces<'_> {
    /// Where the Subagent `activity` spawned lives and was spawned, the
    /// Remote named by this Client's own name for it where it holds a Pairing
    /// with it, and otherwise as the Session's Server names it. `None` for any
    /// Activity but a delegation.
    pub fn of(&self, activity: &Activity) -> Option<Spawned> {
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
        let location = EntryLocation {
            remote: origin
                .as_deref()
                .map(|named| reach.paired_remote().unwrap_or(named).to_owned()),
            workspace_path: workspace_path.clone().unwrap_or_default(),
            workspace_icon: None,
        };
        let place = entry_place(self.paths, &location, &reach);
        Some(Spawned {
            place: (!place.is_empty()).then_some(place),
            reach,
        })
    }

    /// A digest of what `activities`' delegation rows say of where their
    /// Subagents live, so a drawing keyed on it is drawn again once a
    /// Pairing, or a Server's spelling of its paths, changes what one of them
    /// names or opens.
    pub fn fingerprint(&self, activities: &[Activity]) -> u64 {
        let mut hasher = DefaultHasher::new();
        for spawned in activities.iter().map(|activity| self.of(activity)) {
            spawned
                .map(|spawned| (spawned.reach.origin().cloned(), spawned.place))
                .hash(&mut hasher);
        }
        hasher.finish()
    }
}

/// The name of the Workspace at `path` where the client has not heard how its
/// Server spells paths: the last part of it, on either separator, since that
/// Server's paths may be another platform's.
pub fn any_workspace_name(path: &Path) -> String {
    let spelled = path.to_string_lossy();
    let trimmed = spelled.trim_end_matches(['/', '\\']);
    match trimmed.rsplit(['/', '\\']).next() {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => crate::checkouts_and_paths::workspace_name(path),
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
    fn a_place_on_a_server_this_client_cannot_reach_is_spelled_by_none() {
        let location = EntryLocation {
            remote: Some("attic".to_owned()),
            workspace_path: std::path::PathBuf::from(r"C:\attic\boxes"),
            workspace_icon: None,
        };
        // This machine's own spelling is known, and is not the unpaired
        // Server's: its paths may be another platform's.
        let paths = CheckoutsAndPaths::default();
        let unpaired = Reach::NotPaired {
            origin: "attic".to_owned(),
        };
        assert_eq!(
            entry_place(&paths, &location, &unpaired),
            Place {
                remote: Some("attic".to_owned()),
                workspace: "boxes".to_owned(),
            }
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
