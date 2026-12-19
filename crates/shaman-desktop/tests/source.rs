//! A check over the desktop app's own source: no file but the theme's module, `src/theme.rs`, builds a kit or a
//! colour, and no code but a test's reads the OS's accent colour, which the app does not follow.
//!
//! It reads every Rust file the crate holds as tokens, with comments and string, byte-string and char literals left
//! out, so what a comment or a string says of a colour is no finding, and a checkout whose line endings were turned to
//! CRLF reads as one whose were not.

use std::path::{Path, PathBuf};

/// What the check finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Finding {
    /// A kit or a colour built, each way Rune lets one be built as the check knows it, by what it is called:
    /// - a colour's own: a `Color { .. }` literal, any `Color::` or `<Color>::` item (its constants, `p3`, `p3a`,
    ///   `from_oklab`, `from_oklab_unclamped`, `default`, `mix`), and the same of any name `Color` is taken under, by
    ///   `as` or by a `type` alias that is `Color` itself;
    /// - the free constructors `oklch`, `oklcha`, `oklch_wide` and `oklcha_wide`, named anywhere, and `rune::color::hex`,
    ///   called, named by its path or taken in a `use` of Rune's (the method `.hex()` only writes a colour out, and a
    ///   file's own `fn hex` is its own);
    /// - a colour mixed from two, `.mix(..)`;
    /// - `rune_kit::Hsv` (`Hsv::new`, `Hsv::from_hex`, `Hsv::from_srgb8`) and its `.to_color()`;
    /// - colours parsed from CSS, `rune_kit::css` (`box_shadows`);
    /// - Rune's core tokens and themes: `tok::` (`tok::theme`, `tok::accent`), `rune::theme` (`for_blend`,
    ///   `srgb_equivalent`) and `rune::Theme` (`from_json`), by their path, a `use` of Rune's, or after `use rune::*;`,
    ///   Rune named by any alias;
    /// - the OS's contrast-theme colours, `Cx::system_contrast` and `SystemContrast`, which are not the theme's: the
    ///   theme is where they would come in;
    /// - a kit: `Kit::` (`neutral`, `from_palette`, `from_palette_focus`) or a `Kit { .. }` literal, under any name it
    ///   is taken under, `PaletteSeed`, a `Palette` or `StateColors` built, a role of a kit set or changed in place
    ///   (`kit.c.text_base = ..`, `kit.c.text_base.a *= 0.5`), and a kit's form set (`kit.dark = ..`);
    /// - the rest the theme holds: `SyntaxTheme::` and `MarkdownStyle::` (`neutral`, `from_kit`) or their literals.
    ///
    /// It does not see a colour that comes from `Default::default()` with its type left to inference, one built
    /// behind a macro, one a Rune method composes from colours it is handed (a kit's own helpers), or a role set on a
    /// palette copied out of a kit (`let mut p = kit.c; p.text_base = ..`). It finds what is no colour where a name
    /// stands for two things: `.mix(..)`, a field `c` of a role's shape set (`x.c.y = ..`) and a field `dark` set, on
    /// whatever has them; the app's own `theme::` and `Theme::` in a file that takes all of Rune with `use rune::*;`;
    /// and a path through a name a `type` alias made of `Color` or `Kit`, wherever else that name is used.
    Builds,
    /// The OS's accent colour read: `Cx::accent()` or `Cx::accent(cx)`, `Cx::focus_color`, `rune::system_accent` and
    /// `SystemAccent`. A `#[cfg(test)]` module, in the file it gates, may set one to show it is not followed; one in a
    /// file of its own (`#[cfg(test)] mod tests;`) is not seen as one. A builder's `.accent(x)`, which takes a colour,
    /// is not a read.
    Accent,
}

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
fn findings(source: &str) -> Vec<(usize, Finding)> {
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
    // What a colour or a theme's value is built from, by every name it is taken under: renamed by `as`, or by a
    // `type` alias that is the type itself (`type Ink = rune::Color;`).
    let mut built_from = vec![
        "Color",
        "Kit",
        "Palette",
        "StateColors",
        "SyntaxTheme",
        "MarkdownStyle",
    ];
    for k in 0..tokens.len() {
        let taken = match (ident(k), ident(k + 1), ident(k + 2)) {
            (Some(name), Some("as"), Some(alias)) if built_from.contains(&name) => Some(alias),
            (Some("type"), Some(alias), _) if punct(k + 2, '=') => {
                let end = (k + 3..tokens.len()).find(|&j| punct(j, ';'));
                end.filter(|&end| path_start(end - 1) == k + 3)
                    .and_then(|end| ident(end - 1))
                    .filter(|name| built_from.contains(name))
                    .map(|_| alias)
            }
            _ => None,
        };
        built_from.extend(taken);
    }
    // Whether the file takes all of Rune (`use rune::*;`), and holds a `hex` of its own.
    let takes_all_of_rune = (0..tokens.len())
        .any(|k| ident(k) == Some("use") && is_rune(k + 1) && path(k + 2) && punct(k + 4, '*'));
    let own_hex = (0..tokens.len()).any(|k| ident(k) == Some("fn") && ident(k + 1) == Some("hex"));
    let tests = test_modules(&tokens);
    let mut found = Vec::new();
    // Whether the token is in a `use` of Rune's.
    let mut in_rune_use = false;
    for (k, (line, token)) in tokens.iter().enumerate() {
        let line = *line;
        let Token::Ident(name) = token else {
            if punct(k, ';') {
                in_rune_use = false;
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
        // A literal, or an item of its own (`Color::WHITE`, `<Color>::WHITE`).
        let built = (punct(k + 1, '{') && !returned)
            || path(k + 1)
            || (before_is(path_start(k), '<') && punct(k + 1, '>') && path(k + 2));
        // After Rune's name, as in `rune::theme`.
        let of_rune = k >= 3 && path(k - 2) && is_rune(k - 3);
        // Set, or changed in place, as in `= ..` and `*= ..`, and not compared, as in `==`.
        let set_at = |at: usize| {
            (punct(at, '=') && !punct(at + 1, '='))
                || (['+', '-', '*', '/', '%'].iter().any(|&op| punct(at, op)) && punct(at + 1, '='))
        };
        let builds = match name.as_str() {
            "use" => {
                in_rune_use = is_rune(k + 1) || (path(k + 1) && is_rune(k + 3));
                false
            }
            "oklch" | "oklcha" | "oklch_wide" | "oklcha_wide" => true,
            "hex" => {
                (k >= 2 && path(k - 2))
                    || in_rune_use
                    || (punct(k + 1, '(') && !before_is(k, '.') && !own_hex)
            }
            "mix" | "to_color" => before_is(k, '.') && punct(k + 1, '('),
            "Hsv" | "box_shadows" | "system_contrast" | "SystemContrast" => true,
            "css" => path(k + 1),
            "tok" => path(k + 1) || in_rune_use,
            // Rune's, by its path, its `use` or a file that takes all of it; the app's own `theme` and `Theme` are not.
            "theme" | "Theme" => of_rune || in_rune_use || (takes_all_of_rune && path(k + 1)),
            "PaletteSeed" | "from_palette" | "from_palette_focus" => true,
            "c" if before_is(k, '.') => {
                // `kit.c.<role> = ..`, `kit.c.<role>.<part> *= ..`.
                let mut end = k + 1;
                while punct(end, '.') && ident(end + 1).is_some() {
                    end += 2;
                }
                end > k + 1 && set_at(end)
            }
            "dark" => before_is(k, '.') && set_at(k + 1),
            name if built_from.contains(&name) => built,
            _ => false,
        };
        if builds {
            found.push((line, Finding::Builds));
        }
        let accent = match name.as_str() {
            "accent" => {
                let read = before_is(k, '.') && punct(k + 1, '(') && punct(k + 2, ')');
                let by_path = k >= 3 && path(k - 2) && ident(k - 3) == Some("Cx");
                read || by_path
            }
            "focus_color" | "system_accent" | "SystemAccent" => true,
            _ => false,
        };
        if accent && !tests.iter().any(|range| range.contains(&k)) {
            found.push((line, Finding::Accent));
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
/// `build.rs` it comes to hold), leaving out a build directory Cargo keeps beside the manifest and what is hidden.
fn crate_source() -> Vec<PathBuf> {
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let hidden = path.file_name().unwrap().to_string_lossy().starts_with('.');
            if hidden || path == root().join("target") {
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
            if what == Finding::Builds && *file == theme {
                continue;
            }
            wrong.push(format!("{}:{line} {what:?}", file.display()));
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
    assert_eq!(findings(&crlf), [(3, Finding::Builds)]);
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
        "use rune::Color as Colour; let c = Colour::WHITE;",
        "type Colour = rune::Color; let c = Colour { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };",
        "let c = <Color>::WHITE;",
        "let c = <rune::Color>::default();",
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
        "use rune_kit::Kit as K; let k = K::neutral(true);",
        "type K = rune_kit::Kit; let k = K::neutral(true);",
        "kit.dark = true;",
        "kit.c.text_base.a *= 0.5;",
        "kit.c.danger.fg += other;",
        "use rune::*; let t = Theme::from_json(src, true);",
        "use rune::*; let c = theme::for_blend(a, b);",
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
            !found.is_empty() && found.iter().all(|f| *f == (1, Finding::Builds)),
            "{planted:?} builds a kit or a colour: {found:?}"
        );
    }
    for planted in [
        "let c = cx.accent();",
        "let c = Cx::accent(cx);",
        "let c = cx.focus_color();",
        "let a = rune::system_accent();",
        "rt.set_system_accent(SystemAccent::DEFAULT);",
        // A test module in a file of its own is not seen as one.
        "#[cfg(test)]\nmod tests;\nfn f() { let c = cx.accent(); }",
    ] {
        let found = findings(planted);
        assert!(
            !found.is_empty() && found.iter().all(|(_, what)| *what == Finding::Accent),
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
        fn digest(bytes: &[u8]) -> String { hex(bytes) }
        impl Iterator for Inks { type Item = Color; fn next(&mut self) -> Option<Color> { None } }
        use rune::Color as Ink;
        fn ink(c: Ink) -> Ink { c }
        fn faded(kit: &Kit) -> f32 { kit.c.text_base.a * 0.5 }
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
    assert_eq!(findings(source), [(3, Finding::Builds)]);
}

/// What would keep the app running once its window closes, or intercept the close, at Rune's pin: an app that runs
/// on with no window (`keep_running`, and `windowless`, which implies it), a close asked first and deferred
/// (`on_close_request`), a quit asked first and deferred (`on_quit_request`), work done as the window closes or the app
/// quits (`on_close`, `on_quit`), and a window hidden rather than closed (`hide`). A kit overlay's own dismissal, a
/// menu put away by Escape or a press outside it, is named `on_close` too, so the app takes it through
/// `on_close_tx`, which this does not name — except for `rune_kit::Preview`, whose sole dismissal hook is
/// `Preview::on_close`, called explicitly via UFCS (`Preview::on_close(...)`) so `App::on_close` / `.on_close(` remain
/// forbidden everywhere.
const OUTLIVES_ITS_WINDOW: [&str; 7] = [
    "keep_running",
    "windowless",
    "on_close_request",
    "on_quit_request",
    "on_close",
    "on_quit",
    "hide",
];

/// Whether token `index` in `tokens` is an explicit UFCS `Preview::on_close` or
/// `SharedWindowSpec::on_close` call (secondary shared windows never outlive the primary window).
fn is_preview_on_close(tokens: &[(usize, Token)], index: usize) -> bool {
    index >= 3
        && matches!(
            &tokens[index - 3].1,
            Token::Ident(name) if name == "Preview" || name == "SharedWindowSpec"
        )
        && tokens[index - 2].1 == Token::Punct(':')
        && tokens[index - 1].1 == Token::Punct(':')
        && matches!(&tokens[index].1, Token::Ident(name) if name == "on_close")
}

/// What would stop the app's Server, in `shaman-managed-client`: a stop asked of it (`stop_server`), one recorded for
/// a Channel with none serving (`stop_with_no_server`), and a stop recorded by hand (`record_stop`).
const STOPS_ITS_SERVER: [&str; 3] = ["stop_server", "stop_with_no_server", "record_stop"];

/// Closing the window quits the app and leaves its Server running. Rune ends `App::run` when its one window closes,
/// unless the app has it otherwise, and `main` returns once it has, letting go of the start; `tests/server.rs` holds
/// that a start let go of leaves the Server it launched serving. This holds that no code of the app's names what would
/// have it otherwise ([`OUTLIVES_ITS_WINDOW`]) or what would stop its Server ([`STOPS_ITS_SERVER`]), and that no
/// string of it names the route a stop is asked by. It reads names, not what code does: it cannot see one of these
/// reached under another name (an alias, a macro, a function of another crate that calls it), nor a request built
/// from parts. It holds every file of `src/` to it but `src/served.rs`, the tests that stop their own Server by hand as
/// its user would.
#[test]
fn closing_the_window_quits_the_app_and_asks_nothing_of_its_server() {
    let mut wrong = Vec::new();
    for file in crate_source() {
        if !file.starts_with(root().join("src")) || file == root().join("src").join("served.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&file).unwrap();
        let file_tokens = tokens(&source);
        for (index, (line, token)) in file_tokens.iter().enumerate() {
            if let Token::Ident(name) = token
                && (OUTLIVES_ITS_WINDOW.contains(&name.as_str())
                    || STOPS_ITS_SERVER.contains(&name.as_str()))
                && !is_preview_on_close(&file_tokens, index)
            {
                wrong.push(format!("{}:{line} {name}", file.display()));
            }
        }
        for (at, text) in source.lines().enumerate() {
            if text.contains("/server/stop") {
                wrong.push(format!("{}:{} the stop's route", file.display(), at + 1));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "the app outlives its window, or stops its Server:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn preview_ufcs_on_close_is_permitted_while_method_on_close_stays_forbidden() {
    let allowed = tokens("let preview = Preview::on_close(preview, Window::close_viewer);");
    assert!(
        allowed
            .iter()
            .enumerate()
            .filter(|(_, (_, tok))| matches!(tok, Token::Ident(name) if name == "on_close"))
            .all(|(index, _)| is_preview_on_close(&allowed, index))
    );
    for forbidden in ["app.on_close(|_, _| {});", "App::on_close(app, |_, _| {});"] {
        let toks = tokens(forbidden);
        assert!(
            toks.iter().enumerate().any(
                |(index, (_, tok))| matches!(tok, Token::Ident(name) if name == "on_close")
                    && !is_preview_on_close(&toks, index)
            ),
            "{forbidden} must remain forbidden"
        );
    }
}
