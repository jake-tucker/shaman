//! The fixed table between the Providers' Approval Postures (ADR 0036): how a
//! brokered Subagent on a Provider other than its spawner's reads the rough
//! equivalent of its spawner's posture.
//!
//! Every native value sits at one of four levels, and every level is one
//! canonical value of each Provider. Where a Provider has no twin for a value
//! the table errs toward asking, because an unwanted Intervention is
//! recoverable and an unwanted permission is not. The table is a constant,
//! not a Setting: the user-facing Settings stay native (ADR 0026), and
//! changing a cell is a code change recorded in ADR 0036.
//!
//! A Peer's [`PostureCeiling`] is read on the same scale (ADR-0107), so that
//! the Server holding a Peer to one and a Client saying beforehand what it
//! allows judge a posture alike.

use crate::{
    AcpPermissions, ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode,
    CopilotPermissions, PostureCeiling, ProviderId,
};

/// How much an Agent may do unasked, the one scale ADR 0036 reads every
/// Provider's native values on.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum PostureLevel {
    /// Level 1: every edit or command that needs consent asks.
    AsksForConsent,
    /// Level 2: routine work in the workspace runs; going beyond it asks.
    RunsRoutineWork,
    /// Level 3: nothing asks; work outside the sandbox or allowlist is
    /// refused.
    RunsContained,
    /// Level 4: nothing asks; everything is allowed.
    RunsUnrestricted,
}

impl PostureLevel {
    /// The level `posture` sits at.
    pub const fn of(posture: &ApprovalPosture) -> Self {
        use AcpPermissions as Acp;
        use ClaudePermissionMode as Claude;
        use CodexApprovalPolicy as Policy;
        use CodexSandboxMode as Sandbox;
        use CopilotPermissions as Copilot;
        match *posture {
            ApprovalPosture::Claude { permission_mode } => match permission_mode {
                Claude::Default => Self::AsksForConsent,
                // Claude's auto classifier still asks where it is unsure.
                Claude::AcceptEdits | Claude::Auto => Self::RunsRoutineWork,
                Claude::DontAsk => Self::RunsContained,
                Claude::BypassPermissions => Self::RunsUnrestricted,
                Claude::Unknown => Self::AsksForConsent,
            },
            ApprovalPosture::Codex {
                approval_policy,
                sandbox_mode,
            } => match (approval_policy, sandbox_mode) {
                // Neither other Provider can say read-only, so a read-only
                // sandbox reads as the level below the policy it sits under.
                (Policy::Untrusted, _) | (Policy::OnRequest, Sandbox::ReadOnly) => {
                    Self::AsksForConsent
                }
                (Policy::OnRequest, Sandbox::WorkspaceWrite | Sandbox::DangerFullAccess) => {
                    Self::RunsRoutineWork
                }
                (Policy::Never, Sandbox::ReadOnly | Sandbox::WorkspaceWrite) => Self::RunsContained,
                (Policy::Never, Sandbox::DangerFullAccess) => Self::RunsUnrestricted,
                (Policy::Unknown, _) => Self::AsksForConsent,
                (Policy::OnRequest | Policy::Never, Sandbox::Unknown) => Self::AsksForConsent,
            },
            ApprovalPosture::Copilot { permissions } => match permissions {
                Copilot::Ask => Self::AsksForConsent,
                // Copilot's safety judge, like Claude's classifier, still asks
                // where it does not recommend approving.
                Copilot::Auto => Self::RunsRoutineWork,
                Copilot::AllowAll => Self::RunsUnrestricted,
                Copilot::Unknown => Self::AsksForConsent,
            },
            ApprovalPosture::Acp { permissions, .. } => match permissions {
                Acp::Ask => Self::AsksForConsent,
                // Declining every request unasked is the contained level: the
                // work runs, and nothing it was not already allowed happens.
                Acp::DontAsk => Self::RunsContained,
                Acp::AllowAll => Self::RunsUnrestricted,
                Acp::Unknown => Self::AsksForConsent,
            },
            // A posture only a newer Server knows is read as the most careful.
            ApprovalPosture::Unknown => Self::AsksForConsent,
        }
    }

    /// The one value at this level in `column`.
    pub fn canonical(self, column: PostureColumn<'_>) -> ApprovalPosture {
        use AcpPermissions as Acp;
        use ClaudePermissionMode as Claude;
        use CodexApprovalPolicy as Policy;
        use CodexSandboxMode as Sandbox;
        use CopilotPermissions as Copilot;
        match column {
            PostureColumn::Claude => ApprovalPosture::Claude {
                permission_mode: match self {
                    Self::AsksForConsent => Claude::Default,
                    Self::RunsRoutineWork => Claude::AcceptEdits,
                    Self::RunsContained => Claude::DontAsk,
                    Self::RunsUnrestricted => Claude::BypassPermissions,
                },
            },
            PostureColumn::Codex => {
                let (approval_policy, sandbox_mode) = match self {
                    Self::AsksForConsent => (Policy::Untrusted, Sandbox::WorkspaceWrite),
                    Self::RunsRoutineWork => (Policy::OnRequest, Sandbox::WorkspaceWrite),
                    Self::RunsContained => (Policy::Never, Sandbox::WorkspaceWrite),
                    Self::RunsUnrestricted => (Policy::Never, Sandbox::DangerFullAccess),
                };
                ApprovalPosture::Codex {
                    approval_policy,
                    sandbox_mode,
                }
            }
            // Copilot has no value that runs unasked yet stays contained, so
            // that level falls back to the judge, which still asks.
            PostureColumn::Copilot => ApprovalPosture::Copilot {
                permissions: match self {
                    Self::AsksForConsent => Copilot::Ask,
                    Self::RunsRoutineWork | Self::RunsContained => Copilot::Auto,
                    Self::RunsUnrestricted => Copilot::AllowAll,
                },
            },
            // ACP has no judge that lets routine work run and asks about the
            // rest, so that level asks (ADR-0093).
            PostureColumn::Acp(provider_id) => ApprovalPosture::Acp {
                provider_id: provider_id.clone(),
                permissions: match self {
                    Self::AsksForConsent | Self::RunsRoutineWork => Acp::Ask,
                    Self::RunsContained => Acp::DontAsk,
                    Self::RunsUnrestricted => Acp::AllowAll,
                },
            },
        }
    }
}

/// Which of the table's columns a Provider reads its values from: a Native
/// Provider's own, or the one every ACP Provider shares, under its own ID.
#[derive(Clone, Copy, Debug)]
pub enum PostureColumn<'a> {
    Claude,
    Codex,
    Copilot,
    Acp(&'a ProviderId),
}

impl<'a> PostureColumn<'a> {
    /// The column of the Provider whose posture `own` is, read off the kind
    /// of posture it is, or none for a posture only a newer Server knows.
    pub const fn of(own: &'a ApprovalPosture) -> Option<Self> {
        match own {
            ApprovalPosture::Claude { .. } => Some(Self::Claude),
            ApprovalPosture::Codex { .. } => Some(Self::Codex),
            ApprovalPosture::Copilot { .. } => Some(Self::Copilot),
            ApprovalPosture::Acp { provider_id, .. } => Some(Self::Acp(provider_id)),
            ApprovalPosture::Unknown => None,
        }
    }
}

impl PostureCeiling {
    /// This ceiling as it is held to: one this build does not know allows
    /// the least there is.
    pub const fn in_force(self) -> Self {
        match self {
            Self::Unknown => Self::Ask,
            known => known,
        }
    }

    /// The highest level it allows.
    pub const fn level(self) -> PostureLevel {
        match self.in_force() {
            Self::Routine => PostureLevel::RunsRoutineWork,
            Self::Contained => PostureLevel::RunsContained,
            Self::Unrestricted => PostureLevel::RunsUnrestricted,
            Self::Ask | Self::Unknown => PostureLevel::AsksForConsent,
        }
    }

    /// Whether it limits nothing: what is asked for may run however it says,
    /// its sandbox away and an ACP Provider's mode chosen among it. One this
    /// build does not know is a limit all the same.
    pub const fn is_unrestricted(self) -> bool {
        matches!(self.in_force(), Self::Unrestricted)
    }

    /// Whether it allows `posture`. One that takes the sandbox away, or that
    /// this build cannot read in full, is allowed by `unrestricted` alone,
    /// whatever level it otherwise sits at: the level says how much is asked
    /// first, and neither says what may be reached unasked.
    pub fn allows(self, posture: &ApprovalPosture) -> bool {
        if self.is_unrestricted() {
            return true;
        }
        posture.is_known()
            && !matches!(
                posture,
                ApprovalPosture::Codex {
                    sandbox_mode: CodexSandboxMode::DangerFullAccess,
                    ..
                }
            )
            && PostureLevel::of(posture) <= self.level()
    }

    /// What `posture` is held to where this does not allow it, and `None`
    /// where it does: its Provider's one value at the highest level this
    /// allows, or at its own level where that is lower, so holding a posture
    /// never has an Agent ask for less. One of no Provider this build knows
    /// is answered as it came, there being no value to hold it to.
    pub fn clamped(self, posture: &ApprovalPosture) -> Option<ApprovalPosture> {
        if self.allows(posture) {
            return None;
        }
        let level = PostureLevel::of(posture).min(self.level());
        Some(
            PostureColumn::of(posture)
                .map_or_else(|| posture.clone(), |column| level.canonical(column)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PostureColumn,
        PostureLevel::{self, *},
    };
    use crate::{
        AcpPermissions, ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy,
        CodexSandboxMode, CopilotPermissions, PostureCeiling, ProviderId,
    };

    const LEVELS: [PostureLevel; 4] = [
        AsksForConsent,
        RunsRoutineWork,
        RunsContained,
        RunsUnrestricted,
    ];

    /// The Providers the table has a column for: the three Native ones, and
    /// an ACP Provider, whose column every ACP Provider shares.
    const PROVIDERS: [&str; 4] = ["claude", "codex", "copilot", "gemini"];

    /// A posture of `provider`, naming the column the table reads its values
    /// for that Provider from.
    fn column(provider: &str) -> ApprovalPosture {
        match provider {
            "claude" => claude(ClaudePermissionMode::Default),
            "codex" => codex(
                CodexApprovalPolicy::Untrusted,
                CodexSandboxMode::WorkspaceWrite,
            ),
            "copilot" => copilot(CopilotPermissions::Ask),
            acp => ApprovalPosture::Acp {
                provider_id: ProviderId::new(acp),
                permissions: AcpPermissions::Ask,
            },
        }
    }

    /// The value `level` gives `provider`.
    fn at(level: PostureLevel, provider: &str) -> ApprovalPosture {
        level.canonical(PostureColumn::of(&column(provider)).expect("a column"))
    }

    fn acp(permissions: AcpPermissions) -> ApprovalPosture {
        ApprovalPosture::Acp {
            provider_id: ProviderId::new("gemini"),
            permissions,
        }
    }

    fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
        ApprovalPosture::Claude { permission_mode }
    }

    fn codex(
        approval_policy: CodexApprovalPolicy,
        sandbox_mode: CodexSandboxMode,
    ) -> ApprovalPosture {
        ApprovalPosture::Codex {
            approval_policy,
            sandbox_mode,
        }
    }

    fn copilot(permissions: CopilotPermissions) -> ApprovalPosture {
        ApprovalPosture::Copilot { permissions }
    }

    /// Every native value each Provider offers. Each list sits beside a match
    /// over the type it lists, so a value added to any native type fails to
    /// compile here until it is listed, and then fails the tests below until
    /// ADR 0036 places it.
    fn every_native_value() -> Vec<ApprovalPosture> {
        use ClaudePermissionMode as Claude;
        use CodexApprovalPolicy as Policy;
        use CodexSandboxMode as Sandbox;
        use CopilotPermissions as Copilot;
        let _: fn(ApprovalPosture) = |posture| match posture {
            ApprovalPosture::Claude { .. }
            | ApprovalPosture::Codex { .. }
            | ApprovalPosture::Copilot { .. }
            | ApprovalPosture::Acp { .. } => {}
            // No posture: a newer Server's, which this one never sets.
            ApprovalPosture::Unknown => {}
        };
        let _: fn(Claude) = |mode| match mode {
            Claude::Default
            | Claude::AcceptEdits
            | Claude::DontAsk
            | Claude::BypassPermissions
            | Claude::Auto => {}
            Claude::Unknown => {}
        };
        let modes = [
            Claude::Default,
            Claude::AcceptEdits,
            Claude::DontAsk,
            Claude::BypassPermissions,
            Claude::Auto,
        ];
        let _: fn(Policy) = |policy| match policy {
            Policy::Untrusted | Policy::OnRequest | Policy::Never => {}
            Policy::Unknown => {}
        };
        let policies = [Policy::Untrusted, Policy::OnRequest, Policy::Never];
        let _: fn(Sandbox) = |sandbox| match sandbox {
            Sandbox::ReadOnly | Sandbox::WorkspaceWrite | Sandbox::DangerFullAccess => {}
            Sandbox::Unknown => {}
        };
        let sandboxes = [
            Sandbox::ReadOnly,
            Sandbox::WorkspaceWrite,
            Sandbox::DangerFullAccess,
        ];
        let _: fn(Copilot) = |permissions| match permissions {
            Copilot::Ask | Copilot::Auto | Copilot::AllowAll => {}
            Copilot::Unknown => {}
        };
        let permissions = [Copilot::Ask, Copilot::Auto, Copilot::AllowAll];
        let _: fn(AcpPermissions) = |permissions| match permissions {
            AcpPermissions::Ask | AcpPermissions::DontAsk | AcpPermissions::AllowAll => {}
            AcpPermissions::Unknown => {}
        };
        let acp_permissions = [
            AcpPermissions::Ask,
            AcpPermissions::DontAsk,
            AcpPermissions::AllowAll,
        ];

        modes
            .into_iter()
            .map(claude)
            .chain(policies.into_iter().flat_map(|policy| {
                sandboxes
                    .into_iter()
                    .map(move |sandbox| codex(policy, sandbox))
            }))
            .chain(permissions.into_iter().map(copilot))
            .chain(acp_permissions.into_iter().map(acp))
            .collect()
    }

    /// ADR 0036's second table, as written there: each native value and the
    /// level it sits at.
    fn adr_levels() -> Vec<(ApprovalPosture, PostureLevel)> {
        use ClaudePermissionMode as Claude;
        use CodexApprovalPolicy as Policy;
        use CodexSandboxMode as Sandbox;
        use CopilotPermissions as Copilot;
        vec![
            (claude(Claude::Default), AsksForConsent),
            (claude(Claude::AcceptEdits), RunsRoutineWork),
            (claude(Claude::Auto), RunsRoutineWork),
            (claude(Claude::DontAsk), RunsContained),
            (claude(Claude::BypassPermissions), RunsUnrestricted),
            (codex(Policy::Untrusted, Sandbox::ReadOnly), AsksForConsent),
            (
                codex(Policy::Untrusted, Sandbox::WorkspaceWrite),
                AsksForConsent,
            ),
            (
                codex(Policy::Untrusted, Sandbox::DangerFullAccess),
                AsksForConsent,
            ),
            (codex(Policy::OnRequest, Sandbox::ReadOnly), AsksForConsent),
            (
                codex(Policy::OnRequest, Sandbox::WorkspaceWrite),
                RunsRoutineWork,
            ),
            (
                codex(Policy::OnRequest, Sandbox::DangerFullAccess),
                RunsRoutineWork,
            ),
            (codex(Policy::Never, Sandbox::ReadOnly), RunsContained),
            (codex(Policy::Never, Sandbox::WorkspaceWrite), RunsContained),
            (
                codex(Policy::Never, Sandbox::DangerFullAccess),
                RunsUnrestricted,
            ),
            (copilot(Copilot::Ask), AsksForConsent),
            (copilot(Copilot::Auto), RunsRoutineWork),
            (copilot(Copilot::AllowAll), RunsUnrestricted),
            (acp(AcpPermissions::Ask), AsksForConsent),
            (acp(AcpPermissions::DontAsk), RunsContained),
            (acp(AcpPermissions::AllowAll), RunsUnrestricted),
        ]
    }

    /// ADR 0036's third table, as written there: each level's one value on
    /// each Provider.
    fn adr_canonical(level: PostureLevel, provider: &str) -> ApprovalPosture {
        use ClaudePermissionMode as Claude;
        use CodexApprovalPolicy as Policy;
        use CodexSandboxMode as Sandbox;
        use CopilotPermissions as Copilot;
        match (level, provider) {
            (AsksForConsent, "claude") => claude(Claude::Default),
            (RunsRoutineWork, "claude") => claude(Claude::AcceptEdits),
            (RunsContained, "claude") => claude(Claude::DontAsk),
            (RunsUnrestricted, "claude") => claude(Claude::BypassPermissions),
            (AsksForConsent, "codex") => codex(Policy::Untrusted, Sandbox::WorkspaceWrite),
            (RunsRoutineWork, "codex") => codex(Policy::OnRequest, Sandbox::WorkspaceWrite),
            (RunsContained, "codex") => codex(Policy::Never, Sandbox::WorkspaceWrite),
            (RunsUnrestricted, "codex") => codex(Policy::Never, Sandbox::DangerFullAccess),
            (AsksForConsent, "copilot") => copilot(Copilot::Ask),
            (RunsRoutineWork | RunsContained, "copilot") => copilot(Copilot::Auto),
            (RunsUnrestricted, "copilot") => copilot(Copilot::AllowAll),
            (AsksForConsent | RunsRoutineWork, "gemini") => acp(AcpPermissions::Ask),
            (RunsContained, "gemini") => acp(AcpPermissions::DontAsk),
            (RunsUnrestricted, "gemini") => acp(AcpPermissions::AllowAll),
            _ => unreachable!("ADR 0036 has no column for {provider}"),
        }
    }

    #[test]
    fn every_native_value_sits_at_the_level_adr_0036_gives_it() {
        let adr = adr_levels();
        for value in every_native_value() {
            let placed = adr
                .iter()
                .filter(|(listed, _)| *listed == value)
                .map(|(_, level)| *level)
                .collect::<Vec<_>>();
            assert_eq!(
                placed.len(),
                1,
                "ADR 0036 places {value:?} exactly once: {placed:?}"
            );
            assert_eq!(PostureLevel::of(&value), placed[0], "{value:?}");
        }
        assert_eq!(
            adr.len(),
            every_native_value().len(),
            "and places nothing that is not a native value"
        );
    }

    #[test]
    fn every_level_is_one_value_of_each_provider() {
        for level in LEVELS {
            for provider in PROVIDERS {
                let value = at(level, provider);
                assert_eq!(
                    value,
                    adr_canonical(level, provider),
                    "{level:?} on {provider}"
                );
                assert_eq!(value.provider(), ProviderId::new(provider));
            }
        }
    }

    #[test]
    fn every_provider_the_table_names_has_a_column() {
        for provider in PROVIDERS {
            assert!(
                PostureColumn::of(&column(provider)).is_some(),
                "{provider} has a column"
            );
        }
    }

    #[test]
    fn canonical_values_are_fixed_points() {
        for level in LEVELS {
            for provider in PROVIDERS {
                let value = at(level, provider);
                assert_eq!(
                    at(PostureLevel::of(&value), provider),
                    value,
                    "{level:?} on {provider} reads back as itself"
                );
            }
        }
    }

    /// Where a Provider has no twin for a value, the one it gets asks more,
    /// never less: an equivalent never sits above the value it was read from.
    #[test]
    fn an_equivalent_never_allows_more_than_the_value_it_was_read_from() {
        for value in every_native_value() {
            for provider in PROVIDERS {
                let equivalent = at(PostureLevel::of(&value), provider);
                assert!(
                    PostureLevel::of(&equivalent) <= PostureLevel::of(&value),
                    "{value:?} reads on {provider} as {equivalent:?}"
                );
            }
        }
    }

    #[test]
    fn a_posture_the_table_has_no_column_for_has_no_value_at_any_level() {
        assert!(PostureColumn::of(&ApprovalPosture::Unknown).is_none());
    }

    /// ADR-0107's ceilings over each native value ADR 0036 places: what each
    /// allows, spelled out rather than worked out.
    #[test]
    fn a_ceiling_allows_what_sits_at_or_below_it_and_no_unsandboxed_codex_short_of_unrestricted() {
        use ClaudePermissionMode as Claude;
        use CodexApprovalPolicy as Policy;
        use CodexSandboxMode as Sandbox;
        use CopilotPermissions as Copilot;
        use PostureCeiling::{Ask, Contained, Routine, Unknown, Unrestricted};
        let lowest_allowing = vec![
            (claude(Claude::Default), Ask),
            (claude(Claude::AcceptEdits), Routine),
            (claude(Claude::Auto), Routine),
            (claude(Claude::DontAsk), Contained),
            (claude(Claude::BypassPermissions), Unrestricted),
            (codex(Policy::Untrusted, Sandbox::ReadOnly), Ask),
            (codex(Policy::Untrusted, Sandbox::WorkspaceWrite), Ask),
            (
                codex(Policy::Untrusted, Sandbox::DangerFullAccess),
                Unrestricted,
            ),
            (codex(Policy::OnRequest, Sandbox::ReadOnly), Ask),
            (codex(Policy::OnRequest, Sandbox::WorkspaceWrite), Routine),
            (
                codex(Policy::OnRequest, Sandbox::DangerFullAccess),
                Unrestricted,
            ),
            (codex(Policy::Never, Sandbox::ReadOnly), Contained),
            (codex(Policy::Never, Sandbox::WorkspaceWrite), Contained),
            (
                codex(Policy::Never, Sandbox::DangerFullAccess),
                Unrestricted,
            ),
            (copilot(Copilot::Ask), Ask),
            (copilot(Copilot::Auto), Routine),
            (copilot(Copilot::AllowAll), Unrestricted),
            (acp(AcpPermissions::Ask), Ask),
            (acp(AcpPermissions::DontAsk), Contained),
            (acp(AcpPermissions::AllowAll), Unrestricted),
        ];
        assert_eq!(lowest_allowing.len(), every_native_value().len());
        let place = |ceiling| {
            PostureCeiling::ALL
                .iter()
                .position(|listed| *listed == ceiling)
        };
        for (posture, lowest) in lowest_allowing {
            for ceiling in PostureCeiling::ALL {
                assert_eq!(
                    ceiling.allows(&posture),
                    place(ceiling) >= place(lowest),
                    "{ceiling:?} over {posture:?}"
                );
            }
            assert_eq!(
                Unknown.allows(&posture),
                Ask.allows(&posture),
                "a ceiling this build does not know allows what asking does: {posture:?}"
            );
        }
    }

    #[test]
    fn a_posture_this_build_cannot_read_in_full_is_allowed_by_unrestricted_alone() {
        for posture in [
            ApprovalPosture::Unknown,
            claude(ClaudePermissionMode::Unknown),
            codex(CodexApprovalPolicy::Unknown, CodexSandboxMode::ReadOnly),
            codex(CodexApprovalPolicy::Untrusted, CodexSandboxMode::Unknown),
            copilot(CopilotPermissions::Unknown),
            acp(AcpPermissions::Unknown),
        ] {
            for ceiling in [
                PostureCeiling::Ask,
                PostureCeiling::Routine,
                PostureCeiling::Contained,
                PostureCeiling::Unknown,
            ] {
                assert!(!ceiling.allows(&posture), "{ceiling:?} over {posture:?}");
            }
            assert!(PostureCeiling::Unrestricted.allows(&posture));
        }
        for ceiling in PostureCeiling::ALL
            .into_iter()
            .chain([PostureCeiling::Unknown])
        {
            assert_eq!(
                ceiling.is_unrestricted(),
                ceiling == PostureCeiling::Unrestricted
            );
        }
    }

    #[test]
    fn what_a_ceiling_holds_a_posture_to_it_allows_and_asks_no_less_than_the_posture_did() {
        use ClaudePermissionMode as Claude;
        use CodexApprovalPolicy as Policy;
        use CodexSandboxMode as Sandbox;
        use PostureCeiling::{Ask, Contained, Routine, Unknown, Unrestricted};
        for posture in every_native_value() {
            for ceiling in [Ask, Routine, Contained, Unrestricted, Unknown] {
                let Some(held) = ceiling.clamped(&posture) else {
                    assert!(ceiling.allows(&posture));
                    continue;
                };
                assert!(ceiling.allows(&held), "{ceiling:?} holds {posture:?}");
                assert!(PostureLevel::of(&held) <= PostureLevel::of(&posture));
                assert_eq!(held.provider(), posture.provider());
            }
        }
        for (ceiling, posture, held) in [
            (
                Contained,
                claude(Claude::BypassPermissions),
                claude(Claude::DontAsk),
            ),
            (Unknown, claude(Claude::DontAsk), claude(Claude::Default)),
            (
                Routine,
                codex(Policy::Never, Sandbox::DangerFullAccess),
                codex(Policy::OnRequest, Sandbox::WorkspaceWrite),
            ),
            (
                // At a level it allows, but with no sandbox: it is given one,
                // and asks for what it asked for before.
                Contained,
                codex(Policy::Untrusted, Sandbox::DangerFullAccess),
                codex(Policy::Untrusted, Sandbox::WorkspaceWrite),
            ),
            (
                Contained,
                copilot(CopilotPermissions::AllowAll),
                copilot(CopilotPermissions::Auto),
            ),
            (
                Routine,
                acp(AcpPermissions::DontAsk),
                acp(AcpPermissions::Ask),
            ),
        ] {
            assert_eq!(ceiling.clamped(&posture), Some(held), "{ceiling:?}");
        }
    }

    /// Every ACP Provider shares the one column, each reading its values
    /// under its own ID.
    #[test]
    fn an_acp_providers_value_is_its_own() {
        for level in LEVELS {
            assert_eq!(
                at(level, "my-acp").provider(),
                ProviderId::new("my-acp"),
                "{level:?}"
            );
        }
    }
}
