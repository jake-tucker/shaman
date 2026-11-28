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
//! that, and the view gives Rune the kit's focus ring in place of the one Rune draws in the accent.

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
/// Settings have arrived), the OS's, which `system` reads only then. Where the OS answers none, as a Linux desktop
/// whose portal does not answer, it is dark.
pub(crate) fn form(mode: Option<AppearanceMode>, system: impl FnOnce() -> Option<Form>) -> Form {
    pinned(mode).unwrap_or_else(|| system().unwrap_or(Form::Dark))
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
/// further toward the text and more vivid, and four greys between the background and the text. So each reads against
/// its form's background, and a later theme has them without choosing them.
pub(crate) struct Ansi([Color; 16]);

/// The hues of red, green, yellow, blue, magenta and cyan, in OKLCH degrees.
const HUES: [f32; 6] = [25.0, 145.0, 95.0, 255.0, 330.0, 195.0];

/// How much further toward the text's lightness, and how much more chroma, a bright colour stands from its plain one.
const BRIGHT: (f32, f32) = (0.06, 0.04);

/// Where each grey stands from the background (0) to the text (1), in OKLab lightness, in the dark form: black, bright
/// black, white and bright white. The light form runs them the other way, so black is always the darkest.
const GREYS: [f32; 4] = [0.6, 0.7, 0.88, 1.0];

impl Ansi {
    fn of(kit: &Kit) -> Ansi {
        let text = kit.c.text_base.to_oklab()[0];
        let background = kit.c.bg_base.to_oklab()[0];
        // Rune's own lightness for syntax colours, from the text's.
        let (lightness, chroma) = if kit.dark {
            ((text - 0.16).clamp(0.62, 0.84), 0.1)
        } else {
            ((text + 0.3).clamp(0.38, 0.52), 0.12)
        };
        let toward_text = if kit.dark { 1.0 } else { -1.0 };
        let plain = HUES.map(|hue| oklch(lightness, chroma, hue));
        let bright =
            HUES.map(|hue| oklch(lightness + toward_text * BRIGHT.0, chroma + BRIGHT.1, hue));
        let grey = |at: f32| oklch(background + (text - background) * at, 0.0, 0.0);
        let [black, bright_black, white, bright_white] = if kit.dark {
            GREYS.map(grey)
        } else {
            let [a, b, c, d] = GREYS;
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

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};

    use rune::color::hex;
    use rune::{Env, Runtime, SystemAccent};
    use rune_kit::PaletteSeed;

    use super::*;
    use crate::os::Services;
    use crate::scenes;
    use crate::start::StartRequests;
    use crate::window::{Window, app};
    use shaman_managed_client::channel::Channel;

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

    // ---- The source check ----

    /// Each way Rune lets a kit or a colour be built, as the check knows it, by what it is called.
    ///
    /// The check reads a file's tokens with its comments and string literals left out, and finds:
    /// - a colour's own: a `Color { .. }` literal, any `Color::` item (its constants, `p3`, `p3a`, `from_oklab`,
    ///   `from_oklab_unclamped`, `default`), `Color` renamed by `as` or aliased by `type`;
    /// - the free constructors: `oklch`, `oklcha`, `oklch_wide`, `oklcha_wide` and `rune::color::hex`, named anywhere,
    ///   a `use` among them (the method `.hex()` only writes a colour out);
    /// - a colour mixed from two, `.mix(..)`;
    /// - Rune's core tokens and themes: `tok::` (`tok::theme`, `tok::accent`), `rune::theme` (`for_blend`,
    ///   `srgb_equivalent`) and `rune::Theme`, a `use` of any of them;
    /// - a kit: `Kit::` (`neutral`, `from_palette`, `from_palette_focus`) or a `Kit { .. }` literal, `Kit` renamed,
    ///   `PaletteSeed`, a `Palette` or `StateColors` built, and a role of a kit set (`kit.c.text_base = ..`);
    /// - the rest the theme holds: `SyntaxTheme::` and `MarkdownStyle::` (`neutral`, `from_kit`) or their literals.
    ///
    /// It does not see a colour that comes from `Default::default()` with its type left to inference, nor one built
    /// behind a macro.
    const BUILDS: &str = "a kit or a colour";

    /// How the OS's accent colour is read: `Cx::accent`, `Cx::focus_color`, `rune::system_accent` and `SystemAccent`.
    const ACCENT: &str = "the OS's accent colour";

    /// A token of Rust source, and the line it is on.
    #[derive(Clone, Debug, PartialEq)]
    enum Token {
        Ident(String),
        Punct(char),
    }

    /// `source`'s tokens, with comments, string, byte-string and char literals left out, each with its line.
    fn tokens(source: &str) -> Vec<(usize, Token)> {
        let chars: Vec<char> = source.chars().collect();
        let mut out = Vec::new();
        let (mut i, mut line) = (0, 1);
        let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
        while i < chars.len() {
            let c = chars[i];
            if c == '\n' {
                line += 1;
                i += 1;
            } else if c.is_whitespace() {
                i += 1;
            } else if c == '/' && at(i + 1) == '/' {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            } else if c == '/' && at(i + 1) == '*' {
                let mut depth = 0;
                loop {
                    if at(i) == '/' && at(i + 1) == '*' {
                        depth += 1;
                        i += 2;
                    } else if at(i) == '*' && at(i + 1) == '/' {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else if i >= chars.len() {
                        break;
                    } else {
                        if chars[i] == '\n' {
                            line += 1;
                        }
                        i += 1;
                    }
                }
            } else if c == '"' || ((c == 'b' || c == 'c') && at(i + 1) == '"') {
                i += if c == '"' { 1 } else { 2 };
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    if at(i) == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
                i += 1;
            } else if let Some(hashes) = raw_string(&chars, i) {
                // r"..", r#".."#, br#".."# and the like: skip to the quote closed by as many hashes.
                i += hashes.0;
                let close: Vec<char> = std::iter::once('"')
                    .chain(std::iter::repeat_n('#', hashes.1))
                    .collect();
                while i < chars.len() && !chars[i..].starts_with(&close) {
                    if chars[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
                i += close.len();
            } else if c == '\'' {
                // A char literal ('x', '\n', '\u{..}'), or a lifetime, which stays a token of no account.
                if at(i + 1) == '\\' {
                    // The quote, the backslash and what it escapes, then on to the closing quote.
                    i += 3;
                    while i < chars.len() && chars[i] != '\'' {
                        i += 1;
                    }
                    i += 1;
                } else if at(i + 2) == '\'' {
                    i += 3;
                } else {
                    i += 1;
                }
            } else if c.is_alphanumeric() || c == '_' {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                out.push((line, Token::Ident(ident)));
            } else {
                out.push((line, Token::Punct(c)));
                i += 1;
            }
        }
        out
    }

    /// Where a raw string begins at `i`: how many characters its opening takes, and how many hashes close it.
    fn raw_string(chars: &[char], i: usize) -> Option<(usize, usize)> {
        let mut j = i;
        if chars.get(j) == Some(&'b') || chars.get(j) == Some(&'c') {
            j += 1;
        }
        if chars.get(j) != Some(&'r') {
            return None;
        }
        // Not the tail of an identifier, as in `bar"`.
        if i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_') {
            return None;
        }
        j += 1;
        let hashes = chars[j..].iter().take_while(|c| **c == '#').count();
        (chars.get(j + hashes) == Some(&'"')).then_some((j + hashes + 1 - i, hashes))
    }

    /// What `source` builds of a kit or a colour, and where it reads the OS's accent: each as its line and which.
    fn findings(source: &str) -> Vec<(usize, &'static str)> {
        let tokens = tokens(source);
        let ident = |k: usize| match tokens.get(k) {
            Some((_, Token::Ident(name))) => Some(name.as_str()),
            _ => None,
        };
        let punct =
            |k: usize, c: char| matches!(tokens.get(k), Some((_, Token::Punct(p))) if *p == c);
        let path = |k: usize| punct(k, ':') && punct(k + 1, ':');
        let before_is = |k: usize, c: char| k > 0 && punct(k - 1, c);
        let mut found = Vec::new();
        // Whether the token is in a `use` of Rune's, or in a type alias.
        let (mut in_rune_use, mut in_alias) = (false, false);
        for (k, (line, token)) in tokens.iter().enumerate() {
            let line = *line;
            let Token::Ident(name) = token else {
                if punct(k, ';') {
                    (in_rune_use, in_alias) = (false, false);
                }
                continue;
            };
            // A literal, an item of its own or a rename; a `{` after a return type (`-> rune::Color {`) opens a body.
            let returned = {
                let mut j = k;
                while j >= 3 && path(j - 2) && ident(j - 3).is_some() {
                    j -= 3;
                }
                while j >= 1 && punct(j - 1, '&') {
                    j -= 1;
                }
                j >= 2 && punct(j - 2, '-') && punct(j - 1, '>')
            };
            let next_opens =
                (punct(k + 1, '{') && !returned) || path(k + 1) || ident(k + 1) == Some("as");
            let builds = match name.as_str() {
                "use" => {
                    in_rune_use = matches!(ident(k + 1), Some("rune"))
                        || (path(k + 1) && ident(k + 3) == Some("rune"));
                    false
                }
                "type" => {
                    in_alias = true;
                    false
                }
                "Color" => next_opens || in_alias,
                "oklch" | "oklcha" | "oklch_wide" | "oklcha_wide" => true,
                "hex" => !before_is(k, '.'),
                "mix" => before_is(k, '.') && punct(k + 1, '('),
                "tok" => path(k + 1) || in_rune_use,
                "theme" | "Theme" => {
                    // Rune's, by its path or its `use`; the app's own `theme` module and `Theme` are not.
                    (k >= 3 && path(k - 2) && ident(k - 3) == Some("rune")) || in_rune_use
                }
                "Kit" | "Palette" | "StateColors" | "SyntaxTheme" | "MarkdownStyle" => next_opens,
                "PaletteSeed" | "from_palette" | "from_palette_focus" => true,
                "c" if before_is(k, '.') => {
                    // `kit.c.<role> = ..` or `kit.c.<role>.<part> = ..`, and not `==`.
                    let mut end = k + 1;
                    while punct(end, '.') && ident(end + 1).is_some() {
                        end += 2;
                    }
                    end > k + 1 && punct(end, '=') && !punct(end + 1, '=')
                }
                _ => false,
            };
            if builds {
                found.push((line, BUILDS));
            }
            let accent = match name.as_str() {
                "accent" => before_is(k, '.') && punct(k + 1, '('),
                "focus_color" | "system_accent" | "SystemAccent" => true,
                _ => false,
            };
            if accent {
                found.push((line, ACCENT));
            }
        }
        found
    }

    /// Every Rust file of the crate's own source: `src` and `tests`, under the manifest.
    fn crate_source() -> Vec<PathBuf> {
        fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, files);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for dir in ["src", "tests"] {
            walk(&root.join(dir), &mut files);
        }
        files.sort();
        files
    }

    #[test]
    fn no_file_but_the_themes_builds_a_kit_or_a_colour_and_none_reads_the_accent() {
        let this = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("theme.rs");
        let files = crate_source();
        assert!(
            files.contains(&this),
            "the theme's module is among {files:?}"
        );
        assert!(files.len() > 10, "{files:?}");
        let mut wrong = Vec::new();
        for file in &files {
            let source = std::fs::read_to_string(file).unwrap();
            // The theme's own tests plant an accent to show it is not followed; nothing before them reads one.
            let source = match source.split_once("#[cfg(test)]\npub(crate) mod tests") {
                Some((before, _)) if *file == this => before.to_owned(),
                _ => source,
            };
            for (line, what) in findings(&source) {
                if what == BUILDS && *file == this {
                    continue;
                }
                wrong.push(format!("{}:{line} {what}", file.display()));
            }
        }
        assert!(
            wrong.is_empty(),
            "only theme.rs builds a kit or a colour, and nothing reads the OS's accent:\n{}",
            wrong.join("\n")
        );
    }

    #[test]
    fn the_check_finds_every_way_rune_builds_a_kit_or_a_colour() {
        for planted in [
            "fn f() -> Color { Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 } }",
            "let c = Color { a: 0.5, ..kit.c.text_base };",
            "let c = Color::WHITE;",
            "let c = rune::Color::BLACK;",
            "let c = Color::TRANSPARENT;",
            "let c = Color::p3(1.0, 0.0, 0.0);",
            "let c = Color::p3a(1.0, 0.0, 0.0, 1.0);",
            "let c = Color::from_oklab([0.5, 0.0, 0.0, 1.0]);",
            "let c = Color::from_oklab_unclamped([0.5, 0.0, 0.0, 1.0]);",
            "let c = Color::default();",
            "let c = rune::Color::mix(a, b, 0.5);",
            "use rune::Color as Colour;",
            "type Colour = rune::Color;",
            "let c = oklch(0.5, 0.1, 30.0);",
            "let c = rune::oklcha(0.5, 0.1, 30.0, 1.0);",
            "let c = rune::oklch_wide(0.5, 0.1, 30.0);",
            "let c = oklcha_wide(0.5, 0.1, 30.0, 1.0);",
            "use rune::{El, oklch};",
            "let c = rune::color::hex(\"#ff0000\").unwrap();",
            "use rune::color::hex;",
            "let c = kit.c.text_base.mix(kit.c.bg_base, 0.5);",
            "let c = rune::tok::theme(true).bg;",
            "use rune::tok;",
            "use rune::{El, tok};",
            "let c = rune::tok::accent(0, true);",
            "let c = rune::theme::for_blend(a, b);",
            "use rune::theme::srgb_equivalent;",
            "let t = rune::Theme::from_json(src, true);",
            "use rune::{Theme, El};",
            "let kit = Kit::neutral(true);",
            "let kit = rune_kit::Kit::neutral(false);",
            "let kit = Kit::from_palette(seed);",
            "let kit = rune_kit::Kit::from_palette_focus(seed, focus);",
            "let kit = Kit { dark: true, ..other };",
            "use rune_kit::Kit as K;",
            "let s = PaletteSeed { bg, fg, accent };",
            "let p = Palette { ..kit.c };",
            "let s = StateColors { bg, fg, border, icon };",
            "kit.c.text_base = kit.c.danger.fg;",
            "kit.c.danger.fg = kit.c.text_base;",
            "let s = SyntaxTheme::from_kit(&kit);",
            "let s = rune_kit::syntax::SyntaxTheme::neutral(true);",
            "let m = MarkdownStyle::from_kit(&kit);",
            "let m = rune_kit::MarkdownStyle::neutral(false);",
        ] {
            let found = findings(planted);
            assert!(
                !found.is_empty() && found.iter().all(|f| *f == (1, BUILDS)),
                "{planted:?} builds a kit or a colour: {found:?}"
            );
        }
        for planted in [
            "let c = cx.accent();",
            "let c = cx.focus_color();",
            "let a = rune::system_accent();",
            "rt.set_system_accent(SystemAccent::DEFAULT);",
        ] {
            assert_eq!(
                findings(planted),
                [(1, ACCENT)],
                "{planted:?} reads the accent"
            );
        }
    }

    #[test]
    fn the_check_lets_a_view_read_and_fade_the_themes_colours() {
        let view = r##"
            //! Draws in `Color::WHITE`, which `Kit::neutral` gives, and `oklch(..)` as /* Color { } */ the theme does.
            use rune::{El, Tx, col, row, text};
            use rune_kit::{Button, Kit};
            use crate::theme::{self, Form, Styles, Theme};
            /* A block comment /* nested */ naming Color::BLACK and hex("#fff"). */
            fn band(kit: &Kit, styles: &Styles) -> El {
                let quiet = kit.c.text_base.alpha(0.5);
                let same = kit.c.text_base == kit.c.text_muted;
                let named = kit.c.text_base.hex();
                let theme = Theme::NEUTRAL;
                let built = theme::styles(theme, Form::Dark);
                let said = "Color::WHITE and Kit::neutral(true) and oklch(0.5, 0.1, 30.0)";
                let raw = r#"Color { r: 1.0 } "and" Kit::neutral"#;
                let c = 'c';
                let lifetime: &'static str = "tok::theme";
                text("Shaman").color(kit.c.text_base).fill(kit.c.layer_01).border(1.0, kit.c.danger.fg)
            }
            fn takes(colour: rune::Color) -> rune::Color { colour }
        "##;
        assert_eq!(findings(view), []);
    }

    #[test]
    fn the_check_says_on_which_line() {
        let source = "fn view() {\n    let a = kit.c.text_base;\n    let b = Color::WHITE;\n}\n";
        assert_eq!(findings(source), [(3, BUILDS)]);
    }

    // ---- The second theme ----

    fn drawn_in(theme: Theme, scene: &str, dark: bool) -> Runtime<Window> {
        let (start, _) = StartRequests::channel();
        let mut window = Window::opening(
            Channel::new("debug").unwrap(),
            start,
            Services::recording().0,
        );
        window.theme = theme;
        let size = window.size;
        let mut rt = app(window).headless_runtime(size, Env::new(dark, 2.0));
        let scene = scenes::scene(scene);
        rt.update(move |window, _| scene(window));
        rt.frame(0.0);
        rt
    }

    fn element(rt: &Runtime<Window>, key: &str) -> rune::ElementInfo {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .unwrap_or_else(|| panic!("no element keyed {key:?}"))
    }

    #[test]
    fn a_scene_drawn_in_a_second_theme_takes_its_colours() {
        for (dark, form) in [(false, Form::Light), (true, Form::Dark)] {
            let odd = styles(ODD, form).kit;
            let neutral = styles(Theme::NEUTRAL, form).kit;
            assert_ne!(odd.c.bg_base, neutral.c.bg_base, "the themes differ");
            assert_eq!(odd.dark, dark, "the odd theme's {form:?} form is {form:?}");
            let rt = drawn_in(ODD, "start-failed", dark);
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
            let neutral_rt = drawn_in(Theme::NEUTRAL, "start-failed", dark);
            let try_again = element(&rt, "try-again");
            assert_ne!(
                try_again.fill,
                element(&neutral_rt, "try-again").fill,
                "the button takes the odd theme's contrast fill"
            );
            assert_eq!(try_again.fill, odd.c.bg_contrast);
        }
    }

    #[test]
    fn code_and_markdown_take_their_colours_from_each_themes_kit() {
        for form in [Form::Light, Form::Dark] {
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
    fn the_16_ansi_colours_read_against_each_forms_background() {
        for form in [Form::Light, Form::Dark] {
            let styles = styles(Theme::NEUTRAL, form);
            let background = styles.kit.c.bg_base;
            let mut low = Vec::new();
            for number in 0..16 {
                let colour = styles.ansi.color(number);
                assert_eq!(colour.a, 1.0, "{number} is opaque");
                let ratio = contrast(colour, background);
                if ratio < WCAG_AA_TEXT {
                    low.push(format!("{number} {} at {ratio:.2}", colour.hex()));
                }
            }
            assert!(
                low.is_empty(),
                "in the {form:?} form, against {}: {low:?}",
                background.hex()
            );
        }
    }

    #[test]
    fn the_ansi_colours_are_told_apart_and_ordered_as_a_terminal_orders_them() {
        for form in [Form::Light, Form::Dark] {
            let ansi = styles(Theme::NEUTRAL, form).ansi;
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

    #[test]
    fn a_later_theme_has_its_ansi_colours_without_choosing_them() {
        for form in [Form::Light, Form::Dark] {
            let odd = styles(ODD, form);
            let neutral = styles(Theme::NEUTRAL, form);
            assert_ne!(odd.ansi.color(15), neutral.ansi.color(15), "{form:?}");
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
    fn system_and_no_settings_paint_the_oss_form_and_dark_where_it_answers_none() {
        for mode in [Some(AppearanceMode::System), None] {
            assert_eq!(pinned(mode), None, "{mode:?} forces nothing");
            for os in [Form::Light, Form::Dark] {
                assert_eq!(form(mode, || Some(os)), os, "{mode:?}");
            }
            // A Linux desktop whose portal does not answer.
            assert_eq!(form(mode, || None), Form::Dark, "{mode:?}");
        }
    }

    // ---- The accent ----

    #[test]
    fn the_oss_accent_colour_is_not_followed() {
        let colours = |rt: &Runtime<Window>| {
            rt.elements()
                .into_iter()
                .map(|e| (e.path, e.fill, e.border_color, e.text_color))
                .collect::<Vec<_>>()
        };
        for dark in [false, true] {
            let rt = drawn_in(Theme::NEUTRAL, "start-failed", dark);
            let mut accented = drawn_in(Theme::NEUTRAL, "start-failed", dark);
            let odd = styles(ODD, Form::of_dark(dark)).kit.c.bg_accent;
            accented.set_system_accent(SystemAccent::new(odd, odd));
            accented.frame(0.0);
            assert_eq!(colours(&accented), colours(&rt), "dark: {dark}");
        }
    }
}
