//! The Peers paired with this machine's Server, as the Clients that manage
//! them show and change them: what a listing says of each ([`PeerReading`]),
//! the Grant of one being edited ([`PeerEdit`]), and what asks before one or
//! all of them are removed ([`RemovalWords`]).
//!
//! What a [`GrantDraft`] holds is what the reader has said of a Grant and
//! nothing else, over the Grant as the Server last told it. So an edit made
//! meanwhile by another hand shows through wherever the reader has said
//! nothing, and saving asks for what the reader said alone: one request, which
//! the Server makes whole or not at all.

use std::collections::BTreeMap;

use shaman_protocol::{
    Peer, PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling, SessionTimestamp,
    StatedGrant, UpdatePeerRequest,
};
use shaman_text::shown_text::short_fingerprint;

use crate::figures::ago;
use crate::identity_copy::{SavedIdentityDisplay, describe_saved_identity};

#[cfg(test)]
mod tests;

/// What a listing says of one Peer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeerReading<'a> {
    pub name: &'a str,
    /// Enough of its fingerprint to tell it by; [`Peer::fingerprint`] is the
    /// whole of it.
    pub fingerprint: &'a str,
    /// Whether [`Self::seen`] says it is connected, for a Client to mark.
    pub connected: bool,
    /// Current serving path(s) this Peer is connected over (e.g.
    /// `"Direct · QUIC"`, `"Direct · TCP"`, or overlapping paths), shown in
    /// serving details across CLI, TUI, and desktop (ADR-0124, #1190).
    pub active_paths: Vec<String>,
    /// "Connected", or when it last was: "Last seen 2 hours ago".
    pub seen: String,
    /// "Paired 3 days ago"; none where that was not kept as it paired.
    pub paired: Option<String>,
    /// What to do about its being too old to be let in, where it is.
    pub behind: Option<&'static str>,
    /// Its Grant in a few words: "Operate · routine".
    pub access: Option<String>,
    /// Saved authenticated identity details (algorithm and attributed storage
    /// claim) for Peer details views; kept out of ordinary list summaries.
    pub identity: Option<SavedIdentityDisplay>,
}

impl<'a> PeerReading<'a> {
    /// What is said of `peer` as of `now`. Only its coming and going is told
    /// as it happens, so a Client reads this again as time passes.
    pub fn of(peer: &'a Peer, now: SessionTimestamp) -> Self {
        Self {
            name: &peer.name,
            fingerprint: short_fingerprint(&peer.fingerprint),
            connected: peer.connected,
            active_paths: peer
                .active_paths
                .iter()
                .map(shaman_protocol::PeerActivePath::label)
                .collect(),
            seen: match peer.last_seen_at {
                _ if peer.connected => "Connected".to_owned(),
                Some(at) => format!("Last seen {}", ago(at, now)),
                // One paired before either was kept may well have connected.
                None if peer.paired_at.is_none() => "Last seen not recorded".to_owned(),
                None => "Never connected".to_owned(),
            },
            paired: peer.paired_at.map(|at| format!("Paired {}", ago(at, now))),
            behind: peer.behind.then_some("Too old · update Shaman there"),
            access: peer.grant.grant().map(|grant| grant.summary()),
            identity: peer.identity.as_ref().map(describe_saved_identity),
        }
    }
}

/// What one thing a reader may choose of a Grant is called, and what choosing
/// it means.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChoiceWords {
    pub label: &'static str,
    pub about: &'static str,
}

/// What an editor of a Grant calls choosing the whole of it.
pub const PRESET: &str = "Preset";

/// What an editor of a Grant heads the Capabilities it allows with.
pub const ALLOWED: &str = "Allowed";

/// What an editor of a Grant calls how far a Peer's work runs on its own.
pub const POSTURE_LIMIT: &str = "Posture limit";

/// What choosing no [`GrantChoice`] means, the Capabilities being the reader's
/// own.
pub const CUSTOM_GRANT_ABOUT: &str = "Custom: what is ticked below, and nothing else";

/// What allowing `capability` is called.
pub const fn capability_words(capability: PeerCapability) -> ChoiceWords {
    let (label, about) = match capability {
        PeerCapability::SessionsRead => ("Read sessions", "Read sessions and follow them"),
        PeerCapability::SessionsOperate => (
            "Operate sessions",
            "Begin, prompt, interrupt and change sessions it can read, and answer what they ask",
        ),
        PeerCapability::FilesystemRead => {
            ("Browse directories", "List the directories of this machine")
        }
        PeerCapability::UsageRead => ("Read usage metrics", "See what agents here have used"),
        PeerCapability::ForgeRead => (
            "Read GitHub",
            "Read issues, pull requests and their checks as this machine is signed in to GitHub",
        ),
        PeerCapability::ForgeWrite => (
            "Change GitHub",
            "File, edit, comment on, review and merge, and push and open pull requests, as this \
             machine is signed in to GitHub",
        ),
        PeerCapability::AgentsRemote => (
            "Let its agents act here",
            "Have agents there act on sessions here, and run subagents here",
        ),
        PeerCapability::Unknown => ("Something else", "Something Shaman here does not know"),
    };
    ChoiceWords { label, about }
}

/// What holding a Peer's work to `ceiling` is called.
pub const fn ceiling_words(ceiling: PostureCeiling) -> ChoiceWords {
    let (label, about) = match ceiling {
        PostureCeiling::Ask => ("Ask", "Its work asks before it edits or runs anything"),
        PostureCeiling::Routine => (
            "Routine",
            "Routine work in the workspace runs unasked, and anything beyond it asks",
        ),
        PostureCeiling::Contained => (
            "Contained",
            "Nothing asks, and what its sandbox or allowlist does not let it do is refused",
        ),
        PostureCeiling::Unrestricted => ("Unrestricted", "Nothing asks, and nothing is refused"),
        PostureCeiling::Unknown => ("Unknown limit", "A limit Shaman here does not know"),
    };
    ChoiceWords { label, about }
}

/// What a reader picks a whole Grant by: a Preset, or allowing nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GrantChoice {
    Preset(PeerGrantPreset),
    /// Holds no Capability, and stays paired.
    Paused,
}

impl GrantChoice {
    /// Each of them, as they are offered.
    pub const ALL: [Self; 4] = [
        Self::Preset(PeerGrantPreset::Observe),
        Self::Preset(PeerGrantPreset::Operate),
        Self::Preset(PeerGrantPreset::Full),
        Self::Paused,
    ];

    /// What it is called.
    pub const fn words(self) -> ChoiceWords {
        let (label, about) = match self {
            Self::Preset(preset) => (
                preset.label(),
                match preset {
                    PeerGrantPreset::Observe => "Reads sessions, and changes nothing",
                    PeerGrantPreset::Operate => "Works with sessions here as you do",
                    PeerGrantPreset::Full => "Lets agents there act here too, with no limit",
                },
            ),
            Self::Paused => (
                "Paused",
                "Stays paired, and may do nothing until you allow it",
            ),
        };
        ChoiceWords { label, about }
    }

    const fn capabilities(self) -> &'static [PeerCapability] {
        match self {
            Self::Preset(preset) => preset.capabilities(),
            Self::Paused => &[],
        }
    }
}

/// A Grant as a reader is changing it, whether a Peer's or the one an Invite
/// is to give: what they said of it, over the Grant it changes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrantDraft {
    held: PeerGrant,
    capabilities: BTreeMap<PeerCapability, bool>,
    posture_ceiling: Option<PostureCeiling>,
}

impl GrantDraft {
    /// A draft of `held`, nothing of it changed yet.
    pub fn new(held: PeerGrant) -> Self {
        Self {
            held,
            capabilities: BTreeMap::new(),
            posture_ceiling: None,
        }
    }

    /// The Grant as it would be.
    pub fn grant(&self) -> PeerGrant {
        PeerGrant::new(
            PeerCapability::ALL
                .into_iter()
                .filter(|capability| self.allows(*capability)),
            self.posture_ceiling(),
        )
    }

    /// Whether `capability` would be allowed.
    pub fn allows(&self, capability: PeerCapability) -> bool {
        self.capabilities
            .get(&capability)
            .copied()
            .unwrap_or_else(|| self.held.allows(capability))
    }

    /// How far its work would run on its own.
    pub fn posture_ceiling(&self) -> PostureCeiling {
        self.posture_ceiling.unwrap_or(self.held.posture_ceiling())
    }

    /// The choice whose Capabilities these would be, whatever the ceiling; none
    /// where they are the reader's own.
    pub fn choice(&self) -> Option<GrantChoice> {
        let grant = self.grant();
        GrantChoice::ALL
            .into_iter()
            .find(|choice| choice.capabilities() == grant.capabilities())
    }

    /// Takes `choice` whole: every Capability it gives and none besides, and
    /// the ceiling a Preset gives. Pausing says nothing of the ceiling, so it
    /// is as it was when something is allowed again.
    pub fn choose(&mut self, choice: GrantChoice) {
        let given = choice.capabilities();
        self.capabilities = PeerCapability::ALL
            .into_iter()
            .map(|capability| (capability, given.contains(&capability)))
            .collect();
        self.posture_ceiling = match choice {
            GrantChoice::Preset(preset) => Some(preset.posture_ceiling()),
            GrantChoice::Paused => None,
        };
    }

    /// Allows `capability`, or allows it no longer. Back as the Peer holds it,
    /// it is something the reader has said nothing of.
    pub fn toggle(&mut self, capability: PeerCapability) {
        let allowed = !self.allows(capability);
        if allowed == self.held.allows(capability) {
            self.capabilities.remove(&capability);
        } else {
            self.capabilities.insert(capability, allowed);
        }
    }

    /// Lets its work run on its own up to `ceiling`.
    pub fn set_posture_ceiling(&mut self, ceiling: PostureCeiling) {
        self.posture_ceiling = (ceiling != self.held.posture_ceiling()).then_some(ceiling);
    }

    /// The one request that makes the Grant this, changing nothing the reader
    /// said nothing of; none where it is this already.
    pub fn request(&self) -> Option<UpdatePeerRequest> {
        let said = |allowed: bool| {
            self.capabilities
                .iter()
                .filter(|(_, said)| **said == allowed)
                .map(|(capability, _)| *capability)
                .collect()
        };
        (self.grant() != self.held).then(|| UpdatePeerRequest {
            grant: StatedGrant {
                capabilities: None,
                posture_ceiling: self.posture_ceiling,
            },
            add_capabilities: said(true),
            remove_capabilities: said(false),
        })
    }

    /// What saving it does at once to what the Peer's Agents have running on
    /// this Server, where it does anything: said before it is saved.
    pub fn warning(&self) -> Option<&'static str> {
        let agents = PeerCapability::AgentsRemote;
        if !self.held.allows(agents) {
            return None;
        }
        if !self.allows(agents) {
            return Some("Saving stops whatever its agents have running here.");
        }
        (self.posture_ceiling().level() < self.held.posture_ceiling().level()).then_some(
            "Saving holds whatever its agents have running here to this limit, and interrupts \
             what cannot change while it works.",
        )
    }
}

/// What the answer to a request makes of an edit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PeerEditAnswered {
    /// It is saved, and the edit over.
    Saved,
    /// It stands as it was, [`PeerEdit::refusal`] saying why.
    Refused,
    /// The request was not the one that saves this edit.
    NotAwaited,
}

/// The Grant of one enrolled Peer being edited, from its editor opening until
/// it is saved or let go of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeerEdit {
    peer_id: String,
    draft: GrantDraft,
    /// The request that saves it, while it is awaited.
    saving: Option<u64>,
    refusal: Option<String>,
}

impl PeerEdit {
    /// An edit of what `peer` may do here; none where the Server did not say
    /// what that is.
    pub fn of(peer: &Peer) -> Option<Self> {
        Some(Self {
            peer_id: peer.id.clone(),
            draft: GrantDraft::new(peer.grant.grant()?),
            saving: None,
            refusal: None,
        })
    }

    pub fn peer_id(&self) -> &str {
        &self.peer_id
    }

    pub const fn draft(&self) -> &GrantDraft {
        &self.draft
    }

    /// The draft, to change; none while it is being saved.
    pub fn draft_mut(&mut self) -> Option<&mut GrantDraft> {
        self.saving.is_none().then_some(&mut self.draft)
    }

    pub const fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// Why it was not saved, where it was refused as it last was asked for.
    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    /// Takes `peers` as the Server now lists them, and answers whether the one
    /// edited is still among them: where it is not, the edit is over.
    #[must_use]
    pub fn follow(&mut self, peers: &[Peer]) -> bool {
        let Some(peer) = peers.iter().find(|peer| peer.id == self.peer_id) else {
            return false;
        };
        if let Some(held) = peer.grant.grant() {
            self.draft.held = held;
        }
        true
    }

    /// What to ask the Server for, of the Peer [`Self::peer_id`], to save it,
    /// as the Client's own request `request_id`: it is being saved from then
    /// on, until that is [`Self::answered`]. None where it is already, or
    /// where nothing is changed.
    pub fn save(&mut self, request_id: u64) -> Option<UpdatePeerRequest> {
        if self.saving.is_some() {
            return None;
        }
        let request = self.draft.request()?;
        self.saving = Some(request_id);
        self.refusal = None;
        Some(request)
    }

    /// Takes what the request `request_id` came to, its refusal as the Server
    /// said it, and answers what that makes of the edit.
    #[must_use]
    pub fn answered(&mut self, request_id: u64, result: Result<(), String>) -> PeerEditAnswered {
        if self.saving != Some(request_id) {
            return PeerEditAnswered::NotAwaited;
        }
        self.saving = None;
        match result {
            Ok(()) => PeerEditAnswered::Saved,
            Err(why) => {
                self.refusal = Some(why);
                PeerEditAnswered::Refused
            }
        }
    }
}

/// What asks before a Pairing is ended from this side.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemovalWords {
    /// Which Peer, or how many.
    pub question: String,
    /// What it ends at once.
    pub effects: &'static str,
    /// What answers yes.
    pub confirm: &'static str,
}

impl RemovalWords {
    /// What asks before `peer` is removed.
    pub fn of(peer: &Peer) -> Self {
        Self {
            question: format!("Remove “{}”?", peer.name),
            effects: "Its connection is cut, whatever its agents have running here is stopped, \
                      and it needs a new invite to pair again.",
            confirm: "Remove",
        }
    }

    /// What asks before every one of `count` Peers is removed; none where
    /// there is none.
    pub fn every(count: usize) -> Option<Self> {
        let question = match count {
            0 => return None,
            1 => "Remove the 1 peer of this server?".to_owned(),
            _ => format!("Remove all {count} peers of this server?"),
        };
        Some(Self {
            question,
            effects: "Every peer's connection is cut, whatever their agents have running here is \
                      stopped, and any invite not yet redeemed stops working.",
            confirm: "Remove all",
        })
    }
}
