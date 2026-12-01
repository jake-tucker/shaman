//! The Providers a Server hosts as its loopback management API tells them, and
//! the ACP Providers the user defines there by hand (ADR-0091).
//!
//! Reading them looks at this machine again first, starting nothing, so an ACP
//! Provider installed or removed since is known without a restart; and it asks
//! no Provider anything, telling how each stands as the Server last found it.
//!
//! A definition by hand is written as the settings panel writes any Setting,
//! through [`SessionOperations::change_settings`], as its `provider.<id>.acp`
//! and `provider.<id>.displayName` pins: one writer, so the panel, a Sidekick's
//! reading and this can never disagree about what a definition may hold.
//! Putting the change in force offers it to the registry, which shadows
//! whatever the ACP Registry or this machine offers under its ID; taking it
//! away again lets that run in its place.

use std::collections::HashMap;

use crate::{
    protocol::{
        AcpProviderPin, ManualAcpProvider, ProviderCatalogStatus, ProviderId, ProviderInventory,
        ProviderInventoryEntry, ProviderSource, SettingMutation,
    },
    settings::SettingsMutationError,
};

use super::{SessionOperations, SettingChanged};

impl SessionOperations {
    /// Every Provider this Server hosts, having looked at this machine again
    /// for the ACP Providers installed on it.
    pub(crate) async fn provider_inventory(&self) -> ProviderInventory {
        self.rescan_detected_providers().await;
        self.provider_inventory_now()
    }

    /// Every Provider this Server hosts now, looking at nothing and asking
    /// nothing.
    pub(crate) fn provider_inventory_now(&self) -> ProviderInventory {
        let settings = self.settings.borrow().settings.clone();
        let mut availability: HashMap<ProviderId, ProviderCatalogStatus> = self
            .model_catalog
            .current()
            .providers
            .into_iter()
            .map(|catalog| (catalog.provider, catalog.status))
            .collect();
        let mut installs: HashMap<ProviderId, _> = self
            .acp_installs
            .installed()
            .into_iter()
            .map(|install| (install.id.clone(), install))
            .collect();
        let providers = self
            .registry
            .listing()
            .into_iter()
            .map(|listed| {
                let id = listed.runtime.provider_id();
                let mut sources = listed.sources.into_iter();
                let source = sources.next().unwrap_or(ProviderSource::Native);
                let manual = settings.acp_provider(&id).and_then(|pinned| {
                    pinned.launch.clone().map(|acp| ManualAcpProvider {
                        display_name: pinned.display_name.clone(),
                        acp,
                    })
                });
                ProviderInventoryEntry {
                    display_name: listed.display_name,
                    kind: listed.runtime.kind(),
                    source,
                    shadowed: sources.collect(),
                    enabled: listed.runtime.is_enabled(&settings),
                    // The Model Catalog leaves out only a Provider found on
                    // this machine that the user never turned on.
                    availability: availability
                        .remove(&id)
                        .unwrap_or(ProviderCatalogStatus::Disabled),
                    launch: listed.launch.as_ref().map(|launch| launch.outline()),
                    registry: installs.remove(&id),
                    manual,
                    id,
                }
            })
            .collect();
        ProviderInventory { providers }
    }

    /// Defines `provider` by hand as `definition` says, in place of any
    /// definition of it before: its launch and the name it goes by, which
    /// none takes out. An edit lets a Turn at work drain on the runtime it
    /// began on, and every Session idle on it lets its process go.
    pub(crate) async fn define_manual_provider(
        &self,
        provider: &ProviderId,
        definition: ManualAcpProvider,
    ) -> Result<SettingChanged, SettingsMutationError> {
        self.change_settings(vec![
            SettingMutation::ProviderAcp {
                provider: provider.clone(),
                pin: AcpProviderPin::Launch(Some(definition.acp)),
            },
            SettingMutation::ProviderAcp {
                provider: provider.clone(),
                pin: AcpProviderPin::DisplayName(definition.display_name),
            },
        ])
        .await
    }

    /// Takes away the user's definition of `provider` by hand, unless a
    /// Session on it is Working, leaving whatever the ACP Registry or this
    /// machine offers under its ID to run in its place, and every other pin
    /// of it as it was. Answers `None` where the user defines no such
    /// Provider.
    pub(crate) async fn remove_manual_provider(
        &self,
        provider: &ProviderId,
    ) -> Option<Result<SettingChanged, SettingsMutationError>> {
        let defined = self
            .settings
            .borrow()
            .settings
            .acp_provider(provider)
            .is_some_and(|pinned| pinned.launch.is_some());
        if !defined {
            return None;
        }
        Some(
            self.change_setting(SettingMutation::ProviderAcp {
                provider: provider.clone(),
                pin: AcpProviderPin::Launch(None),
            })
            .await,
        )
    }
}
