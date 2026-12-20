//! The Icons the window draws: glyphs of the Icon Catalog (`shaman-icons`), which name Nerd Fonts' code points, drawn
//! in the font the app bundles. The app always draws Icons, so nothing here asks `appearance.showIcons`, which is the
//! TUI's.

use rune::{Color, El, Family, TextStyle, text};

/// Nerd Fonts' symbols, the font the phone bundles too, whose licence stands beside it.
const FONT: &[u8] = include_bytes!(
    "../../../ios/ShamanUI/Sources/ShamanUI/Resources/Fonts/SymbolsNerdFont-Regular.ttf"
);

/// The family the font's glyphs are drawn in.
const FAMILY: &str = "Symbols Nerd Font";

/// Let the provider glyph and ordinary prose share one line in a model mention.
pub(crate) const WITH_SYMBOLS: Family = Family::Named("Inter, Symbols Nerd Font");

/// Hands Rune the font, for every window of the process to draw Icons in. Rune keeps one copy however often it is
/// handed the same bytes.
pub(crate) fn register() {
    rune::text::add_font(FONT);
}

/// `glyph`, `size` points tall, in `color`. An Icon says nothing a screen reader is not told beside it.
pub(crate) fn glyph(glyph: char, size: f32, color: Color) -> El {
    text(glyph.to_string())
        .font(style(size))
        .color(color)
        .a11y_hidden()
}

fn style(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0).family(Family::Named(FAMILY))
}

/// How wide [`glyph`] stands.
pub(crate) fn width(glyph: char, size: f32) -> f32 {
    crate::pr::parts::width(&glyph.to_string(), style(size))
}
