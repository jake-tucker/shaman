//! What somebody else wrote, as it may be shown: the one place that says what
//! a credential looks like.
//!
//! A Git hook's output, or Git's own, is shown to anyone, and what a
//! Repository holds is sent a Provider to write from ([`Secrets`]): with no
//! control sequence a terminal would act on, nothing that turns text around,
//! and no credential in it. A hook's output goes to every Client following an
//! action, a Peer's among them, so it is cleaned as it is read, before it is
//! kept. What a Forge holds, a check's log above all, is told an Agent the
//! same way, cleaned of the rest by its own reader ([`masked`], ADR-0112).
//!
//! What is looked for is every secret this Server holds ([`Secret`]), however
//! it is spelled; how well-known credentials are; and what is said to be one.
//! Somebody else's that looks like nothing and is called nothing is shown.

use shaman_text::legible::hides;

mod held;

pub(crate) use held::Secret;

/// What stands where a credential was.
const REDACTED: &str = "***";
/// The shortest value of a secret variable that is looked for: a shorter one
/// would be found all over ordinary words.
const SHORTEST_SECRET: usize = held::SHORTEST;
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
const TOKENS: [(&str, usize); 35] = [
    ("ghp_", 16),
    ("gho_", 16),
    ("ghu_", 16),
    ("ghs_", 16),
    ("ghr_", 16),
    ("github_pat_", 16),
    ("glpat-", 16),
    ("gldt-", 16),
    ("glrt-", 16),
    ("glcbt-", 16),
    ("glptt-", 16),
    ("glft-", 16),
    ("glsoat-", 16),
    ("glagent-", 16),
    ("gloas-", 16),
    ("npm_", 20),
    ("pypi-", 20),
    ("xoxa-", 10),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("xoxr-", 10),
    ("xoxs-", 10),
    ("xoxe-", 10),
    ("xoxe.", 10),
    ("xapp-", 10),
    ("AKIA", 16),
    ("ASIA", 16),
    ("AIza", 30),
    ("ya29.", 20),
    ("hf_", 20),
    ("sk_live_", 16),
    ("rk_live_", 16),
    ("sk_test_", 16),
    ("whsec_", 16),
    ("sk-", 20),
];
/// How long a token is that may have no digit in it.
const LONG_TOKEN: usize = 30;
/// What the parameters of a query are named that make a URL good by itself for
/// what it names, lower-cased, beside whatever is named as a secret is.
const SIGNING_PARAMETERS: [&str; 12] = [
    "sig",
    "signature",
    "x-amz-signature",
    "x-amz-credential",
    "x-amz-security-token",
    "x-goog-signature",
    "x-goog-credential",
    "jwt",
    "key",
    "apikey",
    "auth",
    "code",
];
/// How an `Authorization` header's value begins, where it says how it is meant.
const SCHEMES: [&str; 7] = [
    "bearer",
    "basic",
    "token",
    "digest",
    "negotiate",
    "apikey",
    "aws4-hmac-sha256",
];

/// The secrets this Server's own environment holds, which its hooks are
/// started with and may well print: looked for in all it repeats for as long
/// as this is kept.
#[derive(Clone, Default)]
pub(crate) struct Secrets(Vec<Secret>);

impl Secrets {
    /// The values of the variables of this process named as secrets are.
    pub(crate) fn of_environment() -> Self {
        Self::among(std::env::vars_os().filter_map(|(name, value)| {
            Some((name.into_string().ok()?, value.into_string().ok()?))
        }))
    }

    pub(crate) fn among(variables: impl IntoIterator<Item = (String, String)>) -> Self {
        Self(
            variables
                .into_iter()
                .filter(|(name, value)| {
                    let name = name.to_ascii_uppercase();
                    value.trim().len() >= SHORTEST_SECRET
                        && SECRET_NAMES.iter().any(|secret| name.contains(secret))
                })
                .map(|(_, value)| Secret::new(value.trim().to_owned()))
                .collect(),
        )
    }

    /// `text` as anyone may be shown it.
    pub(crate) fn clean(&self, text: &str) -> String {
        shown(text)
    }

    /// One `line` of text as anyone may be shown it. `within_key` is kept from
    /// each line to the next, and says whether a private key has begun and not
    /// ended: no line of one shows what it is. One that never says it ends has
    /// ended by the first line that reads as none of it.
    pub(crate) fn clean_line(&self, line: &str, within_key: &mut bool) -> String {
        line_masked(&held::masked(&plain(line), REDACTED), within_key, REDACTED)
    }
}

/// `text`, over as many lines as it runs to, as anyone may be shown it: a
/// program's own words, with nothing in them a terminal would act on and no
/// credential.
pub(crate) fn shown(text: &str) -> String {
    lines_masked(&held::masked(&plain(text), REDACTED), |line, within_key| {
        line_masked(line, within_key, REDACTED)
    })
}

/// `text`, over as many lines as it runs to, with `mark` where a credential
/// was: one this Server holds, or what reads as any.
pub(crate) fn masked(text: &str, mark: &str) -> String {
    let text = held::masked(text, mark);
    let mut lines = Vec::<String>::new();
    let mut within_key = false;
    for line in text.split('\n') {
        // The end of a private key whose beginning was cut away: what stands
        // right before it is the rest of one.
        if !within_key && marks_key(line) && line.contains("-----END") {
            for earlier in lines.iter_mut().rev() {
                if !matches!(within_key_reads(earlier), KeyLine::Body) {
                    break;
                }
                mark.clone_into(earlier);
            }
        }
        lines.push(line_masked(line, &mut within_key, mark));
    }
    lines.join("\n")
}

/// `text` with each of its lines as `masked` has it.
fn lines_masked(text: &str, masked: impl Fn(&str, &mut bool) -> String) -> String {
    let mut within_key = false;
    let mut cleaned = text
        .lines()
        .map(|line| masked(line, &mut within_key))
        .collect::<Vec<_>>()
        .join("\n");
    if text.ends_with('\n') {
        cleaned.push('\n');
    }
    cleaned
}

/// Whether `line` is where a private key begins or ends.
fn marks_key(line: &str) -> bool {
    line.contains("PRIVATE KEY") && line.contains("-----")
}

/// One `line`, with `mark` where a credential was, `within_key` as
/// [`Secrets::clean_line`] keeps it.
fn line_masked(line: &str, within_key: &mut bool, mark: &str) -> String {
    if marks_key(line) {
        *within_key = line.contains("-----BEGIN") && !line.contains("-----END");
        return mark.to_owned();
    }
    // A diff may skip over the middle of one.
    if *within_key && !line.starts_with("@@ ") {
        match within_key_reads(line) {
            KeyLine::Blank => return line.to_owned(),
            KeyLine::Body => return mark.to_owned(),
            KeyLine::Other => *within_key = false,
        }
    }
    redacted(line, mark)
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

/// `text` without the escape sequences, control characters and whatever else
/// is there unseen in it, its tabs and line breaks kept.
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
            '\u{2028}' | '\u{2029}' => {}
            character if character.is_control() || hides(character) => {}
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

/// How far what stands before a word says that the word is a secret.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Owed {
    No,
    /// It is one if it looks like one.
    Perhaps,
    /// An `Authorization` header: whatever it is.
    Header,
}

/// `text` with what reads as a credential put out of sight: the user a URL
/// names before its host and the query that signs it, a well-known service's
/// token, an authorization's value, and a value given to what is named as a
/// secret.
fn redacted(text: &str, mark: &str) -> String {
    let in_token = |character: char| {
        character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | '+' | '/' | '=')
    };
    let text = without_url_secrets(text, mark);
    let mut redacted = String::with_capacity(text.len());
    let mut rest = text.as_str();
    // What the word before says of this one.
    let mut owed = Owed::No;
    while !rest.is_empty() {
        let word = rest
            .find(|character| !in_token(character))
            .unwrap_or(rest.len());
        if word == 0 {
            let character = rest.chars().next().unwrap_or_default();
            // `user%3Atoken`: what the two digits after it say stands between
            // words as it would in itself.
            if character == '%'
                && let Some(byte) = held::encoded_byte(&rest[1..])
            {
                if !matches!(byte, b':' | b' ' | b'"' | b'\'' | b'=') {
                    owed = Owed::No;
                }
                redacted.push_str(&rest[..3]);
                rest = &rest[3..];
                continue;
            }
            // `token: value`, `token "value"`: what stands between names
            // nothing new. Anything else ends what was being said.
            let between = character.is_whitespace() || matches!(character, ':' | '"' | '\'');
            if !between || character == '\n' {
                owed = Owed::No;
            }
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
        let lowered = said.trim_end_matches('=').to_ascii_lowercase();
        let named = owed != Owed::No || name.is_some_and(names_secret);
        let from = said.len() - value.len();
        // `Authorization: Basic …`: what follows the scheme is the credential,
        // however it looks; with no scheme, it is one if it looks like one.
        let heads = owed == Owed::Header && !SCHEMES.contains(&lowered.as_str());
        if heads && said.len() >= SHORTEST_SECRET {
            redacted.push_str(mark);
            owed = Owed::No;
        } else if named && looks_secret(value) {
            redacted.push_str(&said[..from]);
            redacted.push_str(mark);
            owed = Owed::No;
        } else if let Some(at) = token_in(said) {
            redacted.push_str(&said[..at]);
            redacted.push_str(mark);
            owed = Owed::No;
        } else if said.bytes().all(|byte| byte == b'=') {
            // `KEY = value`: what is said of the value still holds.
            redacted.push_str(said);
        } else {
            redacted.push_str(said);
            let scheme = matches!(lowered.as_str(), "bearer" | "basic" | "authorization");
            let headed = lowered.ends_with("authorization")
                && rest
                    .trim_start_matches(['"', '\''])
                    .trim_start()
                    .starts_with(':')
                || owed == Owed::Header && SCHEMES.contains(&lowered.as_str());
            owed = if headed {
                Owed::Header
            } else if scheme || names_secret(&lowered) || (owed != Owed::No && lowered == "token") {
                Owed::Perhaps
            } else {
                Owed::No
            };
        }
    }
    redacted
}

/// `text` with the user every URL in it names put out of sight, and the query
/// of each whose own parameters make it good for what it names.
fn without_url_secrets(text: &str, mark: &str) -> String {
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
            shown.push_str(mark);
            rest = &rest[at..];
        }
        let end = rest.find(ends_a_url).unwrap_or(rest.len());
        let (url, after) = rest.split_at(end);
        rest = after;
        match url.split_once('?') {
            Some((page, query)) if signs(query) => {
                shown.push_str(page);
                shown.push('?');
                shown.push_str(mark);
            }
            // A hook's URL is the whole of what lets whoever holds it post.
            _ => match url.split_once("hooks.slack.com/") {
                Some((before, _)) => {
                    shown.push_str(before);
                    shown.push_str("hooks.slack.com/");
                    shown.push_str(mark);
                }
                None => shown.push_str(url),
            },
        }
    }
    shown.push_str(rest);
    shown
}

/// Whether `character` ends a URL standing in prose or a log.
fn ends_a_url(character: char) -> bool {
    character.is_whitespace() || matches!(character, '"' | '\'' | '<' | '>' | '`' | '|' | '\\')
}

/// Whether any parameter of `query` makes its URL good by itself.
fn signs(query: &str) -> bool {
    query.split(['&', ';']).any(|parameter| {
        let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
        let name = name.to_ascii_lowercase();
        !value.is_empty() && (SIGNING_PARAMETERS.contains(&name.as_str()) || names_secret(&name))
    })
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
            .filter(|(_, character)| matches!(character, '+' | '/' | '=' | '.' | '-' | '_'))
            .map(|(at, character)| at + character.len_utf8()),
    );
    starts.into_iter().find(|at| is_token(&word[*at..]))
}

/// Whether `text` reads as no name somebody chose: with a digit in it, or
/// long, and in capitals and small letters both.
fn reads_as_random(text: &str) -> bool {
    let any = |of: fn(&u8) -> bool| text.as_bytes().iter().any(of);
    any(u8::is_ascii_digit)
        || text.len() >= LONG_TOKEN
            && any(u8::is_ascii_uppercase)
            && any(u8::is_ascii_lowercase)
            && !text.contains(['-', '_'])
}

/// Whether `word` begins with such a token.
fn is_token(word: &str) -> bool {
    let known = TOKENS.iter().any(|(begins, fewest)| {
        word.strip_prefix(begins)
            .is_some_and(|rest| rest.len() >= *fewest && reads_as_random(rest))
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
            (
                "Authorization: Basic dXNlcjpwYXNz",
                "Authorization: Basic ***",
            ),
            (
                "authorization: token hunterhunter",
                "authorization: token ***",
            ),
            (
                "\"Authorization\": \"hunterhunter\"",
                "\"Authorization\": \"***\"",
            ),
            (
                "-H 'Proxy-Authorization: Digest username'",
                "-H 'Proxy-Authorization: Digest ***'",
            ),
            (
                "authorization is required here",
                "authorization is required here",
            ),
            ("glpat-0123456789abcdefghij", "***"),
            ("xapp-1-A0123-4567", "***"),
            ("sk-ant-api03-0123456789abcdefghij", "***"),
            ("AKIA0123456789ABCDEF", "***"),
            (
                "AWS_SECRET_ACCESS_KEY: abc/DEF+0123456789",
                "AWS_SECRET_ACCESS_KEY: ***",
            ),
            (
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2lnbmF0dXJl",
                "***",
            ),
            (
                "to https://hooks.slack.com/services/T0/B0/abc now",
                "to https://hooks.slack.com/*** now",
            ),
            (
                "GET https://x.test/log?se=2026&SIG=abc%3D, then",
                "GET https://x.test/log?*** then",
            ),
            (
                "https://x.test/cb?client_secret=hunter2&a=1",
                "https://x.test/cb?***",
            ),
            (
                "https://x.test/?page=2&token=",
                "https://x.test/?page=2&token=",
            ),
            ("API_KEY=abcdef0123456789 ok", "API_KEY=*** ok"),
            ("password: \"abcdef0123456789\"", "password: \"***\""),
            ("--token abcdef0123456789", "--token ***"),
            ("leaks hunter2hunter2!", "leaks ***!"),
            ("+ghp_0123456789abcdefghij", "+***"),
            ("id_ghp_0123456789abcdefghij", "id_***"),
            (
                "x-access-token%3Aghp_0123456789abcdefghij%40h",
                "x-access-token%3A***%40h",
            ),
            ("ghp_abcdefghijKLMNOPqrstuvWXYZabcdefghij", "***"),
            (
                "hf_transformers_and_datasets_for_everyone",
                "hf_transformers_and_datasets_for_everyone",
            ),
            ("100%25 of it", "100%25 of it"),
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

    /// The end of a log may begin inside one.
    #[test]
    fn the_rest_of_a_private_key_whose_beginning_was_cut_away_is_put_out_of_sight() {
        assert_eq!(
            masked(
                "before it\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ\nc2hvcnQ=\n\
                 -----END RSA PRIVATE KEY-----\nafter",
                "***"
            ),
            "before it\n***\n***\n***\nafter"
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
