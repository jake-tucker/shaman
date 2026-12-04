//! Where a Subagent works, as the TUI names it: the shared model's place
//! (`shaman_client_model::subagent_place`), its Workspace by the name its own
//! Server spells it with, and the Remote it lives on beside the Icon the user
//! chose for it. The Subagents Section, the Subagent Picker and the
//! Transcript name a Subagent's place alike.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use shaman_client_model::{
    checkouts_and_paths::CheckoutsAndPaths,
    pairings::{Pairings, Reach},
    subagent_place,
};

pub(super) use shaman_client_model::subagent_place::{Place, Separator};

use crate::protocol::{Activity, Outlook, SessionSnapshot};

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
        subagent_place::place(self.paths, remote, lives_on, workspace_path)
    }

    /// The glyph the Remote a Subagent lives on is named beside, as this
    /// Client reaches it: the Icon the user chose for a Remote it holds a
    /// Pairing with, and the plain monitor for one with none chosen or one
    /// it cannot reach.
    pub(super) fn remote_glyph(&self, reach: &Reach) -> char {
        reach
            .paired_remote()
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
        subagent_place::spawned_place(self.places.paths, self.pairings, self.heading, activity)
            .map(|place| place.joined(Separator::Chevron))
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
