//! What a Remote lets this side do there, in the words every Client says it
//! in: the quiet tag a working surface wears, why something is not offered
//! before it is asked, how a Session running above this side's Posture Ceiling
//! is brought down to it, and what a Server's refusal says once it was asked
//! all the same (ADR-0106, ADR-0107).
//!
//! The words are kept here once, so the TUI, the desktop app and the phone say
//! the same things. A [`RemoteAccess`] holds what the Client calls the Remote
//! mid-sentence, and none of its sentences leads with that; one of the
//! Client's own that does has [`RemoteAccess::leading`]. Every method that
//! answers a sentence for something not allowed is named `why_…`, and answers
//! none where it is allowed; the rest answer what is so.
//!
//! Whether something is allowed at all takes no words: it is asked here where
//! a [`RemoteAccess`] is at hand, and otherwise of the
//! [`PeerGrant`](shaman_protocol::PeerGrant) itself, which answers alike and
//! names no Remote.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock},
};

use shaman_protocol::{
    AgentSelection, ApprovalPosture, ModelDescriptor, ModelOptionDescriptor, ModelOptionRole,
    Origin, PeerCapability, PeerGrant, PeerRefusal, PostureCeiling, Remote, SessionErrorCode,
};

use crate::{model_picker::posture_plain_words, remotes::RemoteRenames};

#[cfg(test)]
mod tests;

/// What a Remote is called mid-sentence by a Client that names none.
const THE_SERVER: &str = "the server";

/// What one Remote lets this side do there, as it last said, under what the
/// Client calls it. A Remote that says nothing of it, being older than Grants,
/// limits nothing, as this side's own Server does not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteAccess {
    named: String,
    grant: Option<PeerGrant>,
}

/// What limits nothing: this side's own Server, and a Remote nothing is known
/// of.
static UNLIMITED: LazyLock<RemoteAccess> = LazyLock::new(|| RemoteAccess::unnamed(None));

/// What every paired Remote lets this side do there, settled once and handed
/// to each part that keeps to it: a copy is the same one, not another.
#[derive(Clone, Debug, Default)]
pub struct KnownAccess(Arc<HashMap<Origin, RemoteAccess>>);

/// What moved between one [`KnownAccess`] and the next, for the parts that
/// hold something of a Remote only while it allows it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AccessMoved {
    /// The Remotes that allow other than they did, in any way.
    pub remotes: Vec<Origin>,
    /// The Remotes whose Sessions may be read no longer.
    pub unreadable: Vec<Origin>,
    /// The Remotes whose Sessions may be read again.
    pub readable: Vec<Origin>,
    /// Whether the Sessions of some Remote may be worked with again.
    pub operable: bool,
    /// Whether those of some Remote may be worked with no longer.
    pub inoperable: bool,
}

/// Why a Remote lets this side read none of its Sessions, though it answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Barred {
    /// It lets this side do nothing at all until its owner resumes it.
    Paused,
    /// It allows something, and not reading its Sessions.
    SessionsNotAllowed,
}

/// A Session running under an Approval Posture above this side's Posture
/// Ceiling, so that nothing may be sent to it until it is brought down.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AboveCeiling {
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

/// The Approval Posture a Session begun with none chosen would run under.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LandingPosture {
    pub posture: ApprovalPosture,
    /// Whether the Posture Ceiling lowered it from the Server's Setting.
    pub capped: bool,
    /// What the Landing's footer says: "Accept edits", and "Accept edits
    /// (capped)" where it was lowered.
    pub words: String,
}

impl KnownAccess {
    /// What each of `remotes` allows, as their listing says.
    pub fn of(remotes: &[Remote]) -> Self {
        Self::refusing(remotes, &HashSet::new())
    }

    /// What each of `remotes` allows, those in `refused` having refused their
    /// Sessions to be read whatever their listing says.
    pub(crate) fn refusing(remotes: &[Remote], refused: &HashSet<Origin>) -> Self {
        let settled = remotes.iter().map(|remote| {
            let origin = Origin::Remote(remote.name.clone());
            let access = RemoteAccess::of(remote);
            let access = if refused.contains(&origin) {
                access.without_reading()
            } else {
                access
            };
            (origin, access)
        });
        Self(Arc::new(settled.collect()))
    }

    /// What `origin` lets this side do there.
    pub fn on(&self, origin: &Origin) -> &RemoteAccess {
        self.0.get(origin).unwrap_or_else(|| &UNLIMITED)
    }

    /// What `origin` lets this side do there, for saying what it refused: a
    /// Remote nothing is known of is still called by its name.
    pub fn naming(&self, origin: &Origin) -> RemoteAccess {
        self.0
            .get(origin)
            .cloned()
            .unwrap_or_else(|| RemoteAccess::new(origin.remote_name().unwrap_or(THE_SERVER), None))
    }

    /// The same under the names `renames` gives, each in front of a Remote
    /// removed whose name it takes.
    pub(crate) fn renamed(&self, renames: &RemoteRenames) -> Self {
        let mut known = HashMap::clone(&self.0);
        known.retain(|origin, _| renames.renamed_origin(origin).is_none());
        known.extend(self.0.iter().filter_map(|(origin, access)| {
            let origin = renames.renamed_origin(origin)?;
            let named = origin.remote_name()?.to_owned();
            Some((origin, RemoteAccess::new(named, access.grant.clone())))
        }));
        Self(Arc::new(known))
    }

    /// What moved since `before`, of the Remotes still listed.
    pub(crate) fn moved_since(&self, before: &Self) -> AccessMoved {
        let mut moved = AccessMoved::default();
        for (origin, now) in self.0.iter() {
            let was = before.on(origin);
            if was.grant != now.grant {
                moved.remotes.push(origin.clone());
            }
            match (was.reads(), now.reads()) {
                (true, false) => moved.unreadable.push(origin.clone()),
                (false, true) => moved.readable.push(origin.clone()),
                _ => {}
            }
            moved.operable |= now.operates() && !was.operates();
            moved.inoperable |= was.operates() && !now.operates();
        }
        moved
    }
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

    /// The quiet tag a surface of the Remote's wears.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Paused => "paused",
            Self::SessionsNotAllowed => "sessions not allowed",
        }
    }

    /// Why none of the Sessions of the Remote called `named` can be read.
    fn why(self, named: &str) -> String {
        match self {
            Self::Paused => {
                format!("Access to {named} is paused. Its owner can resume it there.")
            }
            Self::SessionsNotAllowed => {
                format!("Reading sessions is not allowed on {named}. Its owner can allow it there.")
            }
        }
    }
}

impl AboveCeiling {
    /// How a Session running under `posture` on the Remote called `named` is
    /// above `ceiling`, where it is.
    fn judged(ceiling: PostureCeiling, posture: &ApprovalPosture, named: &str) -> Option<Self> {
        let lowered = ceiling.clamped(posture)?;
        let current = posture_plain_words(posture);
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
        Some(Self {
            words: if lower.is_some() {
                format!("{exceeds} Lower it to send prompts.")
            } else {
                exceeds
            },
            lower,
        })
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

    /// What a Remote lets this side do there, where the Client holds that one
    /// alone and so names none: its sentences say "the server".
    pub fn unnamed(grant: Option<PeerGrant>) -> Self {
        Self::new(THE_SERVER, grant)
    }

    /// What `remote` lets this side do there, called by its name.
    pub fn of(remote: &Remote) -> Self {
        Self::new(remote.name.clone(), remote.grant())
    }

    /// What the Client calls the Remote mid-sentence.
    pub fn named(&self) -> &str {
        &self.named
    }

    /// What the Client calls the Remote where a sentence leads with it.
    pub fn leading(&self) -> &str {
        if self.named == THE_SERVER {
            "The server"
        } else {
            &self.named
        }
    }

    /// The same, but that its Sessions may not be read.
    fn without_reading(self) -> Self {
        let held = self
            .grant
            .unwrap_or_else(|| PeerGrant::new(PeerCapability::ALL, PostureCeiling::Unrestricted));
        let grant = PeerGrant::new(
            held.capabilities()
                .iter()
                .copied()
                .filter(|capability| *capability != PeerCapability::SessionsRead),
            held.posture_ceiling(),
        );
        Self::new(self.named, Some(grant))
    }

    /// Whether the Remote, as it last said, allows what takes `capability`.
    /// Missing support or missing consent for [`PeerCapability::NetworkRead`]
    /// always stays private.
    pub fn allows(&self, capability: PeerCapability) -> bool {
        match &self.grant {
            Some(grant) => grant.allows(capability),
            None => capability != PeerCapability::NetworkRead,
        }
    }

    /// Whether the Remote has granted `network:read` to this machine.
    pub fn reads_network(&self) -> bool {
        self.allows(PeerCapability::NetworkRead)
    }

    /// Whether its Sessions may be read.
    pub fn reads(&self) -> bool {
        self.grant.as_ref().is_none_or(PeerGrant::reads)
    }

    /// Whether its Sessions may be worked with: read, and acted on.
    pub fn operates(&self) -> bool {
        self.grant.as_ref().is_none_or(PeerGrant::operates)
    }

    /// Which way its Sessions are kept from being read, where they are: what
    /// the row they give way to is marked by.
    pub fn barred(&self) -> Option<Barred> {
        let grant = self.grant.as_ref().filter(|grant| !grant.reads())?;
        Some(if grant.capabilities().is_empty() {
            Barred::Paused
        } else {
            Barred::SessionsNotAllowed
        })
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

    /// The quiet tag a surface this side works in wears: what matters most of
    /// what it may not do there, and none where its Sessions may be worked
    /// with to no limit.
    pub fn tag(&self) -> Option<String> {
        if let Some(barred) = self.barred() {
            return Some(barred.tag().to_owned());
        }
        if !self.operates() {
            return Some("read-only".to_owned());
        }
        self.ceiling().map(|ceiling| match ceiling {
            PostureCeiling::Unknown => "unknown limit".to_owned(),
            known => format!("{} limit", known.wire_name()),
        })
    }

    /// Why its Sessions cannot be read, where they cannot: what stands where
    /// they would.
    pub fn why_unreadable(&self) -> Option<String> {
        self.barred().map(|barred| barred.why(&self.named))
    }

    /// Why a Transcript already open is kept up to date no more, where its
    /// Sessions can no longer be read: said over it, as it stands as it was
    /// last read.
    pub fn why_stale(&self) -> Option<String> {
        let named = &self.named;
        self.barred().map(|barred| match barred {
            Barred::Paused => format!(
                "Access to {named} is paused, so this session is no longer kept up to date here"
            ),
            Barred::SessionsNotAllowed => format!(
                "Reading sessions is no longer allowed on {named}, so this one is not kept up to \
                 date here"
            ),
        })
    }

    /// Why its Sessions may not be worked with, where they may not: that they
    /// cannot be read, or can only be. It stands in a composer's place.
    pub fn why_not_operated(&self) -> Option<String> {
        self.why_unreadable()
            .or_else(|| self.why_not_allowed(PeerCapability::SessionsOperate))
    }

    /// Why what takes `capability` is not offered, where it is not allowed:
    /// said beside what is disabled.
    pub fn why_not_allowed(&self, capability: PeerCapability) -> Option<String> {
        (!self.allows(capability)).then(|| self.denial(capability))
    }

    /// Why `posture` may not be chosen there, where it may not: said beside
    /// the choice, which stands disabled.
    pub fn why_posture_not_allowed(&self, posture: &ApprovalPosture) -> Option<String> {
        let ceiling = self.ceiling()?;
        (!ceiling.allows(posture)).then(|| self.capped_at(ceiling))
    }

    /// Why what its Setting gives a Provider may not be followed there, where
    /// it may not: `setting` is past this side's Posture Ceiling, or is not
    /// known here, and so may be.
    pub fn why_setting_not_allowed(&self, setting: Option<&ApprovalPosture>) -> Option<String> {
        if let Some(setting) = setting {
            return self.why_posture_not_allowed(setting);
        }
        Some(match self.ceiling()? {
            PostureCeiling::Unknown => self.capped_at(PostureCeiling::Unknown),
            _ => format!("Not known to be within {}'s limit", self.named),
        })
    }

    /// What is said of a choice `ceiling` keeps from being made.
    fn capped_at(&self, ceiling: PostureCeiling) -> String {
        match ceiling {
            PostureCeiling::Unknown => {
                "Update Shaman here to read this remote's posture limit".to_owned()
            }
            known => format!("Capped at {} by {}", known.wire_name(), self.named),
        }
    }

    /// Why an ACP Provider's mode may not be chosen there, where it may not.
    pub fn why_modes_not_allowed(&self) -> Option<String> {
        self.ceiling()
            .map(|_| format!("Requires unrestricted access on {}", self.named))
    }

    /// Why `option` may not be chosen there, where it may not: a mode, whose
    /// every value may relax what a Provider asks for.
    pub fn why_option_not_allowed(&self, option: &ModelOptionDescriptor) -> Option<String> {
        (option.role == ModelOptionRole::Mode)
            .then(|| self.why_modes_not_allowed())
            .flatten()
    }

    /// `selection` of `model`, naming no mode where none may be chosen there:
    /// one its Server's user chose would have the whole of it refused.
    pub fn without_refused_modes(
        &self,
        mut selection: AgentSelection,
        model: &ModelDescriptor,
    ) -> AgentSelection {
        selection.options.retain(|chosen| {
            !model.options.iter().any(|option| {
                option.id == chosen.id && self.why_option_not_allowed(option).is_some()
            })
        });
        selection
    }

    /// What keeps this side from sending to a Session running under `posture`
    /// there, where that is above this side's Posture Ceiling, and what brings
    /// it down.
    pub fn above_ceiling(&self, posture: &ApprovalPosture) -> Option<AboveCeiling> {
        AboveCeiling::judged(self.ceiling()?, posture, &self.named)
    }

    /// What a Session begun there with no posture chosen would run under,
    /// `setting` being what the Server's Setting gives its Provider: that, or
    /// what the Posture Ceiling holds it to, as the Server does. One this build
    /// cannot read is left as it is, being the Server's to judge.
    pub fn landing_posture(&self, setting: &ApprovalPosture) -> LandingPosture {
        let lowered = self
            .ceiling()
            .and_then(|ceiling| ceiling.clamped(setting))
            .filter(|lowered| lowered != setting);
        match lowered {
            Some(posture) => LandingPosture {
                words: capped_posture_words(&posture),
                posture,
                capped: true,
            },
            None => LandingPosture {
                words: posture_plain_words(setting),
                posture: setting.clone(),
                capped: false,
            },
        }
    }

    /// What this side is told where the Remote refused it so, `held` being the
    /// Approval Posture last seen of the Session whose work it asked for, where
    /// it asked for any.
    ///
    /// A refusal for want of a Capability this build knows is said as it
    /// would have been before asking. One for the Posture Ceiling is said as
    /// the Session's being above it only where `held` shows it is: a Server
    /// refuses under the same code a Session still at work under a posture
    /// since lowered, a mode, or a posture chosen, and only its own message
    /// tells which. Anything else is said in the Server's own words (ADR-0078).
    pub fn refusal(&self, refused: &PeerRefusal, held: Option<&ApprovalPosture>) -> String {
        let said = match refused.code {
            SessionErrorCode::PeerCapabilityRequired => refused
                .required
                .filter(|required| *required != PeerCapability::Unknown)
                .map(|required| self.denial(required)),
            SessionErrorCode::PeerPostureCeilingExceeded => refused
                .posture_ceiling
                .filter(|ceiling| *ceiling != PostureCeiling::Unknown)
                .zip(held)
                .and_then(|(ceiling, held)| AboveCeiling::judged(ceiling, held, &self.named))
                .map(|above| above.words),
            _ => None,
        };
        said.unwrap_or_else(|| refused.message.clone())
    }

    /// What is said of `capability` not being allowed, whatever the Grant last
    /// heard says of it, as a refusal may come before the Grant that made it.
    fn denial(&self, capability: PeerCapability) -> String {
        let named = &self.named;
        match (self.barred(), capability) {
            (Some(Barred::Paused), _) => Barred::Paused.why(named),
            (Some(barred), PeerCapability::SessionsOperate) => barred.why(named),
            (_, PeerCapability::SessionsRead) => Barred::SessionsNotAllowed.why(named),
            (_, PeerCapability::SessionsOperate) => {
                format!("Read-only access on {named} — ask its owner to allow operating sessions")
            }
            (_, PeerCapability::FilesystemRead) => {
                format!("Directory browsing is not allowed on {named}")
            }
            (_, PeerCapability::UsageRead) => {
                format!("Usage metrics are not allowed on {named}")
            }
            (_, PeerCapability::ForgeRead) => {
                format!("Reading GitHub is not allowed on {named}")
            }
            (_, PeerCapability::ForgeWrite) => {
                format!("Changing GitHub is not allowed on {named}")
            }
            (_, PeerCapability::NetworkRead) => {
                format!("Reading network observations is not allowed on {named}")
            }
            (_, PeerCapability::AgentsRemote) => {
                format!("Agents here are not allowed to act on {named}")
            }
            (_, PeerCapability::Unknown) => format!("That is not allowed on {named}"),
        }
    }
}

/// `posture` in plain words, as one a Posture Ceiling lowered a Session or a
/// Subagent to: "Accept edits (capped)".
pub fn capped_posture_words(posture: &ApprovalPosture) -> String {
    format!("{} (capped)", posture_plain_words(posture))
}

/// What explains a Subagent's capped posture, `owner` being whose Posture
/// Ceiling lowered it: the Remote it works on, or, on that Server itself, the
/// Peer it works for.
pub fn subagent_capped_tooltip(owner: &str) -> String {
    format!("Capped by {owner}'s posture limit")
}
