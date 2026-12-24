//! Which values of this Server's environment could be nothing but a secret.
//!
//! A variable's name says little of its value. `PASSWORD_STORE_DIR` names a
//! directory, `TOKEN_ENDPOINT` an address, and `DB_PASSWORD` on a developer's
//! machine is `password`: looked for in all this Server repeats, each would
//! blank that path, that address and that word wherever anybody wrote it. So a
//! value is held only where its variable is named as a secret and it reads as
//! one itself: as nothing anybody would write for another reason.

use super::{SECRET_NAMES, SHORTEST_SECRET, is_wordy};

/// How the name of a variable ends that says where, or what, a secret is, and
/// holds none.
const SAID_OF_ONE: [&str; 33] = [
    "_DIR",
    "_DIRECTORY",
    "_PATH",
    "_FILE",
    "_STORE",
    "_URL",
    "_URI",
    "_ENDPOINT",
    "_HOST",
    "_HOSTNAME",
    "_PORT",
    "_SOCK",
    "_SOCKET",
    "_NAME",
    "_USER",
    "_USERNAME",
    "_ID",
    "_TYPE",
    "_KIND",
    "_ISSUER",
    "_REGION",
    "_VERSION",
    "_HELPER",
    "_COMMAND",
    "_CMD",
    "_PROGRAM",
    "_TTL",
    "_TIMEOUT",
    "_EXPIRY",
    "_LENGTH",
    "_LIMIT",
    "_COUNT",
    "_ENABLED",
];
/// The fewest times a short value drawn at random goes from letters to digits,
/// or from one case to the other.
const TURNS: usize = 3;
/// How long a value is that needs no more than one turn fewer.
const LONG: usize = 20;

/// The values of `variables` that could be nothing but a secret: of each named
/// as one is, and the password within any URL, whatever its variable is named.
pub(super) fn secrets(variables: &[(String, String)]) -> Vec<String> {
    variables
        .iter()
        .flat_map(|(name, value)| {
            let value = value.trim();
            let own = (names_one(name) && could_be(value)).then(|| value.to_owned());
            let within = password_in(value).filter(|password| could_be(password));
            own.into_iter().chain(within)
        })
        .collect()
}

/// Whether a variable named `name` holds a secret, rather than something said
/// of one.
fn names_one(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    SECRET_NAMES.iter().any(|secret| name.contains(secret))
        && !SAID_OF_ONE.iter().any(|end| name.ends_with(end))
}

/// The password of the user `value`, where it is a URL, names before its host.
fn password_in(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value).ok()?;
    let password = url.password()?;
    let decoded = crate::paths::percent_decoded(password);
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

/// Whether `value` reads as a secret and as nothing else: no path, address or
/// number, and no word or name.
fn could_be(value: &str) -> bool {
    value.len() >= SHORTEST_SECRET
        && !value.chars().any(char::is_whitespace)
        && !value.contains("://")
        && !value.starts_with("arn:")
        && !is_path(value)
        && !is_wordy(value)
        && !is_host(value)
        && reads_random(value)
}

fn is_path(value: &str) -> bool {
    let mut begins = value.chars();
    let drive = begins
        .next()
        .is_some_and(|letter| letter.is_ascii_alphabetic())
        && begins.next() == Some(':')
        && matches!(begins.next(), Some('/' | '\\'));
    let rooted = ["/", "~", "./", "../", "\\\\"]
        .iter()
        .any(|root| value.starts_with(root));
    // A key in base64 may begin with a slash, and never has a name in it.
    drive
        || rooted
            && value
                .split(['/', '\\'])
                .any(|part| part.len() > 1 && is_wordy(part))
        || value.starts_with("~/")
}

/// Whether `value` is a machine's name or address, a port after it or not.
fn is_host(value: &str) -> bool {
    let host = value.rsplit_once(':').map_or(value, |(host, port)| {
        if port.bytes().all(|byte| byte.is_ascii_digit()) {
            host
        } else {
            value
        }
    });
    let labels = host.split('.').collect::<Vec<_>>();
    host.parse::<std::net::IpAddr>().is_ok()
        || labels.len() > 2 && labels.iter().all(|label| is_wordy(label))
}

/// Whether `value` goes from letters to digits, or from one case to the other,
/// as often as what is drawn at random does and a name does not.
fn reads_random(value: &str) -> bool {
    let kind = |byte: u8| match byte {
        b'0'..=b'9' => 0,
        b'a'..=b'z' => 1,
        b'A'..=b'Z' => 2,
        _ => 3,
    };
    let bytes = value.as_bytes();
    // A capital that begins a word is no turn of its own.
    let turns = bytes
        .windows(2)
        .filter(|pair| {
            let (before, after) = (kind(pair[0]), kind(pair[1]));
            before != after && after != 3 && before != 3
        })
        .count();
    let digits = bytes.iter().any(u8::is_ascii_digit);
    let letters = bytes.iter().any(u8::is_ascii_alphabetic);
    let fewest = if value.len() >= LONG {
        TURNS - 1
    } else {
        TURNS
    };
    letters && turns >= if digits { fewest } else { TURNS * 2 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(name: &str, value: &str) -> Vec<String> {
        secrets(&[(name.to_owned(), value.to_owned())])
    }

    #[test]
    fn a_value_that_could_be_nothing_but_a_secret_is_held() {
        for value in [
            "hunter2hunter2",
            "s3cr3t!pw",
            "0f9a3c7e51b8d2460f9a3c7e51b8d246deadbeef",
            "ghp_0123456789abcdefghijABCDEFGHIJ012345",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "/JalrXUtnFEMI/K7MDENG/bPxRfiCY3XAMPLEKEY",
            "0198b27e-7c1a-7d3b-9f00-5a1c2e3d4f5b",
            "Zm9vYmFyYmF6cXV4MTIzNDU2",
            "xK9#mP2$vL5",
        ] {
            assert_eq!(held("CI_TOKEN", value), [value], "{value}");
        }
    }

    #[test]
    fn what_anybody_might_write_is_never_held_whatever_its_variable_is_named() {
        for (name, value) in [
            ("PASSWORD_STORE_DIR", "/Users/x/.password-store"),
            ("SECRET_FOLDER", "/Users/x1y2/.secrets2/a1b2"),
            ("SECRETS", r"C:\Users\x1\secrets"),
            ("SECRETS", "~/a1b2c3d4"),
            ("TOKEN_ENDPOINT", "https://login.example.test/oauth2/token"),
            ("AUTH_TOKEN_SOURCE", "https://login.example.test/oauth2/v2"),
            ("DB_PASSWORD", "password"),
            ("DB_PASSWORD", "password123"),
            ("DB_PASSWORD", "postgres"),
            ("DB_PASSWORD", "my-app-dev-2024"),
            ("COOKIE_SECRET", "development"),
            ("COOKIE_SECRET", "changemeplease"),
            ("MAX_OUTPUT_TOKENS", "1048576000"),
            ("TOKEN_HOST", "a1b2c3d4e5f6"),
            ("TOKEN_SERVER", "db1.eu2.example3.test:5432"),
            ("TOKEN_SERVER", "192.168.100.200"),
            ("AWS_ACCESS_KEY_ID", "a1b2c3d4e5f6"),
            (
                "SECRET_ARN",
                "arn:aws:secretsmanager:us-east-1:123456789012:secret:db-AbC123",
            ),
            ("SECRET_JSON", "{\"a1\": \"b2c3d4\"}"),
            ("SHORT_SECRET", "a1b2c3"),
            ("HOME", "a1b2c3d4e5f6"),
        ] {
            assert!(held(name, value).is_empty(), "{name}={value}");
        }
    }

    #[test]
    fn a_password_within_a_url_is_held_whatever_its_variable_is_named() {
        assert_eq!(
            held(
                "DATABASE_URL",
                "postgres://app:s3cr3t%2Fpa5sw0rd@db.test/app"
            ),
            ["s3cr3t/pa5sw0rd"]
        );
        assert!(held("DATABASE_URL", "postgres://app:postgres@db.test/app").is_empty());
        assert!(held("DATABASE_URL", "postgres://db.test/app").is_empty());
    }
}
