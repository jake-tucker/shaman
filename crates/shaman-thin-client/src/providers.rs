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

use std::sync::Arc;

use shaman_client_model::providers::{floor_capabilities, name_without_catalog};
use shaman_protocol::{ModelCatalog, ProviderCapabilities, ProviderId, ProviderModelCatalog};

/// A Remote's Model Catalog, as its Providers are read from it, or none
/// before one is in hand. Shared, so every surface reading it reads the one
/// catalog the Remote last carried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Providers(Option<Arc<ModelCatalog>>);

/// What a Remote whose catalog is not in hand says of its Providers: none.
pub(crate) static UNCATALOGUED: Providers = Providers(None);

/// A Provider as a line names it: by its name, led by its glyph where it has
/// one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Named {
    pub name: String,
    pub glyph: Option<String>,
}

impl Providers {
    /// What `catalog` says of each Provider.
    pub fn of(catalog: ModelCatalog) -> Self {
        Self(Some(Arc::new(catalog)))
    }

    /// The catalog, where one is in hand.
    pub fn catalog(&self) -> Option<&ModelCatalog> {
        self.0.as_deref()
    }

    fn hosted(&self, provider: &ProviderId) -> Option<&ProviderModelCatalog> {
        self.catalog()?
            .providers
            .iter()
            .find(|hosted| hosted.provider == *provider)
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

    /// `provider` by its name and the glyph leading it: a Native Provider's
    /// own, whatever its catalog says, or the one every ACP Provider shares.
    pub fn named(&self, provider: &ProviderId) -> Named {
        let kind = self.hosted(provider).and_then(|hosted| hosted.kind);
        Named {
            name: self.name(provider),
            glyph: shaman_icons::provider_glyph_for(provider, kind).map(String::from),
        }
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
        Self::of(ModelCatalog {
            providers: vec![tests::catalogued(
                provider,
                display_name,
                Some(shaman_protocol::ProviderKind::Acp),
                Some(capabilities),
            )],
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use shaman_client_model::providers::floor_capabilities;
    use shaman_protocol::{ProviderCatalogStatus, ProviderKind};

    use super::*;

    pub(crate) fn catalogued(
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

    const NATIVE: [&str; 3] = ["codex", "copilot", "claude"];

    #[test]
    fn a_provider_is_named_as_its_catalog_names_it_else_as_a_native_one_else_by_its_identifier() {
        let providers = Providers::of(ModelCatalog {
            providers: vec![
                catalogued("gemini", "Gemini CLI", Some(ProviderKind::Acp), None),
                catalogued("claude", "Claude Code", None, None),
                catalogued("goose", "  ", Some(ProviderKind::Acp), None),
            ],
        });
        assert_eq!(providers.name(&id("gemini")), "Gemini CLI");
        assert_eq!(providers.name(&id("claude")), "Claude Code");
        assert_eq!(
            providers.name(&id("goose")),
            "goose",
            "a blank name names nothing"
        );
        for native in NATIVE {
            assert_eq!(
                UNCATALOGUED.name(&id(native)),
                name_without_catalog(&id(native)),
                "the floor every Client shares names {native}"
            );
        }
        assert_eq!(UNCATALOGUED.name(&id("my-acp")), "my-acp");
    }

    #[test]
    fn an_acp_provider_is_led_by_the_plug_and_one_of_no_known_kind_by_nothing() {
        let providers = Providers::of(ModelCatalog {
            providers: vec![
                catalogued("gemini", "Gemini CLI", Some(ProviderKind::Acp), None),
                catalogued("later", "Later", Some(ProviderKind::Unknown), None),
            ],
        });
        assert_eq!(
            providers.named(&id("gemini")),
            Named {
                name: "Gemini CLI".to_owned(),
                glyph: Some(shaman_icons::ACP_PROVIDER.to_string()),
            }
        );
        assert_eq!(providers.named(&id("later")).glyph, None);
        assert_eq!(
            UNCATALOGUED.named(&id("gemini")),
            Named {
                name: "gemini".to_owned(),
                glyph: None,
            },
            "no catalog says its kind"
        );
        // A Native Provider is led by its own on a Server too old to say its
        // kind.
        assert_eq!(
            UNCATALOGUED.named(&id("claude")),
            Named {
                name: "Claude".to_owned(),
                glyph: shaman_icons::provider_glyph("claude").map(String::from),
            }
        );
    }

    #[test]
    fn what_a_provider_can_do_is_its_catalogs_word_else_the_shared_floors() {
        let declared = ProviderCapabilities {
            supports_steer: false,
            ..ProviderCapabilities::default()
        };
        let providers = Providers::of(ModelCatalog {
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
        });
        assert_eq!(providers.capabilities(&id("gemini")), declared);
        assert_eq!(
            providers.capabilities(&id("codex")),
            floor_capabilities(&id("codex")),
            "a catalog naming no capabilities says nothing of them"
        );
        for native in NATIVE {
            assert_eq!(
                UNCATALOGUED.capabilities(&id(native)),
                floor_capabilities(&id(native)),
                "{native}"
            );
        }
        assert_eq!(
            UNCATALOGUED.capabilities(&id("my-acp")),
            ProviderCapabilities::default(),
            "steering, as the Server answers for itself"
        );
    }
}
