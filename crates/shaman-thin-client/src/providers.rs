//! What a Remote's Model Catalog says of each Provider it hosts, as every
//! surface of the phone reads it: what the Provider is called, the glyph
//! that leads its name, and what it can do.
//!
//! A Serving Server older than [`ACP_PROVIDERS_SINCE`] says neither which
//! kind a Provider is nor what it can do, and hosts only Native Providers;
//! nor is a catalog in hand before a Remote's first carries one. Where the
//! catalog does not say, the phone falls back on the floor every Client
//! shares, [`shaman_client_model::providers`]: a Native Provider is taken for
//! what it declared then, and any other for what a side naming none of its
//! capabilities means by them, so the Server, which answers for itself,
//! refuses what it does not take.
//!
//! [`ACP_PROVIDERS_SINCE`]: shaman_protocol::ACP_PROVIDERS_SINCE

use shaman_client_model::providers::{floor_capabilities, name_without_catalog};
use shaman_protocol::{ModelCatalog, ProviderCapabilities, ProviderId, ProviderKind};

/// Every Provider a Remote's Model Catalog names, by what it says of each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Providers(Vec<Hosted>);

/// One Provider as its Remote's catalog names it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hosted {
    provider: ProviderId,
    display_name: String,
    kind: Option<ProviderKind>,
    capabilities: Option<ProviderCapabilities>,
}

/// What a Remote whose catalog is not in hand says of its Providers: none.
pub(crate) static UNCATALOGUED: Providers = Providers(Vec::new());

impl Providers {
    /// What `catalog` says of each Provider, where a catalog is in hand.
    pub fn of(catalog: Option<&ModelCatalog>) -> Self {
        Self(
            catalog
                .into_iter()
                .flat_map(|catalog| &catalog.providers)
                .map(|provider| Hosted {
                    provider: provider.provider.clone(),
                    display_name: provider.display_name.clone(),
                    kind: provider.kind,
                    capabilities: provider.capabilities.clone(),
                })
                .collect(),
        )
    }

    fn hosted(&self, provider: &ProviderId) -> Option<&Hosted> {
        self.0.iter().find(|hosted| hosted.provider == *provider)
    }

    /// What `provider` is called: the name its catalog gives, else a Native
    /// Provider's own, else its identifier.
    pub fn name(&self, provider: &ProviderId) -> String {
        self.hosted(provider)
            .map(|hosted| hosted.display_name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| name_without_catalog(provider))
            .to_owned()
    }

    /// The glyph leading `provider`'s name, where it has one: a Native
    /// Provider's own, whatever its catalog says, or the one every ACP
    /// Provider shares.
    pub fn glyph(&self, provider: &ProviderId) -> Option<String> {
        let kind = self.hosted(provider).and_then(|hosted| hosted.kind);
        shaman_icons::provider_glyph_for(provider, kind).map(String::from)
    }

    /// What `provider` can do: what its catalog says, and otherwise what it
    /// is taken to on the floor.
    pub fn capabilities(&self, provider: &ProviderId) -> ProviderCapabilities {
        self.hosted(provider)
            .and_then(|hosted| hosted.capabilities.clone())
            .unwrap_or_else(|| floor_capabilities(provider))
    }
}

#[cfg(test)]
impl Providers {
    /// A catalog naming `provider` alone, an ACP Provider called
    /// `display_name` that can do what `capabilities` says.
    pub(crate) fn acp(
        provider: &str,
        display_name: &str,
        capabilities: ProviderCapabilities,
    ) -> Self {
        Self(vec![Hosted {
            provider: ProviderId::new(provider),
            display_name: display_name.to_owned(),
            kind: Some(ProviderKind::Acp),
            capabilities: Some(capabilities),
        }])
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{ManualCompaction, ProviderCatalogStatus, ProviderModelCatalog};

    use super::*;

    fn catalogued(
        provider: &str,
        display_name: &str,
        kind: Option<ProviderKind>,
        capabilities: Option<ProviderCapabilities>,
    ) -> ProviderModelCatalog {
        ProviderModelCatalog {
            provider: ProviderId::new(provider),
            display_name: display_name.to_owned(),
            models: Vec::new(),
            status: ProviderCatalogStatus::Fresh,
            approval_posture: None,
            kind,
            capabilities,
        }
    }

    fn id(provider: &str) -> ProviderId {
        ProviderId::new(provider)
    }

    #[test]
    fn a_provider_is_named_as_its_catalog_names_it_else_as_a_native_one_else_by_its_identifier() {
        let providers = Providers::of(Some(&ModelCatalog {
            providers: vec![
                catalogued("gemini", "Gemini CLI", Some(ProviderKind::Acp), None),
                catalogued("claude", "Claude Code", None, None),
                catalogued("goose", "  ", Some(ProviderKind::Acp), None),
            ],
        }));
        assert_eq!(providers.name(&id("gemini")), "Gemini CLI");
        assert_eq!(providers.name(&id("claude")), "Claude Code");
        assert_eq!(
            providers.name(&id("goose")),
            "goose",
            "a blank name names nothing"
        );
        for uncatalogued in [&providers, &UNCATALOGUED] {
            assert_eq!(uncatalogued.name(&id("codex")), "Codex");
            assert_eq!(uncatalogued.name(&id("copilot")), "Copilot");
            assert_eq!(uncatalogued.name(&id("my-agent")), "my-agent");
        }
    }

    #[test]
    fn an_acp_provider_is_led_by_the_plug_and_one_of_no_known_kind_by_nothing() {
        let providers = Providers::of(Some(&ModelCatalog {
            providers: vec![
                catalogued("gemini", "Gemini CLI", Some(ProviderKind::Acp), None),
                catalogued("later", "Later", Some(ProviderKind::Unknown), None),
            ],
        }));
        let plug = shaman_icons::ACP_PROVIDER.to_string();
        assert_eq!(providers.glyph(&id("gemini")), Some(plug));
        assert_eq!(providers.glyph(&id("later")), None);
        assert_eq!(
            UNCATALOGUED.glyph(&id("gemini")),
            None,
            "no catalog says its kind"
        );
        // A Native Provider is led by its own on a Server too old to say its
        // kind.
        assert_eq!(
            UNCATALOGUED.glyph(&id("claude")),
            shaman_icons::provider_glyph("claude").map(String::from)
        );
    }

    #[test]
    fn what_a_provider_can_do_is_its_catalogs_word_else_the_floors() {
        let declared = ProviderCapabilities {
            supports_steer: false,
            ..ProviderCapabilities::default()
        };
        let providers = Providers::of(Some(&ModelCatalog {
            providers: vec![
                catalogued(
                    "gemini",
                    "Gemini CLI",
                    Some(ProviderKind::Acp),
                    Some(declared.clone()),
                ),
                // As a Server older than ACP Providers lists one.
                catalogued("codex", "Codex", None, None),
            ],
        }));
        assert_eq!(providers.capabilities(&id("gemini")), declared);
        let codex = providers.capabilities(&id("codex"));
        assert!(codex.supports_steer && codex.supports_move && codex.supports_image_attachments);
        assert!(codex.supports_subagent_stop);
        assert_eq!(codex.manual_compaction, ManualCompaction::Supported);
        assert!(!codex.offers_context_breakdown);
        let claude = UNCATALOGUED.capabilities(&id("claude"));
        assert!(claude.supports_subagent_stop && claude.offers_context_breakdown);
        assert_eq!(claude.manual_compaction, ManualCompaction::WithInstructions);
        let copilot = UNCATALOGUED.capabilities(&id("copilot"));
        assert!(!copilot.supports_subagent_stop && copilot.offers_context_breakdown);
        assert_eq!(
            copilot.manual_compaction,
            ManualCompaction::WithInstructions
        );
        assert_eq!(
            UNCATALOGUED.capabilities(&id("my-agent")),
            ProviderCapabilities::default(),
            "steering, as the Server answers for itself"
        );
    }
}
