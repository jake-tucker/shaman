//! A check over the desktop app's own source: no file but the theme's module, `src/theme.rs`, builds a kit or a
//! colour, and no code but a test's reads the OS's accent colour, which the app does not follow.
//!
//! It reads every Rust file the crate holds as tokens, with comments and string, byte-string and char literals left
//! out, so what a comment or a string says of a colour is no finding, and a checkout whose line endings were turned to
//! CRLF reads as one whose were not.

use std::path::{Path, PathBuf};

/// Each way Rune lets a kit or a colour be built, as the check knows it, by what it is called:
/// - a colour's own: a `Color { .. }` literal, any `Color::` item (its constants, `p3`, `p3a`, `from_oklab`,
///   `from_oklab_unclamped`, `default`, `mix`), `Color` renamed by `as`, or a `type` alias that is `Color`;
/// - the free constructors `oklch`, `oklcha`, `oklch_wide` and `oklcha_wide`, named anywhere, and `rune::color::hex`,
///   called, named by its path or taken in a `use` of Rune's (the method `.hex()` only writes a colour out);
/// - a colour mixed from two, `.mix(..)`;
/// - `rune_kit::Hsv` (`Hsv::new`, `Hsv::from_hex`, `Hsv::from_srgb8`) and its `.to_color()`;
/// - colours parsed from CSS, `rune_kit::css` (`box_shadows`);
/// - Rune's core tokens and themes: `tok::` (`tok::theme`, `tok::accent`), `rune::theme` (`for_blend`,
///   `srgb_equivalent`) and `rune::Theme` (`from_json`), by their path or a `use` of Rune's, Rune named by any alias;
/// - the OS's contrast-theme colours, `Cx::system_contrast` and `SystemContrast`, which are not the theme's: the theme
///   is where they would come in;
/// - a kit: `Kit::` (`neutral`, `from_palette`, `from_palette_focus`) or a `Kit { .. }` literal, `Kit` renamed,
///   `PaletteSeed`, a `Palette` or `StateColors` built, and a role of a kit set (`kit.c.text_base = ..`);
/// - the rest the theme holds: `SyntaxTheme::` and `MarkdownStyle::` (`neutral`, `from_kit`) or their literals.
///
/// It does not see a colour that comes from `Default::default()` with its type left to inference, one built behind a
/// macro, or one a Rune method composes from colours it is handed (a kit's own helpers), and it takes a `type` alias
/// that holds `Color` among other things (`fn(&Kit) -> Color`) for no colour.
const BUILDS: &str = "a kit or a colour";

/// How the OS's accent colour is read: `Cx::accent()`, `Cx::focus_color`, `rune::system_accent` and `SystemAccent`.
/// A `#[cfg(test)]` module, in the file it gates, may set one to show it is not followed. (A builder's `.accent(x)`,
/// which takes a colour, is not a read.)
const ACCENT: &str = "the OS's accent colour";

/// A token of Rust source.
#[derive(Clone, Debug, PartialEq)]
enum Token {
    Ident(String),
    Punct(char),
}

/// `source`'s tokens, each with its line, leaving out comments, string, byte-string and char literals and lifetimes.
/// Any whitespace, `\r` among it, only separates tokens.
fn tokens(source: &str) -> Vec<(usize, Token)> {
    let chars: Vec<char> = source.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = Vec::new();
    let (mut i, mut line) = (0, 1);
    // Moves past one character, counting the lines it ends.
    let step = |i: &mut usize, line: &mut usize| {
        if at(*i) == '\n' {
            *line += 1;
        }
        *i += 1;
    };
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            step(&mut i, &mut line);
        } else if c == '/' && at(i + 1) == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == '*' {
            let mut depth = 0;
            while i < chars.len() {
                if at(i) == '/' && at(i + 1) == '*' {
                    depth += 1;
                    i += 2;
                } else if at(i) == '*' && at(i + 1) == '/' {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    step(&mut i, &mut line);
                }
            }
        } else if c == '"' || ((c == 'b' || c == 'c') && at(i + 1) == '"') {
            i += if c == '"' { 1 } else { 2 };
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    i += 1;
                }
                step(&mut i, &mut line);
            }
            i += 1;
        } else if let Some((opening, hashes)) = raw_string(&chars, i) {
            // r"..", r#".."#, br#".."# and the like: on to the quote closed by as many hashes.
            i += opening;
            let close: Vec<char> = std::iter::once('"')
                .chain(std::iter::repeat_n('#', hashes))
                .collect();
            while i < chars.len() && !chars[i..].starts_with(&close) {
                step(&mut i, &mut line);
            }
            i += close.len();
        } else if c == '\'' {
            if at(i + 1) == '\\' {
                // A char literal escaped ('\n', '\'', '\u{..}'): the quote, the backslash and what it escapes, then
                // on to the closing quote.
                i += 3;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if at(i + 2) == '\'' {
                i += 3;
            } else {
                // A lifetime, of no account.
                i += 1;
                while i < chars.len() && is_ident(chars[i]) {
                    i += 1;
                }
            }
        } else if is_ident(c) {
            let start = i;
            while i < chars.len() && is_ident(chars[i]) {
                i += 1;
            }
            out.push((line, Token::Ident(chars[start..i].iter().collect())));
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
    if matches!(chars.get(j), Some('b' | 'c')) {
        j += 1;
    }
    if chars.get(j) != Some(&'r') {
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
    let punct = |k: usize, c: char| matches!(tokens.get(k), Some((_, Token::Punct(p))) if *p == c);
    let path = |k: usize| punct(k, ':') && punct(k + 1, ':');
    let before_is = |k: usize, c: char| k > 0 && punct(k - 1, c);
    // Back from `k` over a path's leading segments (`rune::`, `rune_kit::syntax::`), to where the path begins.
    let path_start = |mut k: usize| {
        while k >= 3 && path(k - 2) && ident(k - 3).is_some() {
            k -= 3;
        }
        k
    };
    // Rune, by its name and every alias it is taken under (`use rune as r;`, `extern crate rune as r;`).
    let mut rune = vec!["rune"];
    for k in 0..tokens.len() {
        if ident(k) == Some("rune")
            && ident(k + 1) == Some("as")
            && let Some(alias) = ident(k + 2)
        {
            rune.push(alias);
        }
    }
    let is_rune = |k: usize| ident(k).is_some_and(|name| rune.contains(&name));
    let tests = test_modules(&tokens);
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
        // A `{` after a return type (`-> &'a rune::Color {`) opens a body, not a literal.
        let returned = {
            let mut j = path_start(k);
            while j >= 1 && (punct(j - 1, '&') || ident(j - 1) == Some("mut")) {
                j -= 1;
            }
            j >= 2 && punct(j - 2, '-') && punct(j - 1, '>')
        };
        // A literal, an item of its own or a rename.
        let built = (punct(k + 1, '{') && !returned) || path(k + 1) || ident(k + 1) == Some("as");
        // After Rune's name, as in `rune::theme`.
        let of_rune = k >= 3 && path(k - 2) && is_rune(k - 3);
        let builds = match name.as_str() {
            "use" => {
                in_rune_use = is_rune(k + 1) || (path(k + 1) && is_rune(k + 3));
                false
            }
            "type" => {
                in_alias = true;
                false
            }
            // In an alias, only where the alias is `Color` itself: `type Ink = rune::Color;`.
            "Color" => built || (in_alias && punct(k + 1, ';') && before_is(path_start(k), '=')),
            "oklch" | "oklcha" | "oklch_wide" | "oklcha_wide" => true,
            "hex" => {
                let defined = k >= 1 && ident(k - 1) == Some("fn");
                (k >= 2 && path(k - 2))
                    || in_rune_use
                    || (punct(k + 1, '(') && !before_is(k, '.') && !defined)
            }
            "mix" | "to_color" => before_is(k, '.') && punct(k + 1, '('),
            "Hsv" | "box_shadows" | "system_contrast" | "SystemContrast" => true,
            "css" => path(k + 1),
            "tok" => path(k + 1) || in_rune_use,
            // Rune's, by its path or its `use`; the app's own `theme` module and `Theme` are not.
            "theme" | "Theme" => of_rune || in_rune_use,
            "Kit" | "Palette" | "StateColors" | "SyntaxTheme" | "MarkdownStyle" => built,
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
            "accent" => before_is(k, '.') && punct(k + 1, '(') && punct(k + 2, ')'),
            "focus_color" | "system_accent" | "SystemAccent" => true,
            _ => false,
        };
        if accent && !tests.iter().any(|range| range.contains(&k)) {
            found.push((line, ACCENT));
        }
    }
    found
}

/// The tokens of each `#[cfg(test)]` module written out in its file (`#[cfg(test)] mod tests { .. }`), by index.
fn test_modules(tokens: &[(usize, Token)]) -> Vec<std::ops::Range<usize>> {
    let is = |k: usize, want: &Token| tokens.get(k).is_some_and(|(_, t)| t == want);
    let punct = |c| Token::Punct(c);
    let word = |w: &str| Token::Ident(w.to_owned());
    let attribute = [
        punct('#'),
        punct('['),
        word("cfg"),
        punct('('),
        word("test"),
        punct(')'),
        punct(']'),
    ];
    let mut ranges = Vec::new();
    for k in 0..tokens.len() {
        if !attribute.iter().enumerate().all(|(n, t)| is(k + n, t)) {
            continue;
        }
        // Past the attribute and any visibility (`pub`, `pub(crate)`), to `mod name {`.
        let mut j = k + attribute.len();
        if is(j, &word("pub")) {
            j += 1;
            if is(j, &punct('(')) {
                while j < tokens.len() && !is(j, &punct(')')) {
                    j += 1;
                }
                j += 1;
            }
        }
        if !(is(j, &word("mod")) && is(j + 2, &punct('{'))) {
            continue;
        }
        let mut depth = 0;
        for end in j + 2..tokens.len() {
            if is(end, &punct('{')) {
                depth += 1;
            } else if is(end, &punct('}')) {
                depth -= 1;
                if depth == 0 {
                    ranges.push(k..end + 1);
                    break;
                }
            }
        }
    }
    ranges
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// Every Rust file the crate holds, wherever under its manifest (`src`, `tests`, and any `examples`, `benches` or
/// `build.rs` it comes to hold), leaving out what Cargo builds into it and what is hidden.
fn crate_source() -> Vec<PathBuf> {
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy();
            if name.starts_with('.') || name == "target" {
                continue;
            }
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(root(), &mut files);
    files.sort();
    files
}

#[test]
fn no_file_but_the_themes_builds_a_kit_or_a_colour_and_no_code_reads_the_accent() {
    let theme = root().join("src").join("theme.rs");
    let files = crate_source();
    for file in [
        &theme,
        &root().join("src").join("lib.rs"),
        &root().join("tests").join("source.rs"),
    ] {
        assert!(
            files.contains(file),
            "{} is among {files:?}",
            file.display()
        );
    }
    let mut wrong = Vec::new();
    for file in &files {
        let source = std::fs::read_to_string(file).unwrap();
        for (line, what) in findings(&source) {
            if what == BUILDS && *file == theme {
                continue;
            }
            wrong.push(format!("{}:{line} {what}", file.display()));
        }
    }
    assert!(
        wrong.is_empty(),
        "only src/theme.rs builds a kit or a colour, and no code but a test's reads the OS's accent:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn each_file_reads_the_same_with_its_line_endings_turned_to_crlf() {
    // As a checkout on Windows may turn them.
    for file in crate_source() {
        let source = std::fs::read_to_string(&file)
            .unwrap()
            .replace("\r\n", "\n");
        assert_eq!(
            findings(&source.replace('\n', "\r\n")),
            findings(&source),
            "{}",
            file.display()
        );
    }
    let source = "fn view() {\n    // Color::WHITE\n    let c = Color::WHITE;\n}\n\
                  #[cfg(test)]\nmod tests {\n    use rune::SystemAccent;\n}\n";
    let crlf = source.replace('\n', "\r\n");
    assert_eq!(findings(&crlf), [(3, BUILDS)]);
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
        "use rune::color::{hex, srgb_decode};",
        "let parse = rune::color::hex;",
        "let c = hex(\"#ff0000\").unwrap();",
        "let c = kit.c.text_base.mix(kit.c.bg_base, 0.5);",
        "let c = Hsv::from_hex(\"#ff0000\").unwrap().to_color();",
        "let c = rune_kit::Hsv::new(0.0, 1.0, 1.0).to_color();",
        "let c: rune::Color = rune_kit::Hsv::from_srgb8([255, 0, 0]).into();",
        "let c = hsv.to_color();",
        "let s = rune_kit::css::box_shadows(\"0 1px 2px rgba(0, 0, 0, 0.2)\", |c| c);",
        "use rune_kit::css::box_shadows;",
        "let c = rune::tok::theme(true).bg;",
        "use rune::tok;",
        "use rune::{El, tok};",
        "let c = rune::tok::accent(0, true);",
        "let c = rune::theme::for_blend(a, b);",
        "use rune::theme::srgb_equivalent;",
        "let t = rune::Theme::from_json(src, true);",
        "use rune::{Theme, El};",
        "use rune as r; let c = r::theme::for_blend(a, b);",
        "extern crate rune as r; let t = r::Theme::from_json(src, true);",
        "use rune as r; use r::tok;",
        "let contrast = cx.system_contrast();",
        "fn paint(c: rune::SystemContrast) {}",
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
        // A test module in a file of its own is not seen as one.
        "#[cfg(test)]\nmod tests;\nfn f() { let c = cx.accent(); }",
    ] {
        let found = findings(planted);
        assert!(
            !found.is_empty() && found.iter().all(|(_, what)| *what == ACCENT),
            "{planted:?} reads the accent: {found:?}"
        );
    }
}

#[test]
fn the_check_lets_a_view_read_and_fade_the_themes_colours() {
    let view = r##"
        //! Draws in `Color::WHITE`, which `Kit::neutral` gives, and `oklch(..)` as /* Color { } */ the theme does.
        use rune::{El, Tx, col, row, text};
        use rune_kit::{Button, Card, Kit};
        use crate::theme::{self, Form, Styles, Theme};
        /* A block comment /* nested */ naming Color::BLACK and hex("#fff"). */
        type Paint = fn(&Kit) -> Color;
        fn band(kit: &Kit, styles: &Styles) -> El {
            let quiet = kit.c.text_base.alpha(0.5);
            let same = kit.c.text_base == kit.c.text_muted;
            let named = kit.c.text_base.hex();
            let hex = digest.to_string();
            let theme = Theme::NEUTRAL;
            let built = theme::styles(theme, Form::Dark);
            let said = "Color::WHITE and Kit::neutral(true) and oklch(0.5, 0.1, 30.0)";
            let raw = r#"Color { r: 1.0 } "and" Kit::neutral"#;
            let c = 'c';
            let quote = '\'';
            let lifetime: &'static str = "tok::theme";
            let card = Card::new().accent(kit.c.warning.icon);
            text("Shaman").color(kit.c.text_base).fill(kit.c.layer_01).border(1.0, kit.c.danger.fg)
        }
        fn hex(digest: &[u8]) -> String { String::new() }
        fn takes(colour: rune::Color) -> rune::Color { colour }
        fn role<'a>(kit: &'a Kit) -> &'a Color { &kit.c.text_base }
        fn role_mut(kit: &mut Kit) -> &mut rune::Color { &mut kit.c.text_base }
        #[cfg(test)]
        pub(crate) mod tests {
            use rune::SystemAccent;
            fn odd(rt: &mut Runtime) { rt.set_system_accent(SystemAccent::DEFAULT); }
        }
    "##;
    assert_eq!(findings(view), []);
}

#[test]
fn the_check_says_on_which_line() {
    let source = "fn view() {\n    let a = kit.c.text_base;\n    let b = Color::WHITE;\n}\n";
    assert_eq!(findings(source), [(3, BUILDS)]);
}
