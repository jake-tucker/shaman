//! How a client names a Provider where it has room for a glyph: the Nerd Font
//! glyph `shaman_icons` resolves for that Provider, as it does for every
//! Client, ahead of its name where the reader has icons on. Every surface presenting a Provider — the frame's own rows,
//! the Aside, the settings panel — names it the same way from here, from what its Origin's catalog says it is.

use crate::protocol::{ProviderId, ProviderKind};

/// A Provider's Nerd Font glyph where Shaman knows one: its own, else the ACP
/// Provider glyph where its Origin's catalog says it is of `kind` ACP. Any
/// other Provider keeps its text-only presentation.
pub(super) fn provider_icon(provider: &ProviderId, kind: Option<ProviderKind>) -> Option<char> {
    shaman_icons::provider_glyph_for(provider, kind)
}

/// `label` naming `provider`, of `kind` as its Origin's catalog says, led by
/// the Provider's icon where `show_icons` is on and the Provider has one.
pub(super) fn provider_label(
    show_icons: bool,
    provider: &ProviderId,
    kind: Option<ProviderKind>,
    label: &str,
) -> String {
    glyph_label(show_icons, provider_icon(provider, kind), label)
}

/// `label` led by `glyph`, a Provider's as its Origin's catalog resolved it,
/// where `show_icons` is on and there is one.
pub(super) fn glyph_label(show_icons: bool, glyph: Option<char>, label: &str) -> String {
    match glyph.filter(|_| show_icons) {
        Some(icon) => format!("{icon} {label}"),
        None => label.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_acp_provider_is_named_by_the_plug_and_a_native_one_by_its_own_glyph() {
        let acp = ProviderId::new("gemini");
        assert_eq!(
            provider_label(true, &acp, Some(ProviderKind::Acp), "Gemini"),
            format!("{} Gemini", shaman_icons::ACP_PROVIDER)
        );
        assert_eq!(provider_label(true, &acp, None, "Gemini"), "Gemini");
        assert_eq!(
            provider_label(false, &acp, Some(ProviderKind::Acp), "Gemini"),
            "Gemini"
        );
        let codex = ProviderId::new("codex");
        assert_eq!(
            provider_icon(&codex, Some(ProviderKind::Native)),
            shaman_icons::provider_glyph("codex")
        );
    }
}
