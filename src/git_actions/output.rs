//! What a Git hook or Git itself wrote, as it is shown to anyone, and what a
//! Repository holds, as a Provider is sent it to write from: with no control
//! sequence a terminal would act on, nothing that turns text around, and no
//! credential in it. A hook's output goes to every Client following an action,
//! a Peer's among them, so it is cleaned as it is read, before it is kept.

/// What stands where a credential was.
const REDACTED: &str = "***";
/// The shortest value of a secret variable that is looked for: a shorter one
/// would be found all over ordinary words.
const SHORTEST_SECRET: usize = 8;
/// What the name of a variable holding a secret has in it.
const SECRET_NAMES: [&str; 8] = [
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "API_KEY",
    "ACCESS_KEY",
    "PRIVATE_KEY",
];
/// How the tokens of well-known services begin, and the fewest characters that
/// follow in one.
const TOKENS: [(&str, usize); 18] = [
    ("ghp_", 16),
    ("gho_", 16),
    ("ghu_", 16),
    ("ghs_", 16),
    ("ghr_", 16),
    ("github_pat_", 16),
    ("glpat-", 16),
    ("npm_", 20),
    ("pypi-", 20),
    ("xoxa-", 10),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("xoxr-", 10),
    ("xoxs-", 10),
    ("AKIA", 16),
    ("ASIA", 16),
    ("AIza", 30),
    ("sk-", 20),
];

/// The secrets looked for by their very value: those this Server's own
/// environment holds, which its hooks are started with and may well print.
#[derive(Clone, Default)]
pub(crate) struct Secrets(Vec<String>);

impl Secrets {
    /// The values of the variables of this process named as secrets are.
    pub(crate) fn of_environment() -> Self {
        Self::among(std::env::vars_os().filter_map(|(name, value)| {
            Some((name.into_string().ok()?, value.into_string().ok()?))
        }))
    }

    pub(crate) fn among(variables: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut values = variables
            .into_iter()
            .filter(|(name, value)| {
                let name = name.to_ascii_uppercase();
                value.trim().len() >= SHORTEST_SECRET
                    && SECRET_NAMES.iter().any(|secret| name.contains(secret))
            })
            .map(|(_, value)| value.trim().to_owned())
            .collect::<Vec<_>>();
        // The longest first, so one holding another goes whole.
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values.dedup();
        Self(values)
    }

    /// `text` as anyone may be shown it.
    pub(crate) fn clean(&self, text: &str) -> String {
        let mut within_key = false;
        let mut cleaned = text
            .lines()
            .map(|line| self.clean_line(line, &mut within_key))
            .collect::<Vec<_>>()
            .join("\n");
        if text.ends_with('\n') {
            cleaned.push('\n');
        }
        cleaned
    }

    /// One `line` of text as anyone may be shown it. `within_key` is kept from
    /// each line to the next, and says whether a private key has begun and not
    /// ended: no line of one shows what it is. One that never says it ends has
    /// ended by the first line that reads as none of it.
    pub(crate) fn clean_line(&self, line: &str, within_key: &mut bool) -> String {
        let mut text = plain(line);
        let marks_key = text.contains("PRIVATE KEY") && text.contains("-----");
        if marks_key {
            *within_key = text.contains("-----BEGIN") && !text.contains("-----END");
            return REDACTED.to_owned();
        }
        // A diff may skip over the middle of one.
        if *within_key && !text.starts_with("@@ ") {
            match within_key_reads(&text) {
                KeyLine::Blank => return text,
                KeyLine::Body => return REDACTED.to_owned(),
                KeyLine::Other => *within_key = false,
            }
        }
        for secret in &self.0 {
            if text.contains(secret.as_str()) {
                text = text.replace(secret.as_str(), REDACTED);
            }
        }
        redacted(&text)
    }
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Secrets({})", self.0.len())
    }
}

/// What a line after a private key's first reads as.
enum KeyLine {
    Blank,
    Body,
    Other,
}

/// The fewest characters of a key in a row that are taken for some of it
/// whatever else stands on the line.
const KEY_RUN: usize = 32;

/// Reads `line`, after a private key's first, whatever a diff, a quotation or
/// a string in source code puts about each line of it.
fn within_key_reads(line: &str) -> KeyLine {
    let of_key =
        |character: char| character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=');
    let said = line.trim_matches(|character: char| {
        character.is_whitespace() || matches!(character, '+' | '-' | '>' | '|' | '"' | '\'' | ',')
    });
    if said.is_empty() {
        return KeyLine::Blank;
    }
    let header = ["Proc-Type:", "DEK-Info:", "Version:", "Comment:"]
        .iter()
        .any(|header| said.starts_with(header));
    let run = said
        .split(|character| !of_key(character))
        .any(|run| run.len() >= KEY_RUN);
    if header || run || said.chars().all(of_key) {
        KeyLine::Body
    } else {
        KeyLine::Other
    }
}

/// `text` without the escape sequences, control characters and marks of
/// direction in it, its tabs and line breaks kept.
pub(crate) fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\u{1b}' => match characters.next() {
                Some('[') => skip_control_sequence(&mut characters),
                Some(']' | 'P' | 'X' | '^' | '_') => skip_string(&mut characters),
                // An escape of two characters, or more with a space to slash
                // between.
                Some(' '..='/') => {
                    while characters
                        .next_if(|character| (' '..='/').contains(character))
                        .is_some()
                    {}
                    characters.next();
                }
                _ => {}
            },
            '\u{9b}' => skip_control_sequence(&mut characters),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => skip_string(&mut characters),
            '\t' | '\n' => plain.push(character),
            character if character.is_control() || turns_text(character) => {}
            character => plain.push(character),
        }
    }
    plain
}

type Characters<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// Skips the rest of a control sequence: its parameters, then the one
/// character that ends it.
fn skip_control_sequence(characters: &mut Characters<'_>) {
    while characters
        .next_if(|character| (' '..='?').contains(character))
        .is_some()
    {}
    characters.next_if(|character| ('@'..='~').contains(character));
}

/// Skips the rest of a string a terminal takes for itself — a window's title,
/// a link — to the end its writer gave it.
fn skip_string(characters: &mut Characters<'_>) {
    while let Some(character) = characters.next() {
        match character {
            '\u{7}' | '\u{9c}' => return,
            '\u{1b}' => {
                characters.next_if_eq(&'\\');
                return;
            }
            _ => {}
        }
    }
}

/// Whether `character` shows nothing of itself but turns or hides the text
/// about it.
fn turns_text(character: char) -> bool {
    matches!(
        character,
        '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
    )
}

/// `text` with what reads as a credential put out of sight: the user a URL
/// names before its host, a well-known service's token, what follows an
/// authorization's scheme, and a value given to what is named as a secret.
fn redacted(text: &str) -> String {
    let in_token = |character: char| {
        character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | '+' | '/' | '=')
    };
    let text = without_url_users(text);
    let mut redacted = String::with_capacity(text.len());
    let mut rest = text.as_str();
    // What the word before says of this one.
    let mut owed = false;
    while !rest.is_empty() {
        let word = rest
            .find(|character| !in_token(character))
            .unwrap_or(rest.len());
        if word == 0 {
            let character = rest.chars().next().unwrap_or_default();
            // `token: value`, `token "value"`: what stands between names
            // nothing new. Anything else ends what was being said.
            owed &= character.is_whitespace() || matches!(character, ':' | '"' | '\'');
            owed &= character != '\n';
            redacted.push(character);
            rest = &rest[character.len_utf8()..];
            continue;
        }
        let (said, after) = rest.split_at(word);
        rest = after;
        let (name, value) = match said.split_once('=') {
            Some((name, value)) if !value.is_empty() => (Some(name), value),
            _ => (None, said),
        };
        let named = owed || name.is_some_and(names_secret);
        let from = said.len() - value.len();
        if named && looks_secret(value) {
            redacted.push_str(&said[..from]);
            redacted.push_str(REDACTED);
            owed = false;
        } else if let Some(at) = token_in(said) {
            redacted.push_str(&said[..at]);
            redacted.push_str(REDACTED);
            owed = false;
        } else if said.bytes().all(|byte| byte == b'=') {
            // `KEY = value`: what is said of the value still holds.
            redacted.push_str(said);
        } else {
            redacted.push_str(said);
            let lowered = said.trim_end_matches('=').to_ascii_lowercase();
            let scheme = matches!(lowered.as_str(), "bearer" | "basic" | "authorization");
            owed = scheme || names_secret(&lowered) || (owed && lowered == "token");
        }
    }
    redacted
}

/// `text` with the user information of every URL in it put out of sight.
fn without_url_users(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme) = rest.find("://") {
        let host = scheme + "://".len();
        shown.push_str(&rest[..host]);
        rest = &rest[host..];
        let authority = rest
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '/' | '?' | '#' | '\'' | '"')
            })
            .unwrap_or(rest.len());
        if let Some(at) = rest[..authority].rfind('@') {
            shown.push_str(REDACTED);
            rest = &rest[at..];
        }
    }
    shown.push_str(rest);
    shown
}

/// Whether `name` is what a secret is called.
fn names_secret(name: &str) -> bool {
    let name = name
        .trim_start_matches('-')
        .to_ascii_uppercase()
        .replace('-', "_");
    SECRET_NAMES.iter().any(|secret| name.ends_with(secret))
}

/// Whether `value`, said of something named as a secret, could be one rather
/// than a word about it.
fn looks_secret(value: &str) -> bool {
    value.len() >= SHORTEST_SECRET
        && value.bytes().any(|byte| byte.is_ascii_digit())
        && value.bytes().any(|byte| byte.is_ascii_alphabetic())
}

/// Where in `word` a token of a service known by how its tokens begin stands,
/// or a signed one that says what it is: at its start, or past whatever no
/// token holds — a diff's mark, a path's slash, a name's equals sign.
fn token_in(word: &str) -> Option<usize> {
    let starts = std::iter::once(0).chain(
        word.char_indices()
            .filter(|(_, character)| matches!(character, '+' | '/' | '=' | '.' | '-'))
            .map(|(at, character)| at + character.len_utf8()),
    );
    starts.into_iter().find(|at| is_token(&word[*at..]))
}

/// Whether `word` begins with such a token.
fn is_token(word: &str) -> bool {
    let known = TOKENS.iter().any(|(begins, fewest)| {
        word.strip_prefix(begins).is_some_and(|rest| {
            rest.len() >= *fewest && rest.bytes().any(|byte| byte.is_ascii_digit())
        })
    });
    let signed = word.starts_with("eyJ")
        && word.len() >= 40
        && word.split('.').filter(|part| part.len() >= 4).count() == 3;
    known || signed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_terminal_would_act_on_is_taken_out() {
        for (written, shown) in [
            ("\u{1b}[1;31merror\u{1b}[0m: no", "error: no"),
            ("\u{1b}]0;title\u{7}after", "after"),
            (
                "\u{1b}]8;;https://x.test\u{1b}\\link\u{1b}]8;;\u{1b}\\",
                "link",
            ),
            ("\u{1b}(Bplain\u{1b}=", "plain"),
            ("\u{9b}31mred", "red"),
            ("a\u{8}\u{0}b\tc\nd", "ab\tc\nd"),
            ("ev\u{202e}lave\u{2066}", "evlave"),
            ("\u{1b}[", ""),
            ("\u{1b}]never ended", ""),
            ("naïve 日本 👩🏽‍💻", "naïve 日本 👩🏽‍💻"),
        ] {
            assert_eq!(plain(written), shown, "{written:?}");
        }
    }

    #[test]
    fn a_credential_is_put_out_of_sight_and_ordinary_words_are_not() {
        let secrets = Secrets::among([
            ("CI_TOKEN".to_owned(), "hunter2hunter2".to_owned()),
            ("SHORT_SECRET".to_owned(), "abc".to_owned()),
            ("HOME".to_owned(), "/home/somebody".to_owned()),
        ]);
        for (written, shown) in [
            (
                "fetching https://me:s3cret@example.test/a.git",
                "fetching https://***@example.test/a.git",
            ),
            (
                "fatal: 'https://token@example.test'",
                "fatal: 'https://***@example.test'",
            ),
            ("using ghp_0123456789abcdefghij.", "using ***"),
            ("x=github_pat_0123456789abcdefgh", "x=***"),
            ("gh\u{1b}[0mp_0123456789abcdefghij", "***"),
            (
                "Authorization: Bearer abcdef0123456789",
                "Authorization: Bearer ***",
            ),
            ("API_KEY=abcdef0123456789 ok", "API_KEY=*** ok"),
            ("password: \"abcdef0123456789\"", "password: \"***\""),
            ("--token abcdef0123456789", "--token ***"),
            ("leaks hunter2hunter2!", "leaks ***!"),
            ("+ghp_0123456789abcdefghij", "+***"),
            ("+DB_PASSWORD = correct1horse", "+DB_PASSWORD = ***"),
            (
                "-  \"apiToken\": \"abcdef0123456789\",",
                "-  \"apiToken\": \"***\",",
            ),
            ("let total = count + 10;", "let total = count + 10;"),
            ("in /home/somebody/x", "in /home/somebody/x"),
            (
                "unexpected token: identifier",
                "unexpected token: identifier",
            ),
            ("token expired at 12:30", "token expired at 12:30"),
            ("sk-learn 1.2.3 is ready", "sk-learn 1.2.3 is ready"),
            ("src/secret.rs:12: warning", "src/secret.rs:12: warning"),
            (
                "see https://example.test/a@b",
                "see https://example.test/a@b",
            ),
        ] {
            assert_eq!(secrets.clean(written), shown, "{written:?}");
        }
    }

    #[test]
    fn a_private_key_is_put_out_of_sight_whole_and_what_follows_it_is_not() {
        let key = "\
+before
+-----BEGIN OPENSSH PRIVATE KEY-----
+b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ
+c2hvcnQ=
+-----END OPENSSH PRIVATE KEY-----
+after
";
        assert_eq!(
            Secrets::default().clean(key),
            "+before\n***\n***\n***\n***\n+after\n"
        );
        assert_eq!(
            Secrets::default().clean("a key cut short\n-----BEGIN RSA PRIVATE KEY-----\nMIIE"),
            "a key cut short\n***\n***"
        );
        assert_eq!(
            Secrets::default().clean("-----BEGIN CERTIFICATE-----\nMIIE"),
            "-----BEGIN CERTIFICATE-----\nMIIE"
        );
    }

    #[test]
    fn a_private_key_that_never_says_it_ends_hides_nothing_past_it() {
        let run = "MIIEowIBAAKCAQEA0123456789abcdefghijklmnopqrstuvwxyz+/ABCDEFGHIJ";
        for (written, shown) in [
            (
                "+let begins = \"-----BEGIN RSA PRIVATE KEY-----\";\n+let x = 1;\n+word".to_owned(),
                "***\n+let x = 1;\n+word".to_owned(),
            ),
            (
                format!(
                    "+-----BEGIN RSA PRIVATE KEY-----\n+Proc-Type: 4,ENCRYPTED\n\
                     +DEK-Info: AES-128-CBC,0123\n+\n+{run}\n@@ -9 +9 @@\n {run}\n+c2hvcnQ=\n\
                     diff --git a/x b/x\n+{run}"
                ),
                format!(
                    "***\n***\n***\n+\n***\n@@ -9 +9 @@\n***\n***\n\
                     diff --git a/x b/x\n+{run}"
                ),
            ),
            (
                format!("k = \"-----BEGIN PRIVATE KEY-----\\n\" +\n  \"{run}\\n\" +\n  done();"),
                "***\n***\n  done();".to_owned(),
            ),
        ] {
            assert_eq!(Secrets::default().clean(&written), shown, "{written}");
        }
    }
}
