//! The theme the window is drawn in, built in one place.
//!
//! The app has one [`Theme`], Rune's neutral kit, with a light [`Form`] and a dark one. `appearance.mode` pins a form or
//! has the window follow the OS's ([`form`]). Each time the view runs, [`styles`] builds what it draws in, [`Styles`],
//! from the theme and the form: Rune's kit whole, the syntax theme and Markdown style the Transcript takes, and the
//! roles Rune lacks. Views read Rune's role names off it (`kit.c.text_muted`, `kit.c.layer_01`, `kit.c.warning.icon`)
//! and build no kit and no colour of their own: this is the one module that does, and a test over the crate's source
//! holds every other file to it. Taking a theme's colour at an alpha is not building one.
//!
//! Nothing here follows the OS's accent colour, which Rune reads on macOS alone: the same test holds every file to
//! that, and the view gives Rune the kit's focus ring in place of the one Rune draws in the accent. The test is
//! `tests/source.rs`, whose doc names the ways of building a colour it knows.

use rune::{Color, oklch};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Kit, MarkdownStyle};
use shaman_protocol::AppearanceMode;

/// A form of a theme: light or dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Light,
    Dark,
}

impl Form {
    /// The dark form where `dark`, as Rune says the OS's appearance is.
    pub(crate) fn of_dark(dark: bool) -> Form {
        if dark { Form::Dark } else { Form::Light }
    }

    pub(crate) fn is_dark(self) -> bool {
        self == Form::Dark
    }
}

/// A theme: the kit each of its two forms builds. A later theme is another pair.
#[derive(Clone, Copy)]
pub(crate) struct Theme {
    kit: fn(Form) -> Kit,
}

impl Theme {
    /// The app's one theme, Rune's neutral kit.
    pub(crate) const NEUTRAL: Theme = Theme {
        kit: |form| Kit::neutral(form.is_dark()),
    };
}

/// What a view draws in: a theme in one form.
pub(crate) struct Styles {
    /// Rune's kit, whole: its palette's roles, its type and the rest, which Rune's components take as they are.
    pub(crate) kit: Kit,
    /// The colours of code, a diff's lines among them, derived from the kit.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the Transcript, still to come, draws code")
    )]
    pub(crate) syntax: SyntaxTheme,
    /// How a Message's Markdown is drawn, derived from the kit.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the Transcript, still to come, draws Markdown")
    )]
    pub(crate) markdown: MarkdownStyle,
    /// The 16 ANSI colours a Command's output names, derived from the kit.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the Transcript, still to come, draws a Command's output"
        )
    )]
    pub(crate) ansi: Ansi,
}

/// What a view draws in, built from `theme` in `form`: the one function that builds it, run each time the view runs,
/// since Rune keeps no kit for a view and its colours depend on how the window blends.
pub(crate) fn styles(theme: Theme, form: Form) -> Styles {
    let kit = (theme.kit)(form);
    Styles {
        syntax: SyntaxTheme::from_kit(&kit),
        markdown: MarkdownStyle::from_kit(&kit),
        ansi: Ansi::of(&kit),
        kit,
    }
}

/// The form the window paints in: the one `mode` pins, or, where it pins none (under "system", and before any
/// Settings have arrived), the OS's, which `system` reads only then.
pub(crate) fn form(mode: Option<AppearanceMode>, system: impl FnOnce() -> Form) -> Form {
    pinned(mode).unwrap_or_else(system)
}

/// The form `mode` pins, where it pins one: what the native frame is forced into. "system", and no Settings yet, pin
/// none, so nothing is forced.
pub(crate) fn pinned(mode: Option<AppearanceMode>) -> Option<Form> {
    match mode? {
        AppearanceMode::System => None,
        AppearanceMode::Light => Some(Form::Light),
        AppearanceMode::Dark => Some(Form::Dark),
    }
}

/// The 16 ANSI colours, by their numbers: black, red, green, yellow, blue, magenta, cyan and white, then the bright
/// eight.
///
/// None is picked by hand. They are derived from the kit, as Rune derives its syntax colours
/// (`SyntaxTheme::from_kit`): six fixed hues at one lightness a step from the text's, with the bright six a step
/// further toward the text and more vivid, and four greys between the background and the text. Each is then floored
/// by contrast: where it would not read against a surface a Command's output may stand on, it moves toward the text's
/// lightness until it does. So any theme's colours read without its choosing them.
pub(crate) struct Ansi([Color; 16]);

/// The hues of red, green, yellow, blue, magenta and cyan, in OKLCH degrees.
const HUES: [f32; 6] = [25.0, 145.0, 95.0, 255.0, 330.0, 195.0];

/// How much further toward the text's lightness, and how much more chroma, a bright colour stands from its plain one.
const BRIGHT: (f32, f32) = (0.06, 0.04);

/// Where each grey stands from the background (0) to the text (1), in OKLab lightness, in the dark form: black, bright
/// black, white and bright white. The light form runs them the other way, so black is always the darkest. Floored, the
/// greys keep their order and their spacing toward the text.
const GREYS: [f32; 4] = [0.6, 0.7, 0.88, 1.0];

/// The contrast an ANSI colour holds against each surface: WCAG 2.2's 4.5 to 1 for text (success criterion 1.4.3, level
/// AA), with room for the rounding to 8 bits a display is given.
const ANSI_CONTRAST: f32 = 4.6;

impl Ansi {
    /// The colours of `kit`. Where the Transcript stands a Command's output is not yet decided, so they read against
    /// both the window's fill and the fill Rune gives a code block (`layer_01`).
    fn of(kit: &Kit) -> Ansi {
        let surfaces = [kit.c.bg_base, kit.c.layer_01];
        let reads = |colour: Color| {
            surfaces
                .iter()
                .all(|surface| contrast(colour, *surface) >= ANSI_CONTRAST)
        };
        let text = kit.c.text_base.to_oklab()[0];
        let background = kit.c.bg_base.to_oklab()[0];
        // Rune's own lightness for syntax colours, from the text's.
        let (lightness, chroma) = if kit.dark {
            ((text - 0.16).clamp(0.62, 0.84), 0.1)
        } else {
            ((text + 0.3).clamp(0.38, 0.52), 0.12)
        };
        let toward_text = if text >= background { 1.0 } else { -1.0 };
        // `at`, or the least step from it toward `text`, where `paint` paints the text's lightness, at which `paint`
        // reads; `text` itself where nothing does.
        let floored = |at: f32, text: f32, paint: &dyn Fn(f32) -> Color| {
            if reads(paint(at)) {
                return at;
            }
            if !reads(paint(text)) {
                return text;
            }
            let (mut low, mut high) = (at, text);
            for _ in 0..24 {
                let mid = (low + high) / 2.0;
                if reads(paint(mid)) {
                    high = mid;
                } else {
                    low = mid;
                }
            }
            high
        };
        let hue = |chroma: f32, hue: f32| move |l: f32| oklch(l.clamp(0.0, 1.0), chroma, hue);
        let mut plain = [Color::BLACK; 6];
        let mut bright = [Color::BLACK; 6];
        for (n, h) in HUES.into_iter().enumerate() {
            let at = floored(lightness, text, &hue(chroma, h));
            plain[n] = hue(chroma, h)(at);
            let further = hue(chroma + BRIGHT.1, h);
            bright[n] = further(floored(at + toward_text * BRIGHT.0, text, &further));
        }
        // The greys, spaced from where the one nearest the background first reads, out to the text.
        let grey = |at: f32| oklch(background + (text - background) * at, 0.0, 0.0);
        let first = floored(GREYS[0], 1.0, &grey);
        let spaced = GREYS.map(|g| first + (g - GREYS[0]) / (1.0 - GREYS[0]) * (1.0 - first));
        let [black, bright_black, white, bright_white] = if kit.dark {
            spaced.map(grey)
        } else {
            let [a, b, c, d] = spaced;
            [d, c, b, a].map(grey)
        };
        let mut colours = [black; 16];
        colours[1..7].copy_from_slice(&plain);
        colours[7] = white;
        colours[8] = bright_black;
        colours[9..15].copy_from_slice(&bright);
        colours[15] = bright_white;
        Ansi(colours)
    }

    /// The colour numbered `number`, 0 to 15.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the Transcript, still to come, draws a Command's output"
        )
    )]
    pub(crate) fn color(&self, number: u8) -> Color {
        self.0[usize::from(number)]
    }
}

/// The contrast between two colours as WCAG 2.2 defines it, of their relative luminance.
fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (a.luminance(), b.luminance());
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
pub(crate) mod tests {
    use rune::color::hex;
    use rune::{Runtime, SystemAccent};
    use rune_kit::PaletteSeed;

    use super::*;
    use crate::testing::{Opening, element, pose};
    use crate::window::Window;

    /// A second theme, which exists only in tests: three odd colours, its light form a pale lime under a deep purple
    /// and its dark form the other way about, with an orange accent. So the seam carries two themes.
    pub(crate) const ODD: Theme = Theme { kit: odd };

    fn odd(form: Form) -> Kit {
        let colour = |h| hex(h).unwrap();
        let (lime, purple, orange) = (colour("#d4ff3a"), colour("#3b0a57"), colour("#ff7a00"));
        let (bg, fg) = match form {
            Form::Light => (lime, purple),
            Form::Dark => (purple, lime),
        };
        Kit::from_palette(PaletteSeed {
            bg,
            fg,
            accent: orange,
        })
    }

    const FORMS: [Form; 2] = [Form::Light, Form::Dark];

    /// The `start-failed` scene drawn in `theme`, under an OS in `form`.
    fn drawn_in(theme: Theme, form: Form) -> Runtime<Window> {
        let mut rt = Opening::new().theme(theme).os(form).open().rt;
        pose(&mut rt, "start-failed");
        rt
    }

    // ---- The second theme ----

    #[test]
    fn a_scene_drawn_in_a_second_theme_takes_its_colours() {
        for form in FORMS {
            let odd = styles(ODD, form).kit;
            let neutral = styles(Theme::NEUTRAL, form).kit;
            assert_ne!(odd.c.bg_base, neutral.c.bg_base, "the themes differ");
            assert_eq!(odd.dark, form.is_dark(), "the odd theme's {form:?} form");
            let rt = drawn_in(ODD, form);
            for (key, fill) in [("window", odd.c.bg_base), ("band", odd.c.layer_01)] {
                assert_eq!(element(&rt, key).fill, fill, "{key} in the {form:?} form");
            }
            for (key, ink) in [
                ("band-title", odd.c.text_base),
                ("failure-title", odd.c.text_base),
                ("failure-cause", odd.c.text_muted),
                ("channel", odd.c.text_faint),
            ] {
                assert_eq!(
                    element(&rt, key).text_color,
                    Some(ink),
                    "{key} in the {form:?} form"
                );
            }
            // Rune's own components take the kit the view hands them.
            let try_again = element(&rt, "try-again");
            assert_ne!(
                try_again.fill,
                element(&drawn_in(Theme::NEUTRAL, form), "try-again").fill,
                "the button takes the odd theme's contrast fill"
            );
            assert_eq!(try_again.fill, odd.c.bg_contrast);
        }
    }

    #[test]
    fn code_and_markdown_take_their_colours_from_each_themes_kit() {
        for form in FORMS {
            for theme in [Theme::NEUTRAL, ODD] {
                let styles = styles(theme, form);
                assert_eq!(
                    styles.syntax,
                    SyntaxTheme::from_kit(&styles.kit),
                    "{form:?}"
                );
                assert_eq!(
                    format!("{:?}", styles.markdown),
                    format!("{:?}", MarkdownStyle::from_kit(&styles.kit)),
                    "{form:?}"
                );
            }
            assert_ne!(
                styles(ODD, form).syntax,
                styles(Theme::NEUTRAL, form).syntax
            );
        }
    }

    // ---- The ANSI colours ----

    /// The contrast between two colours as WCAG 2.2 defines it (`(L1 + 0.05) / (L2 + 0.05)`, of relative luminance
    /// from 8-bit sRGB), computed here from each colour as a display is given it rather than taken from Rune.
    fn contrast(a: Color, b: Color) -> f64 {
        let luminance = |c: Color| {
            let hex = c.hex();
            let channel = |at: usize| {
                let v = f64::from(u8::from_str_radix(&hex[at..at + 2], 16).unwrap()) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// WCAG 2.2's success criterion 1.4.3, Contrast (Minimum), level AA: 4.5 to 1 for text of an ordinary size, which
    /// is what a Command's output is.
    const WCAG_AA_TEXT: f64 = 4.5;

    #[test]
    fn the_16_ansi_colours_read_against_each_surface_a_commands_output_may_stand_on() {
        // Where the Transcript stands a Command's output is not yet decided: the window's fill, or the fill Rune
        // gives a code block. Both are held, in both forms of both themes.
        let mut low = Vec::new();
        for (name, theme) in [("neutral", Theme::NEUTRAL), ("odd", ODD)] {
            for form in FORMS {
                let styles = styles(theme, form);
                for (surface, fill) in [
                    ("the window", styles.kit.c.bg_base),
                    ("a code block", styles.kit.c.layer_01),
                ] {
                    assert_eq!(fill.a, 1.0, "{name} {form:?}: {surface} is opaque");
                    for number in 0..16 {
                        let colour = styles.ansi.color(number);
                        assert_eq!(colour.a, 1.0, "{number} is opaque");
                        let ratio = contrast(colour, fill);
                        if ratio < WCAG_AA_TEXT {
                            low.push(format!(
                                "{name} {form:?}, {number} {} on {surface} {}: {ratio:.2}",
                                colour.hex(),
                                fill.hex()
                            ));
                        }
                    }
                }
            }
        }
        assert!(low.is_empty(), "under WCAG AA:\n{}", low.join("\n"));
    }

    #[test]
    fn the_ansi_colours_are_told_apart_and_ordered_as_a_terminal_orders_them() {
        for theme in [Theme::NEUTRAL, ODD] {
            for form in FORMS {
                let ansi = styles(theme, form).ansi;
                let lightness = |n: u8| ansi.color(n).to_oklab()[0];
                assert!(
                    lightness(0) < lightness(8)
                        && lightness(8) < lightness(7)
                        && lightness(7) < lightness(15),
                    "{form:?}: black, bright black, white and bright white grow lighter"
                );
                for a in 0..16 {
                    for b in a + 1..16 {
                        assert_ne!(ansi.color(a), ansi.color(b), "{form:?}: {a} and {b}");
                    }
                }
            }
        }
    }

    // ---- The form ----

    #[test]
    fn a_pinned_form_is_painted_without_reading_the_oss() {
        for (mode, form) in [
            (AppearanceMode::Light, Form::Light),
            (AppearanceMode::Dark, Form::Dark),
        ] {
            assert_eq!(
                super::form(Some(mode), || panic!("{mode:?} read the OS's form")),
                form
            );
            assert_eq!(pinned(Some(mode)), Some(form));
        }
    }

    #[test]
    fn system_and_no_settings_paint_the_oss_form_and_force_nothing() {
        for mode in [Some(AppearanceMode::System), None] {
            assert_eq!(pinned(mode), None, "{mode:?} forces nothing");
            for os in FORMS {
                assert_eq!(form(mode, || os), os, "{mode:?}");
            }
        }
    }

    // ---- The accent ----

    /// Every colour a drawn element takes stays as it is under an odd accent. The focus ring, which the view gives the
    /// kit's colour in place of the accent's, is held by review alone: nothing headless has focus to ring, and Rune
    /// reports no ring's colour.
    #[test]
    fn the_oss_accent_colour_is_not_followed() {
        let colours = |rt: &Runtime<Window>| {
            rt.elements()
                .into_iter()
                .map(|e| (e.path, e.fill, e.border_color, e.text_color))
                .collect::<Vec<_>>()
        };
        for form in FORMS {
            let rt = drawn_in(Theme::NEUTRAL, form);
            let mut accented = drawn_in(Theme::NEUTRAL, form);
            let odd = styles(ODD, form).kit.c.bg_accent;
            accented.set_system_accent(SystemAccent::new(odd, odd));
            accented.frame(0.0);
            assert_eq!(colours(&accented), colours(&rt), "{form:?}");
        }
    }
}
