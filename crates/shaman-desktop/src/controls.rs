//! Controls the window draws in more than one place, built over Rune's kit as each place would build them alone.

use rune::{El, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Spinner};

/// A button standing for an act under way: a spinner beside `words`, busy and pressing nothing.
pub(crate) fn busy_button(words: &'static str, size: ControlSize, kit: &Kit) -> El {
    let spinner = Spinner::new().size(12.0).color(kit.c.text_base).build(kit);
    Button::new(words)
        .variant(ButtonVariant::Loading)
        .control_size(size)
        .label_with(move |font, ink| {
            row()
                .gap(6.0)
                .center_y()
                .child(spinner)
                .child(text(words).font(font).color(ink))
        })
        .build(kit)
        .busy(true)
}

/// `words` begun with a capital, as a label or a badge starts: the shared model words what it says for a reader
/// mid-sentence.
pub(crate) fn sentence_case(words: &str) -> String {
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
