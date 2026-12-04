//! Where a Subagent works, as a Client names it: its Workspace by the name
//! its own Server spells it with, and the Remote it lives on by this
//! Client's own name for it. The Subagents Section, the Subagent Picker and
//! the Transcript name a Subagent's place alike on every Client; how a place
//! is drawn, its Icons among it, is the Client's.

use std::path::Path;

use shaman_protocol::{Activity, Outlook};

use crate::checkouts_and_paths::CheckoutsAndPaths;
use crate::pairings::{Named, Pairings};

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
    pub const fn text(self) -> &'static str {
        match self {
            Self::Middot => " · ",
            Self::Chevron => " › ",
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

/// The name of the Workspace at `path` on the Server `lives_on` names, where
/// this Client reaches it: in that Server's own spelling where the client has
/// heard it, and otherwise the last part of the path on either separator,
/// since a Remote's paths, and one this Client cannot reach, may be another
/// platform's.
pub fn workspace_name(
    paths: &CheckoutsAndPaths,
    lives_on: Option<&Outlook>,
    path: &Path,
) -> String {
    lives_on
        .and_then(|origin| paths.paths_for(origin))
        .map_or_else(|| any_workspace_name(path), |paths| paths.name(path))
}

/// The place of a Session on the Remote named `remote`, where it names one,
/// working in the Workspace at `workspace_path` on the Server `lives_on`
/// names — where this Client reaches it. A Session with nothing current to
/// say of its Workspace names none.
pub fn place(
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
            workspace_name(paths, lives_on, workspace_path)
        },
    }
}

/// Where the Subagent `activity` spawned was spawned, where that differs
/// from where its delegating Session works, held in a Transcript on
/// `heading`: the Remote by this Client's own name for it where it holds a
/// Pairing with it, and otherwise as the Session's Server names it. `None`
/// for a row spawned where its delegating Session works, and for any other
/// Activity.
pub fn spawned_place(
    paths: &CheckoutsAndPaths,
    pairings: &Pairings,
    heading: &Outlook,
    activity: &Activity,
) -> Option<Place> {
    let Activity::Subagent {
        origin,
        workspace_path,
        ..
    } = activity
    else {
        return None;
    };
    let reach = pairings.reach(Named::spawned_by(heading, activity)?);
    let remote = origin
        .as_deref()
        .map(|named| reach.paired_remote().unwrap_or(named).to_owned());
    let place = place(
        paths,
        remote,
        reach.origin(),
        workspace_path.as_deref().unwrap_or(Path::new("")),
    );
    (!place.is_empty()).then_some(place)
}

/// The name of the Workspace at `path` where the client has not heard how its
/// Server spells paths: the last part of it, on either separator.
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
    fn a_workspace_with_no_spelling_heard_is_named_by_its_last_part_on_either_separator() {
        assert_eq!(any_workspace_name(Path::new("/srv/ledger")), "ledger");
        assert_eq!(any_workspace_name(Path::new("/srv/ledger/")), "ledger");
        assert_eq!(any_workspace_name(Path::new(r"C:\work\ledger")), "ledger");
        assert_eq!(any_workspace_name(Path::new(r"C:\work\ledger\")), "ledger");
    }
}
