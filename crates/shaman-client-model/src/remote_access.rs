//! What a Remote lets this side do there, in the words every Client says it
//! in: the quiet tag a working surface wears, why something is not offered
//! before it is asked, how a Session running past this side's Posture Ceiling
//! is brought down to it, and what a Server's refusal says once it was asked
//! all the same (ADR-0106, ADR-0107).
//!
//! The words are kept here once, so the TUI, the desktop app and the phone say
//! the same things. Each leaves room for the Remote to be called whatever the
//! Client calls it mid-sentence, its name or "the server", and none leads with
//! it. How a Grant reads whole is
//! [`PeerGrant::summary`](shaman_protocol::PeerGrant::summary).

use shaman_protocol::{
    ApprovalPosture, PeerCapability, PeerGrant, PostureCeiling, Remote, SessionError,
    SessionErrorCode,
};

use crate::model_picker::posture_plain_words;

#[cfg(test)]
mod tests;

/// What one Remote lets this side do there, as it last said, under what the
/// Client calls it. A Remote that says nothing of it, being older than Grants,
/// limits nothing, as this side's own Server does not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteAccess {
    named: String,
    grant: Option<PeerGrant>,
}

/// Why a Remote lets this side read none of its Sessions, though it answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Barred {
    /// It lets this side do nothing at all until its owner resumes it.
    Paused,
    /// It allows something, and not reading its Sessions.
    SessionsNotAllowed,
}

/// A Session running under an Approval Posture past this side's Posture
/// Ceiling, so that nothing may be sent to it until it is brought down.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PastCeiling {
    /// Why nothing may be sent, over the composer that takes nothing.
    pub words: String,
    /// What brings it down, in one step; none where its posture is one this
    /// build cannot read at all, and so cannot lower.
    pub lower: Option<LowerPosture>,
}

/// The one step that brings a Session down to this side's Posture Ceiling.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LowerPosture {
    /// The posture to set the Session to.
    pub posture: ApprovalPosture,
    /// What the control says: "Lower this session to Accept edits".
    pub label: String,
}

impl Barred {
    /// What the one subdued row its Sessions give way to wears after the
    /// Remote's name.
    pub const fn marker(self) -> &'static str {
        match self {
            Self::Paused => "[access paused]",
            Self::SessionsNotAllowed => "[sessions not allowed]",
        }
    }

    /// Said where its Sessions, or the Landing's composer, would be.
    pub fn words(self, named: &str) -> String {
        match self {
            Self::Paused => {
                format!("Access to {named} is paused. Its owner can resume it there.")
            }
            Self::SessionsNotAllowed => {
                format!("Reading sessions is not allowed on {named}. Its owner can allow it there.")
            }
        }
    }

    /// Said over a Transcript already open, which stands as it was last read.
    pub fn over_a_transcript(self, named: &str) -> String {
        match self {
            Self::Paused => format!(
                "Access to {named} is paused, so this session is no longer kept up to date here"
            ),
            Self::SessionsNotAllowed => format!(
                "Reading sessions is no longer allowed on {named}, so this one is not kept up to \
                 date here"
            ),
        }
    }
}

impl RemoteAccess {
    /// What the Remote the Client calls `named` mid-sentence lets this side do
    /// there, where `grant` is what it last said.
    pub fn new(named: impl Into<String>, grant: Option<PeerGrant>) -> Self {
        Self {
            named: named.into(),
            grant,
        }
    }

    /// What `remote` lets this side do there, called by its name.
    pub fn of(remote: &Remote) -> Self {
        Self::new(remote.name.clone(), remote.grant())
    }

    /// Whether the Remote, as it last said, allows what takes `capability`.
    pub fn allows(&self, capability: PeerCapability) -> bool {
        self.grant
            .as_ref()
            .is_none_or(|grant| grant.allows(capability))
    }

    /// How far this side's work may run on its own there, as far as it is
    /// held to anything: none where nothing limits it.
    pub fn ceiling(&self) -> Option<PostureCeiling> {
        self.grant
            .as_ref()
            .map(PeerGrant::posture_ceiling)
            .filter(|ceiling| !ceiling.is_unrestricted())
    }

    /// The Grant in a few words, as a list of Remotes says it beside each;
    /// none where the Remote is too old to say.
    pub fn summary(&self) -> Option<String> {
        self.grant.as_ref().map(PeerGrant::summary)
    }

    /// Why its Sessions cannot be read, where they cannot.
    pub fn barred(&self) -> Option<Barred> {
        let grant = self.grant.as_ref()?;
        if grant.capabilities().is_empty() {
            Some(Barred::Paused)
        } else if grant.allows(PeerCapability::SessionsRead) {
            None
        } else {
            Some(Barred::SessionsNotAllowed)
        }
    }

    /// What stands where a composer would, where Sessions there may not be
    /// worked with: why they may not be read, or that they may only be.
    pub fn withheld(&self) -> Option<String> {
        self.barred().map_or_else(
            || self.wants(PeerCapability::SessionsOperate),
            |barred| Some(barred.words(&self.named)),
        )
    }

    /// The quiet tag a surface this side works in wears: what matters most of
    /// what it may not do there, and none where its Sessions may be worked
    /// with to no limit.
    pub fn tag(&self) -> Option<String> {
        match self.barred() {
            Some(Barred::Paused) => return Some("paused".to_owned()),
            Some(Barred::SessionsNotAllowed) => return Some("sessions not allowed".to_owned()),
            None => {}
        }
        if !self.allows(PeerCapability::SessionsOperate) {
            return Some("read-only".to_owned());
        }
        self.ceiling().map(|ceiling| match ceiling {
            PostureCeiling::Unknown => "unknown limit".to_owned(),
            known => format!("{} limit", known.wire_name()),
        })
    }

    /// Why what takes `capability` is not offered, where it is not allowed:
    /// what stands in place of a composer, or beside what is disabled.
    pub fn wants(&self, capability: PeerCapability) -> Option<String> {
        (!self.allows(capability)).then(|| self.wanting(capability))
    }

    /// What is said where `capability` is wanting, whatever the Grant last
    /// heard says of it.
    fn wanting(&self, capability: PeerCapability) -> String {
        let named = &self.named;
        match (self.barred(), capability) {
            (Some(Barred::Paused), _) => Barred::Paused.words(named),
            (Some(barred), PeerCapability::SessionsOperate) => barred.words(named),
            (_, PeerCapability::SessionsRead) => Barred::SessionsNotAllowed.words(named),
            (_, PeerCapability::SessionsOperate) => {
                format!("Read-only access on {named} — ask its owner to allow operating sessions")
            }
            (_, PeerCapability::FilesystemRead) => {
                format!("Directory browsing is not allowed on {named}")
            }
            (_, PeerCapability::UsageRead) => {
                format!("Usage metrics are not allowed on {named}")
            }
            (_, PeerCapability::AgentsRemote) => {
                format!("Agents here are not allowed to act on {named}")
            }
            (_, PeerCapability::Unknown) => format!("That is not allowed on {named}"),
        }
    }

    /// Why `posture` may not be chosen there, where it may not: beside the
    /// choice, which stands disabled.
    pub fn caps(&self, posture: &ApprovalPosture) -> Option<String> {
        let ceiling = self.ceiling()?;
        (!ceiling.allows(posture)).then(|| self.capped_at(ceiling))
    }

    fn capped_at(&self, ceiling: PostureCeiling) -> String {
        match ceiling {
            PostureCeiling::Unknown => {
                "Update Shaman here to read this remote's posture limit".to_owned()
            }
            known => format!("Capped at {} by {}", known.wire_name(), self.named),
        }
    }

    /// Why an ACP Provider's mode may not be chosen there, where it may not.
    pub fn refuses_modes(&self) -> Option<String> {
        self.ceiling()
            .map(|_| format!("Requires unrestricted access on {}", self.named))
    }

    /// What keeps this side from sending to a Session running under `posture`
    /// there, where it runs past this side's Posture Ceiling, and what brings
    /// it down.
    pub fn past_ceiling(&self, posture: &ApprovalPosture) -> Option<PastCeiling> {
        self.past(self.ceiling()?, posture)
    }

    fn past(&self, ceiling: PostureCeiling, posture: &ApprovalPosture) -> Option<PastCeiling> {
        let lowered = ceiling.clamped(posture)?;
        let current = posture_plain_words(posture);
        let named = &self.named;
        // A posture of no Provider this build knows is answered as it came,
        // there being none to lower it to.
        let lower = ceiling.allows(&lowered).then(|| LowerPosture {
            label: format!("Lower this session to {}", posture_plain_words(&lowered)),
            posture: lowered,
        });
        let exceeds = match ceiling {
            PostureCeiling::Unknown => {
                format!(
                    "This session's approval posture ({current}) may exceed your limit on {named}."
                )
            }
            known => format!(
                "This session's approval posture ({current}) exceeds your {} limit on {named}.",
                known.wire_name()
            ),
        };
        Some(PastCeiling {
            words: if lower.is_some() {
                format!("{exceeds} Lower it to send prompts.")
            } else {
                exceeds
            },
            lower,
        })
    }

    /// What this side is told where the Remote refused it with `error`,
    /// `held` being the Approval Posture last seen of the Session whose work
    /// it asked for, where it asked for any.
    ///
    /// A refusal for want of a Capability this build knows is said as it
    /// would have been before asking. One past the Posture Ceiling is said so
    /// only where `held` shows it is the Session's posture that is past it: a
    /// Server refuses under the same code a Session still at work under a
    /// posture since lowered, a mode, or a posture chosen, and only its own
    /// message tells which. Anything else is said in the Server's own words
    /// (ADR-0078).
    pub fn refusal(&self, error: &SessionError, held: Option<&ApprovalPosture>) -> String {
        let said = match error.code {
            SessionErrorCode::PeerCapabilityRequired => error
                .required_capability
                .filter(|wanted| *wanted != PeerCapability::Unknown)
                .map(|wanted| self.wanting(wanted)),
            SessionErrorCode::PeerPostureCeilingExceeded => error
                .posture_ceiling
                .filter(|ceiling| *ceiling != PostureCeiling::Unknown)
                .zip(held)
                .and_then(|(ceiling, held)| self.past(ceiling, held))
                .map(|past| past.words),
            _ => None,
        };
        said.unwrap_or_else(|| error.message.clone())
    }
}

/// An Approval Posture said `words`, as one a Posture Ceiling lowered it to.
pub fn capped(words: &str) -> String {
    format!("{words} (capped)")
}

/// What explains a Subagent's capped posture, `owner` being whose Posture
/// Ceiling lowered it: the Remote it works on, or, on that Server itself, the
/// Peer it works for.
pub fn capped_by(owner: &str) -> String {
    format!("Capped by {owner}'s posture limit")
}
