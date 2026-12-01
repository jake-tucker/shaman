//! What a Client knows of a Provider before, or without, its Origin's Model
//! Catalog saying: the floor it falls back on.
//!
//! Each Origin's catalog says what its Providers are called, which kind each
//! is and what each can do (ADR-0091), and a Client reads all three from there
//! ([`crate::model_picker::ModelPicker::capabilities_on`]). A Serving Server
//! older than [`shaman_protocol::ACP_PROVIDERS_SINCE`] names no capabilities,
//! every Provider it hosts being one of the three Native Providers, so a
//! Client reads what those declared then from here. The same floor stands for
//! a Provider no catalog in hand lists yet, so a Native Provider never loses
//! what it can do while its catalog is on its way.
//!
//! Nothing beyond the three Native Providers belongs here: an ACP Provider is
//! known only by its catalog.

use shaman_protocol::{ManualCompaction, ProviderCapabilities, ProviderId};

/// What `provider` can do where no catalog says: what each Native Provider
/// declared before catalogs named capabilities, and the default for any
/// other Provider.
pub fn floor_capabilities(provider: &ProviderId) -> ProviderCapabilities {
    let (supports_subagent_stop, manual_compaction, offers_context_breakdown) =
        match provider.as_str() {
            "codex" => (true, ManualCompaction::Supported, false),
            "claude" => (true, ManualCompaction::WithInstructions, true),
            "copilot" => (false, ManualCompaction::WithInstructions, true),
            _ => return ProviderCapabilities::default(),
        };
    ProviderCapabilities {
        supports_subagent_stop,
        manual_compaction,
        offers_context_breakdown,
        ..ProviderCapabilities::default()
    }
}

/// What a Native Provider is called where no catalog says; none for any
/// other Provider, which is named by its identifier until its catalog
/// arrives.
pub fn floor_display_name(provider: &ProviderId) -> Option<&'static str> {
    match provider.as_str() {
        "codex" => Some("Codex"),
        "claude" => Some("Claude"),
        "copilot" => Some("Copilot"),
        _ => None,
    }
}

/// What `provider` is called where no catalog in hand names it: a Native
/// Provider's own name, else its identifier.
pub fn name_without_catalog(provider: &ProviderId) -> &str {
    floor_display_name(provider).unwrap_or(provider.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_codex_and_claude_stop_a_subagent_alone_on_the_floor() {
        let stops = ["codex", "claude", "copilot", "gemini"]
            .into_iter()
            .filter(|id| floor_capabilities(&ProviderId::new(*id)).supports_subagent_stop)
            .collect::<Vec<_>>();
        assert_eq!(stops, ["codex", "claude"]);
    }

    #[test]
    fn a_provider_the_floor_does_not_know_takes_the_defaults() {
        let unknown = ProviderId::new("gemini");
        assert_eq!(
            floor_capabilities(&unknown),
            ProviderCapabilities::default()
        );
        assert_eq!(floor_display_name(&unknown), None);
    }
}
