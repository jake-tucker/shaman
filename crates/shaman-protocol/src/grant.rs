//! What a Serving Server lets one of its Peers do: the [`PeerGrant`] it holds
//! for each, of [`PeerCapability`]s and a [`PostureCeiling`], and the
//! [`PeerGrantPreset`]s a user picks one by (ADR-0106, ADR-0107).
//!
//! On the wire a Grant is always its two parts side by side, `capabilities`
//! and `posture_ceiling`, each left out by a Server older than Grants, which
//! limits its Peers in nothing: a [`StatedGrant`], flattened into whatever
//! states one. What a Server refuses for want of one is a [`PeerRefusal`].

use serde::{Deserialize, Deserializer, Serialize};

use crate::{SessionError, SessionErrorCode};

/// One thing a Peer may be allowed to do on a Serving Server.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
pub enum PeerCapability {
    /// Reading and following Sessions, and the Models, Skills, Workspaces and
    /// Attachments they name.
    #[serde(rename = "sessions:read")]
    SessionsRead,
    /// Beginning, prompting, interrupting and changing Sessions, answering
    /// their Approvals and Questionnaires among it.
    #[serde(rename = "sessions:operate")]
    SessionsOperate,
    /// Listing the Server's directories.
    #[serde(rename = "filesystem:read")]
    FilesystemRead,
    /// Reading Usage Metrics and Insights.
    #[serde(rename = "usage:read")]
    UsageRead,
    /// Reading what the Server's Forge Hosts and Issue Trackers hold, with its
    /// own sign-in: issues, pull requests, their checks, logs and statuses,
    /// the images they show, and the Saved Views kept there (ADR-0114).
    #[serde(rename = "forge:read")]
    ForgeRead,
    /// Changing what they hold as the Server's user: filing, editing,
    /// commenting on, reacting to, reviewing and merging, the Saved Views kept
    /// there, and pushing and opening pull requests (ADR-0114).
    #[serde(rename = "forge:write")]
    ForgeWrite,
    /// Reading this Server's permitted network observations, separate from
    /// per-pairing connection disclosure (Spec #1276 Phase 3, #1290).
    #[serde(rename = "network:read")]
    NetworkRead,
    /// Having Agents on the Peer act on the Server: its Sidekicks' acts, and
    /// the remote brokered Subagents it spawns there.
    #[serde(rename = "agents:remote")]
    AgentsRemote,
    /// One this build does not know, from a side newer than it. No Grant
    /// holds it.
    #[serde(other, rename = "unknown")]
    Unknown,
}

impl PeerCapability {
    /// Every Capability this build knows.
    pub const ALL: [Self; 8] = [
        Self::SessionsRead,
        Self::SessionsOperate,
        Self::FilesystemRead,
        Self::UsageRead,
        Self::ForgeRead,
        Self::ForgeWrite,
        Self::NetworkRead,
        Self::AgentsRemote,
    ];

    /// The name it travels under, as a user types it.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::SessionsRead => "sessions:read",
            Self::SessionsOperate => "sessions:operate",
            Self::FilesystemRead => "filesystem:read",
            Self::UsageRead => "usage:read",
            Self::ForgeRead => "forge:read",
            Self::ForgeWrite => "forge:write",
            Self::NetworkRead => "network:read",
            Self::AgentsRemote => "agents:remote",
            Self::Unknown => "unknown",
        }
    }

    /// What a Peer that does not hold it is told, in a Server's refusal of
    /// what it asked.
    pub const fn refusal(self) -> &'static str {
        match self {
            Self::SessionsRead => {
                "Reading sessions is not allowed on that server. Its owner can allow it there."
            }
            Self::SessionsOperate => {
                "Operating sessions is not allowed on that server. Its owner can allow it there."
            }
            Self::FilesystemRead => {
                "Directory browsing is not allowed on that server. Its owner can allow it there."
            }
            Self::UsageRead => {
                "Usage metrics are not allowed on that server. Its owner can allow them there."
            }
            Self::ForgeRead => {
                "Reading GitHub is not allowed on that server. Its owner can allow it there."
            }
            Self::ForgeWrite => {
                "Changing GitHub is not allowed on that server. Its owner can allow it there."
            }
            Self::NetworkRead => {
                "Reading network observations is not allowed on that server. Its owner can allow \
                 it there."
            }
            Self::AgentsRemote => {
                "Agents here are not allowed to act on that server. Its owner can allow it there."
            }
            Self::Unknown => "That is not allowed on that server. Its owner can allow it there.",
        }
    }

    /// The Capability that goes by `name`, where one does.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|capability| capability.wire_name() == name)
    }
}

/// How far a Peer may have an Agent on a Serving Server run on its own: the
/// highest Approval Posture its work there takes, from asking for everything
/// to running unrestricted.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PostureCeiling {
    Ask,
    Routine,
    Contained,
    Unrestricted,
    /// One this build does not know, from a side newer than it: a limit, of
    /// which nothing more is known.
    #[serde(other)]
    Unknown,
}

impl PostureCeiling {
    /// Every ceiling this build knows, the lowest first.
    pub const ALL: [Self; 4] = [
        Self::Ask,
        Self::Routine,
        Self::Contained,
        Self::Unrestricted,
    ];

    /// The name it travels under, as a user types it.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Routine => "routine",
            Self::Contained => "contained",
            Self::Unrestricted => "unrestricted",
            Self::Unknown => "unknown",
        }
    }

    /// The ceiling that goes by `name`, where one does.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|ceiling| ceiling.wire_name() == name)
    }
}

/// What one Peer may do on a Serving Server: the Capabilities it holds, and
/// how far its work there may run on its own. One holding no Capability is
/// paused: its Pairing stands, and it may do nothing until it is given some.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PeerGrant {
    /// Each once, in the order of [`PeerCapability::ALL`], and none unknown.
    #[serde(deserialize_with = "known_capabilities")]
    capabilities: Vec<PeerCapability>,
    posture_ceiling: PostureCeiling,
}

impl PeerGrant {
    /// The Grant of `capabilities`, however they are ordered or repeated, up
    /// to `posture_ceiling`.
    pub fn new(
        capabilities: impl IntoIterator<Item = PeerCapability>,
        posture_ceiling: PostureCeiling,
    ) -> Self {
        let given = capabilities.into_iter().collect::<Vec<_>>();
        Self {
            capabilities: PeerCapability::ALL
                .into_iter()
                .filter(|capability| given.contains(capability))
                .collect(),
            posture_ceiling,
        }
    }

    pub fn capabilities(&self) -> &[PeerCapability] {
        &self.capabilities
    }

    pub const fn posture_ceiling(&self) -> PostureCeiling {
        self.posture_ceiling
    }

    /// Whether the Peer holding it may do what `capability` allows.
    pub fn allows(&self, capability: PeerCapability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// Whether the Peer holding it is paused (holds no Capabilities).
    pub fn is_paused(&self) -> bool {
        self.capabilities.is_empty()
    }

    /// Whether the Peer holding it may read Sessions.
    pub fn reads(&self) -> bool {
        self.allows(PeerCapability::SessionsRead)
    }

    /// Whether the Peer holding it may read this Server's permitted network
    /// observations. A paused Peer holds no Capabilities and cannot read.
    pub fn reads_network(&self) -> bool {
        self.allows(PeerCapability::NetworkRead)
    }

    /// Whether the Peer holding it may work with Sessions: read them, and
    /// act on them.
    pub fn operates(&self) -> bool {
        self.reads() && self.allows(PeerCapability::SessionsOperate)
    }

    /// The ordinary-access Preset whose Capabilities these match, whatever the
    /// ceiling. Upgraded Operate and Full Grants (and unreviewed defaults)
    /// without `network:read` still read as Operate or Full rather than
    /// degrading to Custom, while Observe continues to exclude `network:read`.
    pub fn preset(&self) -> Option<PeerGrantPreset> {
        fn ordinary(capabilities: &[PeerCapability]) -> impl Iterator<Item = PeerCapability> + '_ {
            capabilities
                .iter()
                .copied()
                .filter(|capability| *capability != PeerCapability::NetworkRead)
        }
        PeerGrantPreset::ALL.into_iter().find(|preset| {
            ordinary(preset.capabilities()).eq(ordinary(&self.capabilities))
                && (preset.capabilities().contains(&PeerCapability::NetworkRead)
                    || !self.allows(PeerCapability::NetworkRead))
        })
    }

    /// The Grant in a few words, as every surface showing one says it: the
    /// Preset it matches and how far its work may run, or that the Peer is
    /// paused.
    pub fn summary(&self) -> String {
        if self.capabilities.is_empty() {
            return "Paused".to_owned();
        }
        let preset = self.preset();
        let named = preset.map_or("Custom", PeerGrantPreset::label);
        match self.posture_ceiling {
            PostureCeiling::Unrestricted if preset == Some(PeerGrantPreset::Full) => {
                named.to_owned()
            }
            PostureCeiling::Unknown => format!("{named} · unknown limit"),
            ceiling => format!("{named} · {}", ceiling.wire_name()),
        }
    }
}

/// A Grant a user picks by name. It stands for the Capabilities and ceiling
/// it gives as it is picked and is stored as those, never by its name, so a
/// Capability added later widens no Peer already enrolled.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PeerGrantPreset {
    /// Reads Sessions, and does nothing to them.
    Observe,
    /// Works with Sessions as a user does, without Agents acting on their own.
    Operate,
    /// Everything there is to allow.
    Full,
}

impl PeerGrantPreset {
    pub const ALL: [Self; 3] = [Self::Observe, Self::Operate, Self::Full];

    /// The Capabilities it gives when explicitly reviewed and applied.
    pub const fn capabilities(self) -> &'static [PeerCapability] {
        match self {
            Self::Observe => &[PeerCapability::SessionsRead],
            Self::Operate => &[
                PeerCapability::SessionsRead,
                PeerCapability::SessionsOperate,
                PeerCapability::FilesystemRead,
                PeerCapability::UsageRead,
                PeerCapability::ForgeRead,
                PeerCapability::ForgeWrite,
                PeerCapability::NetworkRead,
            ],
            Self::Full => &PeerCapability::ALL,
        }
    }

    /// How far it lets a Peer's work run on its own.
    pub const fn posture_ceiling(self) -> PostureCeiling {
        match self {
            Self::Observe => PostureCeiling::Ask,
            Self::Operate => PostureCeiling::Routine,
            Self::Full => PostureCeiling::Unrestricted,
        }
    }

    /// The Grant it stands for when explicitly reviewed and applied.
    pub fn grant(self) -> PeerGrant {
        PeerGrant::new(self.capabilities().iter().copied(), self.posture_ceiling())
    }

    /// The Grant it stands for in an unreviewed, legacy, or unattended flow:
    /// derived from [`Self::capabilities`] excluding
    /// [`PeerCapability::NetworkRead`] so network visibility is never granted
    /// implicitly (Spec #1276 Phase 3, #1274, #1290).
    pub fn unreviewed_grant(self) -> PeerGrant {
        PeerGrant::new(
            self.capabilities()
                .iter()
                .copied()
                .filter(|capability| *capability != PeerCapability::NetworkRead),
            self.posture_ceiling(),
        )
    }

    /// Its name, as a user reads it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Observe => "Observe",
            Self::Operate => "Operate",
            Self::Full => "Full",
        }
    }

    /// Its name, as a user types it.
    pub const fn typed_name(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Operate => "operate",
            Self::Full => "full",
        }
    }

    /// The Preset that goes by `name`, whatever its case, where one does.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|preset| preset.typed_name().eq_ignore_ascii_case(name))
    }
}

/// A Grant as the wire carries it: its two parts, side by side with whatever
/// else says one, each left out where nothing is said of it. As an answer says
/// it, what is left out limits nothing; as a request asks for one, it leaves
/// that part to whoever is asked.
///
/// A Capability this build does not know is read as one, for a request naming
/// it to be refused, and is passed over by [`Self::grant`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StatedGrant {
    /// The Capabilities held; none of them by a Peer that is paused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<PeerCapability>>,
    /// How far work may run on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posture_ceiling: Option<PostureCeiling>,
}

impl StatedGrant {
    /// The Grant stated, or `None` where neither part is, by a Server older
    /// than Grants. A part left out beside the other limits nothing of
    /// ordinary access, but never implicitly grants
    /// [`PeerCapability::NetworkRead`].
    pub fn grant(&self) -> Option<PeerGrant> {
        if self.capabilities.is_none() && self.posture_ceiling.is_none() {
            return None;
        }
        let unreviewed_full = PeerGrantPreset::Full.unreviewed_grant();
        Some(PeerGrant::new(
            self.capabilities
                .as_deref()
                .unwrap_or(unreviewed_full.capabilities())
                .iter()
                .copied(),
            self.posture_ceiling.unwrap_or(PostureCeiling::Unrestricted),
        ))
    }
}

impl StatedGrant {
    /// The Grant stated by a Server speaking `version` of the Pairing wire, as
    /// [`Self::grant`] reads it. One older than
    /// [`FORGE_CAPABILITIES_SINCE`](crate::FORGE_CAPABILITIES_SINCE) knows no
    /// Capability of GitHub, and serves none of what they allow either: its
    /// Grant is read as holding `forge:read` where it lets Sessions be read and
    /// `forge:write` where it lets them be operated, as that work went before,
    /// so that what it lacks is told as its Shaman being older than this side,
    /// to be updated there, and never as its owner having withheld it.
    pub fn grant_spoken_at(&self, version: u32) -> Option<PeerGrant> {
        let grant = self.grant()?;
        if version >= crate::FORGE_CAPABILITIES_SINCE {
            return Some(grant);
        }
        let ceiling = grant.posture_ceiling();
        let mut capabilities = grant.capabilities().to_vec();
        if grant.allows(PeerCapability::SessionsRead) {
            capabilities.push(PeerCapability::ForgeRead);
        }
        if grant.allows(PeerCapability::SessionsOperate) {
            capabilities.push(PeerCapability::ForgeWrite);
        }
        Some(PeerGrant::new(capabilities, ceiling))
    }
}

impl From<PeerGrant> for StatedGrant {
    fn from(grant: PeerGrant) -> Self {
        Self {
            capabilities: Some(grant.capabilities),
            posture_ceiling: Some(grant.posture_ceiling),
        }
    }
}

/// What to change of an enrolled Peer's Grant, the rest of it staying as it
/// is: whole, or not at all. Capabilities given take the place of those held,
/// none of them pausing the Peer. Those to add or remove change whichever it
/// holds as the Server makes the edit, so one made meanwhile by another hand
/// stands; they are refused beside Capabilities given.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UpdatePeerRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    #[serde(flatten)]
    pub grant: StatedGrant,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_capabilities: Vec<PeerCapability>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_capabilities: Vec<PeerCapability>,
}

impl UpdatePeerRequest {
    /// Has the Peer hold `capabilities`, its work running as far as it did.
    pub fn holding(capabilities: impl IntoIterator<Item = PeerCapability>) -> Self {
        Self {
            grant: StatedGrant {
                capabilities: Some(capabilities.into_iter().collect()),
                posture_ceiling: None,
            },
            ..Self::default()
        }
    }

    /// Has the Peer's work run on its own up to `posture_ceiling`, the Peer
    /// holding what it held.
    pub fn reaching(posture_ceiling: PostureCeiling) -> Self {
        Self {
            grant: StatedGrant {
                capabilities: None,
                posture_ceiling: Some(posture_ceiling),
            },
            ..Self::default()
        }
    }
}

/// What a Server refused this side for what it may not do there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeerRefusal {
    pub code: SessionErrorCode,
    /// Why, in the Server's own words.
    pub message: String,
    /// The Capability wanting, where the Server named one this build knows.
    pub required: Option<PeerCapability>,
    /// How far this side's work may run on its own there, where it was
    /// refused for asking past it.
    pub posture_ceiling: Option<PostureCeiling>,
}

impl SessionErrorCode {
    /// Whether a Server refuses a Peer under it for what the Peer may not do
    /// there.
    pub const fn is_peer_refusal(self) -> bool {
        matches!(
            self,
            Self::PeerCapabilityRequired | Self::PeerPostureCeilingExceeded
        )
    }
}

impl SessionError {
    /// The refusal it is, where the Server refused this side for what it may
    /// not do there. The Pairing stands and the Server answers, so it is worth
    /// asking again once the Server allows it, and not before.
    pub fn peer_refusal(&self) -> Option<PeerRefusal> {
        self.code.is_peer_refusal().then(|| PeerRefusal {
            code: self.code,
            message: self.message.clone(),
            required: self.required_capability,
            posture_ceiling: self.posture_ceiling,
        })
    }
}

/// What a Client waits for a Remote to allow, having been refused by it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AwaitAllowedQuery {
    /// The Capability it was refused for want of, where the Remote named one
    /// this build knows.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_capability"
    )]
    pub wanted: Option<PeerCapability>,
}

/// Capabilities read off the wire, passing over each this build does not know.
fn known_capabilities<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<PeerCapability>, D::Error> {
    let mut capabilities = Vec::<PeerCapability>::deserialize(deserializer)?;
    capabilities.retain(|capability| *capability != PeerCapability::Unknown);
    Ok(capabilities)
}

/// [`known_capabilities`], where any are stated at all.
pub(crate) fn known_capabilities_if_stated<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<PeerCapability>>, D::Error> {
    let mut capabilities = Option::<Vec<PeerCapability>>::deserialize(deserializer)?;
    if let Some(capabilities) = &mut capabilities {
        capabilities.retain(|capability| *capability != PeerCapability::Unknown);
    }
    Ok(capabilities)
}

/// A [`PeerCapability`] this build knows, and `None` where a newer Server
/// named one it does not.
pub(crate) fn known_capability<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PeerCapability>, D::Error> {
    Ok(Option::<PeerCapability>::deserialize(deserializer)?
        .filter(|capability| *capability != PeerCapability::Unknown))
}

#[cfg(test)]
mod tests {
    use super::*;
    use PeerCapability::{AgentsRemote, FilesystemRead, SessionsOperate, SessionsRead, UsageRead};

    #[test]
    fn a_grant_is_summed_up_by_its_preset_and_its_ceiling() {
        let summary = |preset: PeerGrantPreset, ceiling| {
            PeerGrant::new(preset.capabilities().iter().copied(), ceiling).summary()
        };
        use PeerGrantPreset::{Full, Observe, Operate};
        use PostureCeiling::{Ask, Contained, Routine, Unknown, Unrestricted};

        for (said, expected) in [
            (summary(Full, Unrestricted), "Full"),
            (summary(Full, Contained), "Full · contained"),
            (summary(Full, Ask), "Full · ask"),
            (summary(Full, Unknown), "Full · unknown limit"),
            (summary(Operate, Routine), "Operate · routine"),
            (summary(Operate, Unrestricted), "Operate · unrestricted"),
            (summary(Operate, Unknown), "Operate · unknown limit"),
            (summary(Observe, Ask), "Observe · ask"),
            (
                PeerGrant::new([SessionsRead, UsageRead], Routine).summary(),
                "Custom · routine",
            ),
            (
                PeerGrant::new([SessionsRead, AgentsRemote], Unrestricted).summary(),
                "Custom · unrestricted",
            ),
            (
                PeerGrant::new([UsageRead], Unknown).summary(),
                "Custom · unknown limit",
            ),
            (PeerGrant::new([], Routine).summary(), "Paused"),
            (PeerGrant::new([], Unknown).summary(), "Paused"),
        ] {
            assert_eq!(said, expected);
        }
    }

    #[test]
    fn each_preset_stands_for_the_capabilities_and_ceiling_it_is_known_by() {
        for (preset, capabilities, ceiling) in [
            (
                PeerGrantPreset::Observe,
                serde_json::json!(["sessions:read"]),
                "ask",
            ),
            (
                PeerGrantPreset::Operate,
                serde_json::json!([
                    "sessions:read",
                    "sessions:operate",
                    "filesystem:read",
                    "usage:read",
                    "forge:read",
                    "forge:write",
                    "network:read"
                ]),
                "routine",
            ),
            (
                PeerGrantPreset::Full,
                serde_json::json!([
                    "sessions:read",
                    "sessions:operate",
                    "filesystem:read",
                    "usage:read",
                    "forge:read",
                    "forge:write",
                    "network:read",
                    "agents:remote"
                ]),
                "unrestricted",
            ),
        ] {
            assert_eq!(
                serde_json::to_value(preset.grant()).unwrap(),
                serde_json::json!({
                    "capabilities": capabilities,
                    "posture_ceiling": ceiling,
                })
            );
            assert_eq!(preset.grant().preset(), Some(preset));
        }
    }

    #[test]
    fn unreviewed_presets_exclude_network_read_and_paused_cannot_read() {
        for preset in PeerGrantPreset::ALL {
            let unreviewed = preset.unreviewed_grant();
            assert!(!unreviewed.allows(PeerCapability::NetworkRead));
            assert!(!unreviewed.reads_network());
            assert_eq!(unreviewed.posture_ceiling(), preset.posture_ceiling());
        }
        assert!(!PeerGrantPreset::Observe.grant().reads_network());
        assert!(PeerGrantPreset::Operate.grant().reads_network());
        assert!(PeerGrantPreset::Full.grant().reads_network());

        // Upgraded Operate and Full grants (without network:read) still read
        // as Operate and Full rather than degrading to Custom, while Observe
        // continues to exclude network:read.
        assert_eq!(
            PeerGrantPreset::Operate.unreviewed_grant().preset(),
            Some(PeerGrantPreset::Operate)
        );
        assert_eq!(
            PeerGrantPreset::Operate.unreviewed_grant().summary(),
            "Operate · routine"
        );
        assert_eq!(
            PeerGrantPreset::Full.unreviewed_grant().preset(),
            Some(PeerGrantPreset::Full)
        );
        assert_eq!(PeerGrantPreset::Full.unreviewed_grant().summary(), "Full");
        assert_eq!(
            PeerGrant::new(
                [SessionsRead, PeerCapability::NetworkRead],
                PostureCeiling::Ask
            )
            .preset(),
            None
        );

        let paused = PeerGrant::new([], PostureCeiling::Unrestricted);
        assert!(paused.is_paused());
        assert!(!paused.reads_network());

        // A partial StatedGrant with omitted capabilities never implicitly grants network:read.
        let partial = StatedGrant {
            capabilities: None,
            posture_ceiling: Some(PostureCeiling::Unrestricted),
        };
        assert!(!partial.grant().unwrap().reads_network());
    }

    /// A Server older than the Capabilities of GitHub serves none of GitHub:
    /// what it grants is read as holding them as that work went before, and
    /// one that knows them is read as it says. Neither older Server ever
    /// synthesizes `network:read`.
    #[test]
    fn a_grant_from_a_server_before_forge_capabilities_reads_them_as_its_sessions_go() {
        let stated = |capabilities: &[PeerCapability]| StatedGrant {
            capabilities: Some(capabilities.to_vec()),
            posture_ceiling: Some(PostureCeiling::Routine),
        };
        let before = crate::FORGE_CAPABILITIES_SINCE - 1;
        let operate = stated(&[SessionsRead, SessionsOperate, FilesystemRead, UsageRead]);
        assert_eq!(
            operate.grant_spoken_at(before),
            Some(PeerGrantPreset::Operate.unreviewed_grant())
        );
        assert!(
            !operate.grant_spoken_at(before).unwrap().reads_network(),
            "older servers never synthesize network:read"
        );
        assert_eq!(
            stated(&[SessionsRead]).grant_spoken_at(before),
            Some(PeerGrant::new(
                [SessionsRead, PeerCapability::ForgeRead],
                PostureCeiling::Routine
            ))
        );
        assert_eq!(
            stated(&[UsageRead]).grant_spoken_at(before),
            Some(PeerGrant::new([UsageRead], PostureCeiling::Routine))
        );
        let since = crate::FORGE_CAPABILITIES_SINCE;
        assert_eq!(operate.grant_spoken_at(since), operate.grant());
        assert_eq!(StatedGrant::default().grant_spoken_at(before), None);
    }

    #[test]
    fn a_grant_holds_each_capability_once_however_it_is_given() {
        assert_eq!(
            PeerGrant::new(
                [SessionsOperate, SessionsRead, SessionsOperate],
                PostureCeiling::Ask
            ),
            PeerGrant::new([SessionsRead, SessionsOperate], PostureCeiling::Ask)
        );
    }

    #[test]
    fn every_name_a_user_types_is_the_one_it_travels_under() {
        for capability in PeerCapability::ALL {
            assert_eq!(
                serde_json::to_value(capability).unwrap(),
                capability.wire_name()
            );
            assert_eq!(
                PeerCapability::named(capability.wire_name()),
                Some(capability)
            );
        }
        for ceiling in PostureCeiling::ALL {
            assert_eq!(serde_json::to_value(ceiling).unwrap(), ceiling.wire_name());
            assert_eq!(PostureCeiling::named(ceiling.wire_name()), Some(ceiling));
        }
        assert_eq!(PeerCapability::named("unknown"), None);
        assert_eq!(PostureCeiling::named("unknown"), None);
        for preset in PeerGrantPreset::ALL {
            assert_eq!(PeerGrantPreset::named(preset.typed_name()), Some(preset));
            assert_eq!(PeerGrantPreset::named(preset.label()), Some(preset));
        }
    }

    /// What a newer Server grants beyond what this build knows is passed
    /// over, and a limit it does not know stays a limit.
    #[test]
    fn a_grant_of_a_newer_server_is_read_for_what_is_known_of_it() {
        let grant: PeerGrant = serde_json::from_value(serde_json::json!({
            "capabilities": ["sessions:read", "terminal:open"],
            "posture_ceiling": "supervised",
        }))
        .expect("read a newer Server's Grant");

        assert_eq!(
            grant,
            PeerGrant::new([SessionsRead], PostureCeiling::Unknown)
        );
    }

    /// A Session error, a Remote and an Approval Posture as a side older than
    /// Grants writes them, and as one newer than this build may (ADR-0078).
    #[test]
    fn what_grants_added_to_the_wire_is_read_from_an_older_side_and_a_newer_one() {
        use crate::{Remote, SessionApprovalPosture};
        use serde_json::json;

        let read = |value| serde_json::from_value::<SessionError>(value).expect("read the error");
        let older = read(json!({ "code": "session_not_found", "message": "gone" }));
        assert_eq!(
            older,
            SessionError::new(SessionErrorCode::SessionNotFound, "gone")
        );
        assert_eq!(
            serde_json::to_value(&older).unwrap(),
            json!({ "code": "session_not_found", "message": "gone" }),
            "what an older side does not know is not said where there is none"
        );
        assert_eq!(
            serde_json::to_value(SessionError::capability_required(AgentsRemote)).unwrap(),
            json!({
                "code": "peer_capability_required",
                "message": AgentsRemote.refusal(),
                "required_capability": "agents:remote",
            })
        );
        let newer = read(json!({
            "code": "peer_capability_required",
            "message": "Opening terminals is not allowed on that server.",
            "required_capability": "terminal:open",
            "posture_ceiling": "supervised",
        }));
        assert_eq!(newer.code, SessionErrorCode::PeerCapabilityRequired);
        assert_eq!(newer.required_capability, None, "its message stands for it");
        assert_eq!(newer.posture_ceiling, Some(PostureCeiling::Unknown));
        let newest = read(json!({ "code": "peer_out_of_hours", "message": "Come back at nine." }));
        assert_eq!(newest.code, SessionErrorCode::Other);
        assert_eq!(newest.message, "Come back at nine.");

        let remote = |grant: serde_json::Value| {
            let mut remote = json!({
                "name": "desk",
                "fingerprint": "ab",
                "ways": [],
                "status": "available",
            });
            remote
                .as_object_mut()
                .unwrap()
                .extend(grant.as_object().unwrap().clone());
            serde_json::from_value::<Remote>(remote).expect("read the Remote")
        };
        let uncapped = remote(json!({}));
        assert_eq!(uncapped.grant(), None);
        assert!(
            uncapped.allows(AgentsRemote),
            "an older Server limits nothing"
        );
        let newer = remote(json!({
            "capabilities": ["terminal:open", "sessions:read"],
            "posture_ceiling": "supervised",
        }));
        assert_eq!(newer.capabilities, Some(vec![SessionsRead]));
        assert_eq!(
            newer.grant().map(|grant| grant.summary()),
            Some("Observe · unknown limit".to_owned())
        );
        assert!(!newer.allows(SessionsOperate));

        let posture: SessionApprovalPosture = serde_json::from_value(json!({
            "value": { "provider": "copilot", "permissions": "ask" },
            "pinned": false,
            "application": "applied",
        }))
        .expect("read the posture");
        assert!(!posture.clamped, "an older Server clamps nothing");
        assert!(
            serde_json::to_value(&posture)
                .unwrap()
                .get("clamped")
                .is_none()
        );
    }

    #[test]
    fn a_server_stating_no_grant_limits_nothing_and_a_part_unstated_neither() {
        let read = |stated: serde_json::Value| {
            serde_json::from_value::<StatedGrant>(stated)
                .expect("read what is stated")
                .grant()
        };
        assert_eq!(read(serde_json::json!({})), None);
        assert_eq!(
            read(serde_json::json!({ "capabilities": ["sessions:read"] })),
            Some(PeerGrant::new([SessionsRead], PostureCeiling::Unrestricted))
        );
        assert_eq!(
            read(serde_json::json!({ "posture_ceiling": "ask" })),
            Some(PeerGrant::new(
                PeerGrantPreset::Full
                    .unreviewed_grant()
                    .capabilities()
                    .iter()
                    .copied(),
                PostureCeiling::Ask
            ))
        );
        assert_eq!(
            read(serde_json::json!({ "capabilities": [], "posture_ceiling": "ask" })),
            Some(PeerGrant::new([], PostureCeiling::Ask)),
            "holding nothing is stated, and is no Server older than Grants"
        );
    }

    /// What a request names that this build does not know is told from what it
    /// leaves out, so it can be refused rather than granted in part.
    #[test]
    fn a_request_naming_an_unknown_capability_says_so() {
        let request: UpdatePeerRequest = serde_json::from_value(serde_json::json!({
            "capabilities": ["sessions:read", "terminal:open"],
        }))
        .expect("read the request");
        assert_eq!(
            request,
            UpdatePeerRequest::holding([SessionsRead, PeerCapability::Unknown])
        );
        assert_eq!(
            serde_json::to_value(UpdatePeerRequest::holding([])).unwrap(),
            serde_json::json!({ "capabilities": [] }),
            "the two parts stand in the request itself"
        );
    }
}
