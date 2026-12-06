//! Shared presentation ordering, per-group schema listing, and pinned-count
//! helpers for the settings panel across Clients (desktop and TUI).

use std::collections::HashSet;

use shaman_protocol::{
    ClientKind,
    settings::{AcpProviderSetting, SettingDescriptor, SettingGroup},
};

/// Every Setting group in the order the settings panel's tabs and category
/// rail present them (`General` first, followed by `Providers`, then the
/// remaining groups).
pub const PANEL_GROUPS: [SettingGroup; 7] = [
    SettingGroup::General,
    SettingGroup::Providers,
    SettingGroup::Appearance,
    SettingGroup::Transcript,
    SettingGroup::SourceControl,
    SettingGroup::Orchestration,
    SettingGroup::Experimental,
];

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
        .filter(|&key| {
            if let Some(descriptor) = schema.iter().find(|descriptor| descriptor.key == key) {
                descriptor.group == group && descriptor.scope.offered_to(client)
            } else {
                group == SettingGroup::Providers && AcpProviderSetting::of_key(key).is_some()
            }
        })
        .count()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use shaman_protocol::{
        ClientKind,
        settings::{SCHEMA, SettingGroup, keys},
    };

    use super::*;

    #[test]
    fn panel_groups_cover_every_setting_group_in_panel_order() {
        assert_eq!(
            PANEL_GROUPS,
            [
                SettingGroup::General,
                SettingGroup::Providers,
                SettingGroup::Appearance,
                SettingGroup::Transcript,
                SettingGroup::SourceControl,
                SettingGroup::Orchestration,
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
        assert!(!tui_keys.contains(keys::SIDEBAR_ROW_DENSITY));
        assert!(!tui_keys.contains(keys::NOTIFICATIONS_EVENTS));

        // All 40 desktop-offered settings across all 7 groups, 8 TUI-only excluded.
        let desktop_total: usize = PANEL_GROUPS
            .iter()
            .map(|&group| group_descriptors(SCHEMA, group, ClientKind::Desktop, &[]).len())
            .sum();
        assert_eq!(desktop_total, 40);
        assert_eq!(SCHEMA.len() - desktop_total, 8);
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
}
