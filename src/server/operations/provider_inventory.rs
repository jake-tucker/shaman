//! The Providers a Server hosts as its loopback management API tells them, and
//! the ACP Providers the user defines there by hand (ADR-0091).
//!
//! Reading them looks at this machine again first, starting nothing, so an ACP
//! Provider installed or removed since is known without a restart; and it asks
//! no Provider anything, telling how each stands as the Server last found it.
//!
//! A definition by hand is written as the settings panel writes any Setting,
//! through the Server's one writer, as its `provider.<id>.acp` and
//! `provider.<id>.displayName` pins in one write: so the panel, a Sidekick's
//! reading and this can never disagree about what a definition may hold.
//! Putting the change in force offers it to the registry, which shadows
//! whatever the ACP Registry or this machine offers under its ID; taking it
//! away again lets that run in its place.

use std::{collections::HashMap, path::Path, sync::Arc};

use crate::{
    protocol::{
        AcpLaunch, AcpProviderPin, ManualAcpProvider, ProviderCatalogStatus, ProviderId,
        ProviderInventory, ProviderInventoryEntry, ProviderSource, SettingMutation,
        settings::AcpProviderSetting,
    },
    provider::ProviderRuntime,
    settings::SettingsMutationError,
};

use super::{SessionOperations, SettingChanged};

/// A definition by hand put in force.
pub(crate) struct ManualDefined {
    pub(crate) changed: SettingChanged,
    /// How many Sessions of the Provider finish their Turn on the runtime the
    /// definition replaced.
    pub(crate) draining_sessions: u32,
}

impl SessionOperations {
    /// Every Provider this Server hosts, having looked at this machine again
    /// for the ACP Providers installed on it.
    pub(crate) async fn provider_inventory(&self) -> ProviderInventory {
        self.rescan_detected_providers().await;
        self.provider_inventory_now()
    }

    /// Every Provider this Server hosts now, without looking at this machine
    /// again. How each stands is what the Model Catalog holds of it; reading
    /// that begins discovery for a Provider on that waits for a client to ask
    /// it, an ACP Provider not yet asked, as every client's read of the Model
    /// Catalog does.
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
                let manual = settings.acp_provider(&id).and_then(|pinned| {
                    pinned.launch.clone().map(|acp| ManualAcpProvider {
                        display_name: pinned.display_name.clone(),
                        acp,
                    })
                });
                ProviderInventoryEntry {
                    display_name: listed.display_name,
                    kind: listed.runtime.kind(),
                    source: listed.source,
                    shadowed: listed.shadowed,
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
    /// began on, and every Session idle on it lets its process go. A
    /// definition this machine could not start is refused before anything is
    /// written.
    pub(crate) async fn define_manual_provider(
        &self,
        provider: &ProviderId,
        definition: ManualAcpProvider,
    ) -> Result<ManualDefined, SettingsMutationError> {
        if let Some(refused) = unhostable(provider, &definition.acp, self.home.as_deref()) {
            return Err(refused);
        }
        let before = self.registry.runtime(provider);
        let mutations = vec![
            SettingMutation::ProviderAcp {
                provider: provider.clone(),
                pin: AcpProviderPin::Launch(Some(definition.acp)),
            },
            SettingMutation::ProviderAcp {
                provider: provider.clone(),
                pin: AcpProviderPin::DisplayName(definition.display_name),
            },
        ];
        let changed = self
            .change_settings_as(move |_| Ok(mutations))
            .await?
            .expect("a definition always yields settings to put in force");
        Ok(ManualDefined {
            changed,
            draining_sessions: self.draining_from(provider, before.as_ref()),
        })
    }

    /// How many Sessions of `provider` finish their Turn on `before`, the
    /// runtime it ran on before a change: none where it runs on it still.
    pub(crate) fn draining_from(
        &self,
        provider: &ProviderId,
        before: Option<&Arc<dyn ProviderRuntime>>,
    ) -> u32 {
        match before {
            Some(before) if !self.registry.hosted().runs_on(before) => {
                u32::try_from(self.sessions.working_on_provider(provider)).unwrap_or(u32::MAX)
            }
            _ => 0,
        }
    }

    /// Takes away the user's definition of `provider` by hand, unless a
    /// Session on it is Working, leaving whatever the ACP Registry or this
    /// machine offers under its ID to run in its place. Its other pins stay,
    /// but for the name it goes by where nothing else offers it, which would
    /// otherwise name nothing. Answers `None` where the user defines no such
    /// Provider. Whether they do, and what it shadows, is read once no other
    /// change of the Settings is running.
    pub(crate) async fn remove_manual_provider(
        &self,
        provider: &ProviderId,
    ) -> Result<Option<SettingChanged>, SettingsMutationError> {
        let registry = self.registry.clone();
        let provider = provider.clone();
        self.change_settings_as(move |in_force| {
            let Some(pinned) = in_force
                .settings
                .acp_provider(&provider)
                .filter(|pinned| pinned.launch.is_some())
            else {
                return Ok(Vec::new());
            };
            let mut mutations = vec![SettingMutation::ProviderAcp {
                provider: provider.clone(),
                pin: AcpProviderPin::Launch(None),
            }];
            let shadows = registry
                .offered_by(&provider)
                .into_iter()
                .any(|source| source != ProviderSource::Manual);
            if !shadows && pinned.display_name.is_some() {
                mutations.push(SettingMutation::ProviderAcp {
                    provider: provider.clone(),
                    pin: AcpProviderPin::DisplayName(None),
                });
            }
            Ok(mutations)
        })
        .await
    }
}

/// Why `launch` could not start `provider` on a machine whose home is `home`,
/// though a Config Document may hold it: its command begins with `~`, and the
/// machine has no home to read it beneath. Whatever else a definition may not
/// hold, the Config Document's writer refuses.
fn unhostable(
    provider: &ProviderId,
    launch: &AcpLaunch,
    home: Option<&Path>,
) -> Option<SettingsMutationError> {
    if launch.refusal().is_some() || crate::paths::expand_home(&launch.command, home).is_some() {
        return None;
    }
    Some(SettingsMutationError::Refused {
        key: AcpProviderSetting::Launch.key(provider),
        reason: "its command begins with ~, and this machine has no home to read it beneath"
            .to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::unhostable;
    use crate::{
        protocol::{AcpLaunch, ProviderId},
        settings::SettingsMutationError,
    };

    fn launch(command: &str) -> AcpLaunch {
        AcpLaunch {
            command: command.to_owned(),
            args: Vec::new(),
            env: Default::default(),
        }
    }

    #[test]
    fn a_command_beneath_a_home_is_hosted_only_where_the_machine_has_one() {
        let provider = ProviderId::new("my-acp");
        let home = tempfile::tempdir().unwrap();
        assert!(unhostable(&provider, &launch("~/bin/my-acp"), Some(home.path())).is_none());
        assert!(unhostable(&provider, &launch("my-acp"), None).is_none());
        let refused = unhostable(&provider, &launch("~/bin/my-acp"), None);
        let Some(SettingsMutationError::Refused { key, reason }) = refused else {
            panic!("a command beneath no home is refused: {refused:?}");
        };
        assert_eq!(key, "provider.my-acp.acp");
        assert!(reason.contains("no home"), "{reason}");
    }
}
