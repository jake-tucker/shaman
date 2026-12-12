//! Where a Subagent works, as the TUI names it: the shared model's place
//! (`shaman_client_model::subagent_place`), its Workspace by the name its own
//! Server spells it with, and the Remote it lives on beside the Icon the user
//! chose for it. The Subagents Section, the Subagent Picker and the
//! Transcript name a Subagent's place alike.

use std::collections::HashMap;

use shaman_client_model::{checkouts_and_paths::CheckoutsAndPaths, pairings::Reach};

pub(super) use shaman_client_model::subagent_place::{Separator, SpawnPlaces};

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
