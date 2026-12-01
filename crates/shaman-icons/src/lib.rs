//! What turns an Icon into the glyph it is drawn with, for every Client: the
//! Icon Catalog ([`glyph`], [`entries`], [`names`], [`search`]), the plain
//! glyphs that stand where an Icon is absent ([`FOLDER`], [`MONITOR`]), the
//! glyphs a Checkout State is led by ([`GIT_BRANCH`], [`WORKTREE`],
//! [`GIT_COMMIT`]), the glyphs a phone leads each kind of Activity's row with
//! ([`activity`]), the Icon the Sidekick Workspace stands beside
//! ([`SIDEKICK_ICON`]), and a Provider's glyph ([`provider_glyph`],
//! [`provider_glyph_for`], [`ACP_PROVIDER`]).
//!
//! It holds no I/O, and reads no Shaman type but the kind of a Provider, so
//! the Server, the TUI and a thin Client's core link it alike. Every glyph it resolves is a Nerd Fonts 3.5.1
//! codepoint, and the tests read the Symbols Nerd Font the iOS app bundles to
//! see the font draws each one.

mod catalog;

use shaman_protocol::{ProviderId, ProviderKind};

pub use catalog::{IconEntry, IconGroup, entries, glyph, names, search};

/// Nerd Fonts `nf-cod-folder` (Codicons folder): the plain glyph a Workspace
/// without an Icon is named beside.
pub const FOLDER: char = '\u{ea83}';

/// Nerd Fonts `nf-md-monitor` (Material Design monitor): the plain glyph a
/// Remote without an Icon is named beside.
pub const MONITOR: char = '\u{f0379}';

/// Nerd Fonts `nf-cod-git_branch` (Codicons git-branch): the glyph a Checkout
/// State on a branch of the main Worktree is led by.
pub const GIT_BRANCH: char = '\u{ec6f}';

/// Nerd Fonts `nf-cod-worktree` (Codicons worktree): the glyph a Checkout
/// State on a branch of a linked Worktree is led by.
pub const WORKTREE: char = '\u{ec7e}';

/// Nerd Fonts `nf-cod-git_commit` (Codicons git-commit): the glyph a Checkout
/// State on a detached head is led by.
pub const GIT_COMMIT: char = '\u{eafc}';

/// The glyphs each kind of Activity's row among a Turn's work is led by, on a
/// phone: fixed, as a Checkout State's are, each a Nerd Fonts 3.5.1 Codicon.
pub mod activity {
    /// `nf-cod-terminal`: a command.
    pub const COMMAND: char = '\u{ea85}';
    /// `nf-cod-tools`: a Tool Call.
    pub const TOOL_CALL: char = '\u{eb6d}';
    /// `nf-cod-edit`: a File Change.
    pub const FILE_CHANGE: char = '\u{ea73}';
    /// `nf-cod-shield`: an Approval.
    pub const APPROVAL: char = '\u{eb53}';
    /// `nf-cod-question`: a Questionnaire.
    pub const QUESTIONNAIRE: char = '\u{eb32}';
    /// `nf-cod-hubot`: a Subagent.
    pub const SUBAGENT: char = '\u{eb08}';
    /// `nf-cod-link_external`: a Subsession, the way out into a Session of
    /// its own.
    pub const SUBSESSION: char = '\u{eb14}';
    /// `nf-cod-info`: a Status.
    pub const STATUS: char = '\u{ea74}';
    /// `nf-cod-error`: an Error.
    pub const ERROR: char = '\u{ea87}';
    /// `nf-cod-eye`: how a Watch settled.
    pub const WATCH_OUTCOME: char = '\u{ea70}';
    /// `nf-cod-fold`: a Compaction.
    pub const COMPACTION: char = '\u{eaf5}';
    /// `nf-cod-type_hierarchy`: a decision of a Route.
    pub const ROUTE: char = '\u{ebb9}';
    /// `nf-cod-arrow_swap`: a Reroute.
    pub const REROUTE: char = '\u{ebcb}';
    /// `nf-cod-move`: a Move.
    pub const MOVE: char = '\u{eb22}';
    /// `nf-cod-lightbulb`: Reasoning.
    pub const REASONING: char = '\u{ea61}';
    /// `nf-cod-circle_slash`: an Activity of a kind this build does not know.
    pub const UNKNOWN: char = '\u{eabd}';
}

/// The Catalog name of the Icon the Sidekick Workspace is named beside
/// wherever it has none of its own: a standing default rather than a stored
/// one, so it is never derived and a user's own choice still replaces it.
pub const SIDEKICK_ICON: &str = "md-robot";

/// Each Provider Shaman knows a glyph for, by its identifier, with the glyph
/// drawn beside its name and the Nerd Fonts name it is pinned to.
const PROVIDER_GLYPHS: &[ProviderGlyph] = &[
    ProviderGlyph {
        provider: "claude",
        nerd_font_name: "cod-claude",
        glyph: '\u{ec82}',
    },
    ProviderGlyph {
        provider: "codex",
        nerd_font_name: "cod-openai",
        glyph: '\u{ec81}',
    },
    ProviderGlyph {
        provider: "copilot",
        nerd_font_name: "cod-copilot",
        glyph: '\u{ec1e}',
    },
];

struct ProviderGlyph {
    /// The Provider's identifier, as a `ProviderId` carries it.
    provider: &'static str,
    /// The Nerd Fonts name `glyph` is pinned to in the tests, which is all
    /// it is read for.
    #[cfg_attr(not(test), allow(dead_code))]
    nerd_font_name: &'static str,
    glyph: char,
}

/// The glyph drawn beside the Provider `provider` identifies, or `None` for a
/// Provider this build knows no glyph for, which keeps its text alone — so a
/// Provider added later is presented whole before it chooses a glyph.
pub fn provider_glyph(provider: &str) -> Option<char> {
    PROVIDER_GLYPHS
        .iter()
        .find(|known| known.provider == provider)
        .map(|known| known.glyph)
}

/// Nerd Fonts `nf-cod-plug` (Codicons plug): the glyph drawn beside an ACP
/// Provider, every one alike, since no agent spoken with over the Agent
/// Client Protocol has a glyph of its own.
pub const ACP_PROVIDER: char = '\u{eb2d}';

/// The glyph drawn beside `provider`, a Provider of `kind` where its catalog
/// says which: its own where this build knows one, which a Native Provider's
/// identifier always wins, else [`ACP_PROVIDER`] for an ACP Provider, else
/// `None`, keeping its text alone — as for a bare identifier no catalog
/// says the kind of.
pub fn provider_glyph_for(provider: &ProviderId, kind: Option<ProviderKind>) -> Option<char> {
    provider_glyph(provider.as_str())
        .or_else(|| (kind == Some(ProviderKind::Acp)).then_some(ACP_PROVIDER))
}

/// What Nerd Fonts says of a glyph, read from copies Shaman keeps rather than
/// the network: the names it publishes, in this crate's
/// `tests/fixtures/glyphnames.json`, and the Symbols Nerd Font the iOS app
/// bundles. Both are found from `CARGO_MANIFEST_DIR`, so the paths hold
/// whatever directory a test runner starts in, and joined component by
/// component, so they resolve on Windows too.
#[cfg(test)]
pub(crate) mod nerd_fonts {
    use std::{
        path::{Path, PathBuf},
        sync::LazyLock,
    };

    use serde_json::Value;

    fn from_manifest(components: &[&str]) -> PathBuf {
        components.iter().fold(
            Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf(),
            |path, component| path.join(component),
        )
    }

    static GLYPH_NAMES: LazyLock<Value> = LazyLock::new(|| {
        let path = from_manifest(&["tests", "fixtures", "glyphnames.json"]);
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        serde_json::from_str(&raw).expect("glyphnames.json fixture is valid JSON")
    });

    static FONT: LazyLock<Vec<u8>> = LazyLock::new(|| {
        let path = from_manifest(&[
            "..",
            "..",
            "ios",
            "ShamanUI",
            "Sources",
            "ShamanUI",
            "Resources",
            "Fonts",
            "SymbolsNerdFont-Regular.ttf",
        ]);
        std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
    });

    /// The glyph Nerd Fonts publishes under `name`, panicking where it
    /// publishes none.
    pub(crate) fn published(name: &str) -> char {
        let record = GLYPH_NAMES
            .get(name)
            .unwrap_or_else(|| panic!("`{name}` is not a Nerd Font glyph name"));
        let code = record["code"]
            .as_str()
            .unwrap_or_else(|| panic!("`{name}` has no `code` in the fixture"));
        let codepoint = u32::from_str_radix(code, 16)
            .unwrap_or_else(|_| panic!("`{name}` has a non-hex `code`: {code}"));
        char::from_u32(codepoint)
            .unwrap_or_else(|| panic!("`{name}` publishes an invalid codepoint"))
    }

    /// Whether the bundled font has a glyph for `glyph`.
    pub(crate) fn draws(glyph: char) -> bool {
        let face = ttf_parser::Face::parse(&FONT, 0).expect("the bundled font parses");
        face.glyph_index(glyph).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixed glyph, with the Nerd Fonts name it is pinned to.
    fn fixed_glyphs() -> impl Iterator<Item = (&'static str, char)> {
        [
            ("cod-folder", FOLDER),
            ("md-monitor", MONITOR),
            ("cod-git_branch", GIT_BRANCH),
            ("cod-worktree", WORKTREE),
            ("cod-git_commit", GIT_COMMIT),
            ("cod-terminal", activity::COMMAND),
            ("cod-tools", activity::TOOL_CALL),
            ("cod-edit", activity::FILE_CHANGE),
            ("cod-shield", activity::APPROVAL),
            ("cod-question", activity::QUESTIONNAIRE),
            ("cod-hubot", activity::SUBAGENT),
            ("cod-link_external", activity::SUBSESSION),
            ("cod-info", activity::STATUS),
            ("cod-error", activity::ERROR),
            ("cod-eye", activity::WATCH_OUTCOME),
            ("cod-fold", activity::COMPACTION),
            ("cod-type_hierarchy", activity::ROUTE),
            ("cod-arrow_swap", activity::REROUTE),
            ("cod-move", activity::MOVE),
            ("cod-lightbulb", activity::REASONING),
            ("cod-circle_slash", activity::UNKNOWN),
            ("cod-plug", ACP_PROVIDER),
        ]
        .into_iter()
        .chain(
            PROVIDER_GLYPHS
                .iter()
                .map(|known| (known.nerd_font_name, known.glyph)),
        )
    }

    #[test]
    fn a_known_provider_resolves_to_its_glyph() {
        assert_eq!(provider_glyph("claude"), Some('\u{ec82}'));
        assert_eq!(provider_glyph("codex"), Some('\u{ec81}'));
        assert_eq!(provider_glyph("copilot"), Some('\u{ec1e}'));
    }

    #[test]
    fn a_provider_this_build_does_not_know_resolves_to_nothing() {
        assert_eq!(provider_glyph("controlled"), None);
        assert_eq!(provider_glyph(""), None);
    }

    #[test]
    fn a_native_providers_own_glyph_wins_whatever_its_kind_is_said_to_be() {
        for kind in [
            None,
            Some(ProviderKind::Native),
            Some(ProviderKind::Acp),
            Some(ProviderKind::Unknown),
        ] {
            assert_eq!(
                provider_glyph_for(&ProviderId::new("claude"), kind),
                Some('\u{ec82}')
            );
            assert_eq!(
                provider_glyph_for(&ProviderId::new("codex"), kind),
                Some('\u{ec81}')
            );
            assert_eq!(
                provider_glyph_for(&ProviderId::new("copilot"), kind),
                Some('\u{ec1e}')
            );
        }
    }

    #[test]
    fn an_acp_provider_is_drawn_beside_the_plug() {
        assert_eq!(
            provider_glyph_for(&ProviderId::new("gemini"), Some(ProviderKind::Acp)),
            Some(ACP_PROVIDER)
        );
        assert_eq!(ACP_PROVIDER, '\u{eb2d}');
    }

    #[test]
    fn a_provider_of_no_kind_this_build_knows_a_glyph_for_keeps_its_text_alone() {
        for kind in [
            None,
            Some(ProviderKind::Native),
            Some(ProviderKind::Unknown),
        ] {
            assert_eq!(provider_glyph_for(&ProviderId::new("gemini"), kind), None);
        }
    }

    #[test]
    fn the_sidekick_icon_is_one_the_catalog_carries() {
        assert_eq!(glyph(SIDEKICK_ICON), Some('\u{f06a9}'));
    }

    #[test]
    fn every_fixed_glyph_is_pinned_to_the_nerd_fonts_fixture() {
        for (name, glyph) in fixed_glyphs() {
            assert_eq!(
                glyph,
                nerd_fonts::published(name),
                "`{name}` is pinned to the wrong codepoint"
            );
        }
    }

    #[test]
    fn the_bundled_font_draws_every_fixed_glyph() {
        for (name, glyph) in fixed_glyphs() {
            assert!(
                nerd_fonts::draws(glyph),
                "the bundled font has no glyph for `{name}` (U+{:X})",
                glyph as u32
            );
        }
    }

    /// The checks of the font could pass on one they failed to read: a
    /// codepoint no Nerd Font carries is reported missing.
    #[test]
    fn the_bundled_font_is_read_and_not_taken_as_drawing_everything() {
        assert!(!nerd_fonts::draws('\u{10fffd}'));
    }
}
