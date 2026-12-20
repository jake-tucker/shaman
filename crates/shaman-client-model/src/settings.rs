//! Shared presentation ordering, per-group schema listing, Config Document
//! diagnostic partitioning/formatting, and per-group badge summary helpers for
//! the settings panel across Clients (desktop and TUI).

use std::collections::HashSet;

use shaman_protocol::{
    ClientKind, SettingsDiagnostic, SettingsDiagnosticSeverity, WorkspacePaths,
    settings::{AcpProviderSetting, SettingDescriptor, SettingGroup, TextListSettingChoice},
};

/// Every Setting group in the order the settings panel's tabs and category
/// rail present them (`General` first, followed by `Providers`, then the
/// remaining groups).
pub const PANEL_GROUPS: [SettingGroup; 9] = [
    SettingGroup::General,
    SettingGroup::Providers,
    SettingGroup::Integrations,
    SettingGroup::Appearance,
    SettingGroup::Transcript,
    SettingGroup::SourceControl,
    SettingGroup::Orchestration,
    SettingGroup::RemoteAccess,
    SettingGroup::Experimental,
];

/// Identify the local server even while the reader has a remote session open.
pub fn local_machine_label(settings: &shaman_protocol::EffectiveSettings) -> String {
    match settings.server.description.trim() {
        "" => "This machine".to_owned(),
        description => format!("This machine · {description}"),
    }
}

/// Position of `group` inside [`PANEL_GROUPS`].
pub fn panel_group_index(group: SettingGroup) -> usize {
    PANEL_GROUPS
        .iter()
        .position(|&candidate| candidate == group)
        .expect("every SettingGroup appears in PANEL_GROUPS")
}

/// Every Setting in `schema` belonging to `group` and offered to `client`,
/// preserving `schema`'s declaration order and omitting any key named in
/// `exclude_keys`.
pub fn group_descriptors(
    schema: &'static [SettingDescriptor],
    group: SettingGroup,
    client: ClientKind,
    exclude_keys: &[&str],
) -> Vec<&'static SettingDescriptor> {
    schema
        .iter()
        .filter(|descriptor| {
            descriptor.group == group
                && descriptor.scope.offered_to(client)
                && !exclude_keys.contains(&descriptor.key)
        })
        .collect()
}

/// Whether `key` belongs to `group` for `client`: declared in `schema` for
/// `group` and offered to `client` (including `updates.mode` under `General`
/// and `provider.copilot.fusionTiers` under `Experimental`), or a valid
/// dynamic ACP Provider key (`provider.<id>.<setting>`) under `Providers`.
fn key_in_group(
    schema: &'static [SettingDescriptor],
    group: SettingGroup,
    client: ClientKind,
    key: &str,
) -> bool {
    if let Some(descriptor) = schema.iter().find(|descriptor| descriptor.key == key) {
        descriptor.group == group && descriptor.scope.offered_to(client)
    } else {
        group == SettingGroup::Providers && AcpProviderSetting::of_key(key).is_some()
    }
}

/// Number of Settings in `group` currently pinned for `client`.
///
/// Accounts for every unique key in `pinned_keys` declared in `schema` for
/// `group` and offered to `client` (including `updates.mode` under `General`),
/// and for `SettingGroup::Providers` also counts pinned dynamic ACP Provider
/// keys (`provider.<id>.*`) not declared in `schema`.
pub fn group_pinned_count<'a>(
    schema: &'static [SettingDescriptor],
    group: SettingGroup,
    client: ClientKind,
    pinned_keys: impl IntoIterator<Item = &'a str>,
) -> usize {
    let mut seen = HashSet::new();
    pinned_keys
        .into_iter()
        .filter(|&key| seen.insert(key))
        .filter(|&key| key_in_group(schema, group, client, key))
        .count()
}

/// Config Document diagnostics partitioned into outside edits waiting for the
/// next Server start (`AtNextStart`) versus immediate startup/ignored-pin
/// diagnostics (`Error` / `Warning`), shared by TUI and model Notice handling.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AtNextStartPartition<'a> {
    /// Outside edits taking effect at the next Server start.
    pub at_next_start: Vec<&'a SettingsDiagnostic>,
    /// Startup parse/load errors and ignored-pin warnings.
    pub immediate: Vec<&'a SettingsDiagnostic>,
}

/// Summary of pinned Settings and per-key diagnostics for one [`SettingGroup`],
/// driving category rail and narrow pill badges across Clients.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GroupBadgeSummary {
    /// Number of unique Settings in this group currently pinned for the Client.
    pub pinned_count: usize,
    /// Highest severity among active per-key diagnostics targeting this group,
    /// if any (`Error` > `Warning` > `AtNextStart`).
    pub diagnostic: Option<SettingsDiagnosticSeverity>,
}

/// Partitions `diagnostics` into `AtNextStart` outside-edit entries versus
/// immediate `Error`/`Warning` diagnostics, preserving order.
pub fn partition_at_next_start(diagnostics: &[SettingsDiagnostic]) -> AtNextStartPartition<'_> {
    let mut at_next_start = Vec::new();
    let mut immediate = Vec::new();
    for diagnostic in diagnostics {
        if diagnostic.severity == SettingsDiagnosticSeverity::AtNextStart {
            at_next_start.push(diagnostic);
        } else {
            immediate.push(diagnostic);
        }
    }
    AtNextStartPartition {
        at_next_start,
        immediate,
    }
}

/// Every whole-file Config Document error in `diagnostics` (`key.is_none()` and
/// `Error` severity), in snapshot order.
pub fn whole_file_errors(diagnostics: &[SettingsDiagnostic]) -> Vec<&SettingsDiagnostic> {
    diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.key.is_none() && diagnostic.severity == SettingsDiagnosticSeverity::Error
        })
        .collect()
}

/// Every diagnostic in `diagnostics` targeting any Config Document key in
/// `keys_spoken_for`, in snapshot order.
pub fn diagnostics_for_keys<'a, S: AsRef<str>>(
    diagnostics: &'a [SettingsDiagnostic],
    keys_spoken_for: &[S],
) -> Vec<&'a SettingsDiagnostic> {
    diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .key
                .as_deref()
                .is_some_and(|key| keys_spoken_for.iter().any(|spoken| spoken.as_ref() == key))
        })
        .collect()
}

/// Formats one Config Document diagnostic as `<file label>: <message>`, using
/// the Server's [`WorkspacePaths`] so paths under the user's home shorten to
/// `~`.
pub fn format_diagnostic(diagnostic: &SettingsDiagnostic, paths: &WorkspacePaths) -> String {
    format!("{}: {}", paths.label(&diagnostic.file), diagnostic.message)
}

fn severity_rank(severity: SettingsDiagnosticSeverity) -> u8 {
    match severity {
        SettingsDiagnosticSeverity::AtNextStart => 1,
        SettingsDiagnosticSeverity::Warning => 2,
        SettingsDiagnosticSeverity::Error => 3,
    }
}

/// Highest diagnostic severity across `diagnostics` (`Error` > `Warning` >
/// `AtNextStart`), if any.
pub fn highest_diagnostic_severity<'a>(
    diagnostics: impl IntoIterator<Item = &'a SettingsDiagnostic>,
) -> Option<SettingsDiagnosticSeverity> {
    diagnostics
        .into_iter()
        .map(|diagnostic| diagnostic.severity)
        .max_by_key(|&severity| severity_rank(severity))
}

/// Highest per-key diagnostic severity among `diagnostics` belonging to `group`
/// for `client`, if any.
pub fn group_diagnostic_severity(
    schema: &'static [SettingDescriptor],
    group: SettingGroup,
    client: ClientKind,
    diagnostics: &[SettingsDiagnostic],
) -> Option<SettingsDiagnosticSeverity> {
    highest_diagnostic_severity(diagnostics.iter().filter(|diagnostic| {
        diagnostic
            .key
            .as_deref()
            .is_some_and(|key| key_in_group(schema, group, client, key))
    }))
}

/// Combined pinned-setting count and highest per-key diagnostic severity for
/// `group` on `client`.
pub fn group_badge_summary<'a>(
    schema: &'static [SettingDescriptor],
    group: SettingGroup,
    client: ClientKind,
    pinned_keys: impl IntoIterator<Item = &'a str>,
    diagnostics: &[SettingsDiagnostic],
) -> GroupBadgeSummary {
    GroupBadgeSummary {
        pinned_count: group_pinned_count(schema, group, client, pinned_keys),
        diagnostic: group_diagnostic_severity(schema, group, client, diagnostics),
    }
}

/// Validates a candidate entry before appending it to a [`TextListSettingChoice`]
/// list, shared by desktop Settings (`workspace.roots`, `serving.relays`, and
/// any future `TextList` Setting) and desktop Onboarding's Workspace roots step.
///
/// Trims surrounding whitespace, rejects blank input, checks `choice.accept`
/// against the Setting's own rule, and refuses duplicates (both exact matches
/// and entries that canonicalize to an existing list when `choice.accept`
/// normalizes values, such as relay URLs). Returns the trimmed accepted entry
/// or a sentence-cased inline error message.
pub fn validate_text_list_entry(
    choice: TextListSettingChoice,
    existing: &[String],
    candidate: &str,
) -> Result<String, String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err(if choice.names_directories() {
            "Enter a folder path or choose one with Browse…".to_owned()
        } else {
            "Enter a value to add.".to_owned()
        });
    }
    if let Err(refused) = choice.accept(vec![trimmed.to_owned()]) {
        return Err(refused.reason);
    }
    if existing.iter().any(|entry| entry == trimmed) {
        return Err(format!("{trimmed} is already listed."));
    }
    let mut next = existing.to_vec();
    next.push(trimmed.to_owned());
    match (choice.accept(existing.to_vec()), choice.accept(next)) {
        (_, Err(refused)) => return Err(refused.reason),
        (Ok(before), Ok(after)) if before == after => {
            return Err(format!("{trimmed} is already listed."));
        }
        _ => {}
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, path::PathBuf};

    use shaman_protocol::{
        ClientKind, SettingMutation, SettingsDiagnostic, SettingsDiagnosticSeverity,
        WorkspacePaths,
        settings::{
            SCHEMA, SERVING_RELAYS_LIST, SettingGroup, TextListSettingChoice, WORKSPACE_ROOTS_LIST,
            keys,
        },
    };

    use super::*;

    #[test]
    fn panel_groups_cover_every_setting_group_in_panel_order() {
        assert_eq!(
            PANEL_GROUPS,
            [
                SettingGroup::General,
                SettingGroup::Providers,
                SettingGroup::Integrations,
                SettingGroup::Appearance,
                SettingGroup::Transcript,
                SettingGroup::SourceControl,
                SettingGroup::Orchestration,
                SettingGroup::RemoteAccess,
                SettingGroup::Experimental,
            ]
        );
        for (idx, group) in PANEL_GROUPS.iter().enumerate() {
            assert_eq!(panel_group_index(*group), idx);
        }
        for group in SettingGroup::ALL {
            assert!(
                PANEL_GROUPS.contains(&group),
                "PANEL_GROUPS must include {group:?}"
            );
        }
    }

    #[test]
    fn group_descriptors_filter_by_client_and_respect_exclusions() {
        let general_desktop = group_descriptors(
            SCHEMA,
            SettingGroup::General,
            ClientKind::Desktop,
            &[keys::UPDATES_MODE],
        );
        let keys_found: HashSet<&str> = general_desktop.iter().map(|d| d.key).collect();
        assert!(!keys_found.contains(keys::UPDATES_MODE));
        assert!(keys_found.contains(keys::SIDEBAR_ROW_DENSITY));
        assert!(keys_found.contains(keys::NOTIFICATIONS_EVENTS));
        assert!(keys_found.contains(keys::DERIVATION_ERRAND));
        // TUI-only General settings are excluded for Desktop.
        assert!(!keys_found.contains(keys::SESSION_CONTENT_WIDTH));
        assert!(!keys_found.contains(keys::SIDEBAR_INITIAL_WIDTH));
        assert!(!keys_found.contains(keys::ASIDE_INITIAL_WIDTH));
        assert!(!keys_found.contains(keys::TEXT_SELECTION_COPY));

        // TUI gets TUI-only settings and excludes desktop-only settings.
        let general_tui = group_descriptors(SCHEMA, SettingGroup::General, ClientKind::Tui, &[]);
        let tui_keys: HashSet<&str> = general_tui.iter().map(|d| d.key).collect();
        assert!(tui_keys.contains(keys::UPDATES_MODE));
        assert!(tui_keys.contains(keys::SESSION_CONTENT_WIDTH));
        assert!(tui_keys.contains(keys::SIDEBAR_ROW_DENSITY));
        assert!(!tui_keys.contains(keys::NOTIFICATIONS_EVENTS));

        // Every Setting offered to the Desktop is on one of the panel's tabs, none lost and none twice.
        let desktop_total: usize = PANEL_GROUPS
            .iter()
            .map(|&group| group_descriptors(SCHEMA, group, ClientKind::Desktop, &[]).len())
            .sum();
        let offered = SCHEMA
            .iter()
            .filter(|descriptor| descriptor.scope.offered_to(ClientKind::Desktop))
            .count();
        assert_eq!(desktop_total, offered);
    }

    #[test]
    fn group_pinned_count_includes_updates_mode_and_acp_provider_keys_without_miscounting_experimental()
     {
        let pinned_keys = [
            keys::UPDATES_MODE,
            keys::SIDEBAR_ROW_DENSITY,
            keys::SIDEBAR_ROW_DENSITY, // duplicate must only count once
            keys::PROVIDER_CODEX_ENABLED,
            "provider.opencode.enabled",
            "provider.opencode.permissions",
            keys::PROVIDER_COPILOT_FUSION_TIERS,
            keys::APPEARANCE_THEME, // TUI-only, must not count for Desktop
        ];

        assert_eq!(
            group_pinned_count(
                SCHEMA,
                SettingGroup::General,
                ClientKind::Desktop,
                pinned_keys,
            ),
            2,
            "General counts updates.mode + sidebar.rowDensity (deduplicated)"
        );
        assert_eq!(
            group_pinned_count(
                SCHEMA,
                SettingGroup::Providers,
                ClientKind::Desktop,
                pinned_keys,
            ),
            3,
            "Providers counts codex.enabled + 2 ACP keys, excluding Experimental fusionTiers"
        );
        assert_eq!(
            group_pinned_count(
                SCHEMA,
                SettingGroup::Experimental,
                ClientKind::Desktop,
                pinned_keys,
            ),
            1,
            "Experimental counts provider.copilot.fusionTiers"
        );
        assert_eq!(
            group_pinned_count(
                SCHEMA,
                SettingGroup::Appearance,
                ClientKind::Desktop,
                pinned_keys,
            ),
            0,
            "TUI-only appearance.theme does not count for Desktop"
        );
        assert_eq!(
            group_pinned_count(
                SCHEMA,
                SettingGroup::Appearance,
                ClientKind::Tui,
                pinned_keys,
            ),
            1,
            "TUI counts appearance.theme"
        );
    }

    fn diag(
        severity: SettingsDiagnosticSeverity,
        file: PathBuf,
        key: Option<&str>,
        message: &str,
    ) -> SettingsDiagnostic {
        SettingsDiagnostic {
            severity,
            file,
            key: key.map(str::to_owned),
            message: message.to_owned(),
        }
    }

    #[test]
    fn partition_and_format_diagnostics_separate_whole_file_errors_from_per_key_entries() {
        let home = if cfg!(windows) {
            PathBuf::from(r"C:\Users\alice")
        } else {
            PathBuf::from("/home/alice")
        };
        let config_file = home.join(".config").join("shaman").join("shaman.jsonc");
        let fallback_file = home.join(".config").join("shaman").join("shaman.json");
        let paths = WorkspacePaths {
            home: Some(home.to_string_lossy().into_owned()),
            ..WorkspacePaths::default()
        };

        let diagnostics = vec![
            diag(
                SettingsDiagnosticSeverity::Error,
                config_file.clone(),
                None,
                "ignored because it is not valid JSONC: expected value",
            ),
            diag(
                SettingsDiagnosticSeverity::Warning,
                fallback_file.clone(),
                None,
                "ignored because shaman.jsonc exists and wins",
            ),
            diag(
                SettingsDiagnosticSeverity::Warning,
                config_file.clone(),
                Some(keys::UPDATES_MODE),
                "ignored because its value is not accepted",
            ),
            diag(
                SettingsDiagnosticSeverity::AtNextStart,
                config_file.clone(),
                Some(keys::SIDEBAR_ROW_DENSITY),
                "changed on disk; takes effect at the next start",
            ),
        ];

        let file_errors = whole_file_errors(&diagnostics);
        assert_eq!(file_errors.len(), 1);
        assert_eq!(
            file_errors[0].message,
            "ignored because it is not valid JSONC: expected value"
        );

        let by_next_start = partition_at_next_start(&diagnostics);
        assert_eq!(by_next_start.at_next_start.len(), 1);
        assert_eq!(
            by_next_start.at_next_start[0].key.as_deref(),
            Some(keys::SIDEBAR_ROW_DENSITY)
        );
        assert_eq!(by_next_start.immediate.len(), 3);

        let updates = diagnostics_for_keys(&diagnostics, &[keys::UPDATES_MODE]);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].severity, SettingsDiagnosticSeverity::Warning);

        let spoken = diagnostics_for_keys(
            &diagnostics,
            &[keys::UPDATES_MODE, keys::SIDEBAR_ROW_DENSITY],
        );
        assert_eq!(spoken.len(), 2);

        let formatted = format_diagnostic(file_errors[0], &paths);
        assert!(
            formatted.starts_with("~"),
            "home directory shortens to ~ in diagnostic label: {formatted}"
        );
        assert!(
            formatted.ends_with(": ignored because it is not valid JSONC: expected value"),
            "formatted diagnostic keeps '<file label>: <message>': {formatted}"
        );
    }

    #[test]
    fn group_badge_summary_ranks_severities_and_routes_updates_and_providers_keys() {
        let file = PathBuf::from("shaman.jsonc");
        let pinned_keys = [
            keys::UPDATES_MODE,
            keys::SIDEBAR_ROW_DENSITY,
            "provider.opencode.enabled",
        ];
        let diagnostics = vec![
            // Whole-file error must NOT appear as a per-group diagnostic dot.
            diag(
                SettingsDiagnosticSeverity::Error,
                file.clone(),
                None,
                "parse error",
            ),
            // General has both AtNextStart and Warning -> Warning wins.
            diag(
                SettingsDiagnosticSeverity::AtNextStart,
                file.clone(),
                Some(keys::SIDEBAR_ROW_DENSITY),
                "takes effect at the next start",
            ),
            diag(
                SettingsDiagnosticSeverity::Warning,
                file.clone(),
                Some(keys::UPDATES_MODE),
                "ignored pin",
            ),
            // Appearance has only AtNextStart for Desktop (and a Warning on TUI-only theme).
            diag(
                SettingsDiagnosticSeverity::AtNextStart,
                file.clone(),
                Some(keys::APPEARANCE_MODE),
                "takes effect at the next start",
            ),
            diag(
                SettingsDiagnosticSeverity::Warning,
                file.clone(),
                Some(keys::APPEARANCE_THEME),
                "ignored TUI-only pin",
            ),
            // Providers has a Warning on a valid dynamic ACP setting key.
            diag(
                SettingsDiagnosticSeverity::Warning,
                file.clone(),
                Some("provider.opencode.permissions"),
                "ignored invalid ACP permissions",
            ),
            // An undeclared typo under provider.* must NOT light the Providers dot.
            diag(
                SettingsDiagnosticSeverity::Error,
                file.clone(),
                Some("provider.codex.typo"),
                "ignored unknown key",
            ),
            // Experimental has an AtNextStart on provider.copilot.fusionTiers (must NOT leak to Providers).
            diag(
                SettingsDiagnosticSeverity::AtNextStart,
                file.clone(),
                Some(keys::PROVIDER_COPILOT_FUSION_TIERS),
                "takes effect at the next start",
            ),
        ];

        assert_eq!(
            group_badge_summary(
                SCHEMA,
                SettingGroup::General,
                ClientKind::Desktop,
                pinned_keys,
                &diagnostics,
            ),
            GroupBadgeSummary {
                pinned_count: 2,
                diagnostic: Some(SettingsDiagnosticSeverity::Warning),
            }
        );
        assert_eq!(
            group_badge_summary(
                SCHEMA,
                SettingGroup::Appearance,
                ClientKind::Desktop,
                pinned_keys,
                &diagnostics,
            ),
            GroupBadgeSummary {
                pinned_count: 0,
                diagnostic: Some(SettingsDiagnosticSeverity::AtNextStart),
            },
            "Desktop ignores TUI-only appearance.theme warning"
        );
        assert_eq!(
            group_badge_summary(
                SCHEMA,
                SettingGroup::Appearance,
                ClientKind::Tui,
                pinned_keys,
                &diagnostics,
            ),
            GroupBadgeSummary {
                pinned_count: 0,
                diagnostic: Some(SettingsDiagnosticSeverity::Warning),
            },
            "TUI includes appearance.theme warning"
        );
        assert_eq!(
            group_badge_summary(
                SCHEMA,
                SettingGroup::Providers,
                ClientKind::Desktop,
                pinned_keys,
                &diagnostics,
            ),
            GroupBadgeSummary {
                pinned_count: 1,
                diagnostic: Some(SettingsDiagnosticSeverity::Warning),
            }
        );
        assert_eq!(
            group_badge_summary(
                SCHEMA,
                SettingGroup::Experimental,
                ClientKind::Desktop,
                pinned_keys,
                &diagnostics,
            ),
            GroupBadgeSummary {
                pinned_count: 0,
                diagnostic: Some(SettingsDiagnosticSeverity::AtNextStart),
            }
        );
        assert_eq!(
            group_badge_summary(
                SCHEMA,
                SettingGroup::Transcript,
                ClientKind::Desktop,
                pinned_keys,
                &diagnostics,
            ),
            GroupBadgeSummary {
                pinned_count: 0,
                diagnostic: None,
            }
        );
    }

    #[test]
    fn validate_text_list_entry_accepts_trimmed_valid_entries_and_refuses_empty_invalid_and_duplicates()
     {
        let abs_dir = if cfg!(windows) {
            r"C:\Projects\alpha"
        } else {
            "/home/user/alpha"
        };

        // Empty / whitespace input uses directory-aware sentence-cased copy.
        assert_eq!(
            validate_text_list_entry(WORKSPACE_ROOTS_LIST, &[], "   "),
            Err("Enter a folder path or choose one with Browse…".to_owned())
        );
        assert_eq!(
            validate_text_list_entry(SERVING_RELAYS_LIST, &[], "  \t "),
            Err("Enter a value to add.".to_owned())
        );

        // Schema validation refusals propagate from choice.accept.
        let bad_root = validate_text_list_entry(WORKSPACE_ROOTS_LIST, &[], "relative/dir")
            .expect_err("relative path must be refused");
        assert!(
            bad_root.contains("relative/dir") && bad_root.contains("absolute path"),
            "unexpected root refusal: {bad_root}"
        );
        let bad_relay = validate_text_list_entry(SERVING_RELAYS_LIST, &[], "ftp://relay.example")
            .expect_err("non-http relay must be refused");
        assert!(
            bad_relay.contains("ftp://relay.example"),
            "unexpected relay refusal: {bad_relay}"
        );

        // One by plain HTTP elsewhere than this machine says what it must be.
        assert_eq!(
            validate_text_list_entry(SERVING_RELAYS_LIST, &[], "http://relay.example.com"),
            Err(
                "\"http://relay.example.com\" cannot be used: non-loopback relay addresses must \
                 use https://"
                    .to_owned()
            )
        );

        // Trimmed valid entries are accepted.
        assert_eq!(
            validate_text_list_entry(WORKSPACE_ROOTS_LIST, &[], "  ~/Projects  "),
            Ok("~/Projects".to_owned())
        );
        assert_eq!(
            validate_text_list_entry(WORKSPACE_ROOTS_LIST, &["~/Projects".to_owned()], abs_dir),
            Ok(abs_dir.to_owned())
        );
        assert_eq!(
            validate_text_list_entry(SERVING_RELAYS_LIST, &[], "  https://relay.example.com  "),
            Ok("https://relay.example.com".to_owned())
        );

        // Exact and whitespace-padded duplicates are refused inline.
        assert_eq!(
            validate_text_list_entry(
                WORKSPACE_ROOTS_LIST,
                &["~/Projects".to_owned()],
                "  ~/Projects "
            ),
            Err("~/Projects is already listed.".to_owned())
        );

        // Canonical duplicates on normalizing lists (e.g. relay URLs) are also refused inline.
        assert_eq!(
            validate_text_list_entry(
                SERVING_RELAYS_LIST,
                &["https://relay.example.com".to_owned()],
                "HTTPS://RELAY.EXAMPLE.COM/"
            ),
            Err("HTTPS://RELAY.EXAMPLE.COM/ is already listed.".to_owned())
        );

        // Synthetic novel TextListSettingChoice works with zero per-setting knowledge.
        const SYNTHETIC_LIST: TextListSettingChoice = TextListSettingChoice::new(
            "Allowed tags",
            "add a tag",
            "a lowercase tag without spaces",
            |tag| !tag.is_empty() && tag.chars().all(|c| c.is_ascii_lowercase() || c == '-'),
            |_| Vec::new(),
            |tags| SettingMutation::WorkspaceRoots { value: Some(tags) },
        );
        assert_eq!(
            validate_text_list_entry(SYNTHETIC_LIST, &["alpha".to_owned()], "  beta-tag "),
            Ok("beta-tag".to_owned())
        );
        assert_eq!(
            validate_text_list_entry(SYNTHETIC_LIST, &["alpha".to_owned()], "alpha"),
            Err("alpha is already listed.".to_owned())
        );
        let bad_tag = validate_text_list_entry(SYNTHETIC_LIST, &[], "Bad Tag")
            .expect_err("invalid synthetic tag must be refused");
        assert!(
            bad_tag.contains("a lowercase tag without spaces"),
            "unexpected synthetic refusal: {bad_tag}"
        );
    }
}
