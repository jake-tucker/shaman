//! What a Relay's address is: the one way it is written, by which a Server
//! names the Relay it proves its key to, a Relay knows its own, and a Config
//! Document's Relays are held. It sits beneath both the Relay protocol, which
//! re-exports it and is held to compatibility with it (ADR-0047), and the
//! protocol every Client shares with the Server, and so depends on `url` alone.

use std::fmt;

/// Why an address names no Relay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayAddressError {
    /// It is not written as a Relay's address is at all.
    Malformed,
    /// It is plain `http` to a host that is not this machine's loopback, where
    /// a login and whatever is said to the Relay would cross a network in the
    /// clear (ADR-0105).
    NotHttps,
}

impl fmt::Display for RelayAddressError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Malformed => {
                "a relay's address is an https:// address naming its host, or an http:// one on \
                 this machine's loopback, with no credentials, query or fragment"
            }
            Self::NotHttps => "non-loopback relay addresses must use https://",
        })
    }
}

impl std::error::Error for RelayAddressError {}

/// The one way a Relay's address is written, by which a Server names the
/// Relay it proves its key to and a Relay knows its own: an `https` URL naming
/// a host — `https` where no scheme is given — or an `http` one naming this
/// machine's loopback ([`on_loopback`]), with no credentials, query or
/// fragment, its host in lowercase, its scheme's default port left out, and no
/// trailing slash. `None` for anything no Relay is reached at, which
/// [`parse_address`] says the reason of.
pub fn canonical_address(address: &str) -> Option<String> {
    parse_address(address).ok()
}

/// As [`canonical_address`], saying why an address is none a Relay is reached
/// at, for whoever wrote it.
pub fn parse_address(address: &str) -> Result<String, RelayAddressError> {
    let address = address.trim();
    if address.is_empty() || address.chars().any(char::is_whitespace) {
        return Err(RelayAddressError::Malformed);
    }
    let address = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    let url = url::Url::parse(&address).map_err(|_| RelayAddressError::Malformed)?;
    let usable = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if !usable {
        return Err(RelayAddressError::Malformed);
    }
    if url.scheme() == "http" && !names_loopback(&url) {
        return Err(RelayAddressError::NotHttps);
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Whether the URL `address` names a host on this machine's loopback: the one
/// place a Relay may be reached by plain `http`, and the one no HTTP proxy
/// elsewhere could reach.
pub fn on_loopback(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|url| names_loopback(&url))
}

/// Whether `url` names `127.0.0.0/8`, `::1` or exactly `localhost`, in
/// whichever case. Nothing else that may come to the loopback is taken to: an
/// IPv4 address mapped into IPv6, an unspecified address, and a name a
/// resolver decides on, `localhost.` and `*.localhost` among them, are all
/// elsewhere.
fn names_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relay_is_known_by_its_address_written_one_way() {
        for (written, address) in [
            ("relay.example.com", "https://relay.example.com"),
            ("https://Relay.Example.com/", "https://relay.example.com"),
            ("https://relay.example.com:443", "https://relay.example.com"),
            ("  http://127.0.0.1:8080  ", "http://127.0.0.1:8080"),
            ("relay.example.com:8443", "https://relay.example.com:8443"),
            (
                "https://example.com/shaman/relay/",
                "https://example.com/shaman/relay",
            ),
            ("http://[::1]:8080/", "http://[::1]:8080"),
            ("[2001:DB8:0:0::1]", "https://[2001:db8::1]"),
            ("https://[2001:db8::1]:443", "https://[2001:db8::1]"),
        ] {
            assert_eq!(
                canonical_address(written).as_deref(),
                Some(address),
                "{written:?}"
            );
        }
    }

    #[test]
    fn an_address_no_relay_is_reached_at_has_no_canonical_form() {
        for written in [
            "",
            "   ",
            "ftp://relay.example.com",
            "wss://relay.example.com",
            "https://user:secret@relay.example.com",
            "https://relay.example.com/?token=1",
            "https://relay.example.com/#here",
            "https://relay example.com",
            "https://",
        ] {
            assert_eq!(canonical_address(written), None, "{written:?}");
        }
    }

    /// Plain HTTP goes no further than this machine, and only where the
    /// address itself says so.
    #[test]
    fn plain_http_names_a_relay_on_this_machines_loopback_alone() {
        for (written, address) in [
            ("http://127.0.0.1:8080", "http://127.0.0.1:8080"),
            ("http://127.4.5.6", "http://127.4.5.6"),
            ("http://127.255.255.254:80/", "http://127.255.255.254"),
            ("http://[::1]:8080", "http://[::1]:8080"),
            ("http://localhost:8080", "http://localhost:8080"),
            ("HTTP://LocalHost:8080/", "http://localhost:8080"),
        ] {
            assert_eq!(
                parse_address(written),
                Ok(address.to_owned()),
                "{written:?}"
            );
            assert!(on_loopback(written), "{written:?}");
        }
        for elsewhere in [
            "[::ffff:127.0.0.1]",
            "[::ffff:7f00:1]",
            "[::]",
            "0.0.0.0",
            "localhost.",
            "sub.localhost",
            "localhost.example.com",
            "127.0.0.1.example.com",
            "10.0.0.8:8080",
            "192.168.1.20",
            "128.0.0.1",
            "203.0.113.7",
            "[2001:db8::1]",
            "relay.example.com",
        ] {
            let plain = format!("http://{elsewhere}");
            assert_eq!(
                parse_address(&plain),
                Err(RelayAddressError::NotHttps),
                "{plain}"
            );
            assert_eq!(canonical_address(&plain), None, "{plain}");
            let secure = format!("https://{elsewhere}");
            assert!(canonical_address(&secure).is_some(), "{secure}");
            assert!(!on_loopback(&secure), "{secure}");
        }
    }

    /// A loopback name standing where a credential or a path does names no
    /// loopback host.
    #[test]
    fn a_loopback_name_beside_the_host_does_not_make_plain_http_usable() {
        for written in [
            "http://localhost@relay.example.com",
            "http://127.0.0.1:80@relay.example.com",
            "http://localhost:secret@127.0.0.1:8080",
        ] {
            assert_eq!(
                parse_address(written),
                Err(RelayAddressError::Malformed),
                "{written:?}"
            );
        }
        for written in [
            "http://relay.example.com/localhost",
            "http://relay.example.com/@127.0.0.1",
        ] {
            assert_eq!(
                parse_address(written),
                Err(RelayAddressError::NotHttps),
                "{written:?}"
            );
            assert!(!on_loopback(written), "{written:?}");
        }
    }

    #[test]
    fn a_refused_address_says_what_to_write_instead() {
        assert_eq!(
            RelayAddressError::NotHttps.to_string(),
            "non-loopback relay addresses must use https://"
        );
        assert_eq!(
            parse_address("ftp://relay.example.com"),
            Err(RelayAddressError::Malformed)
        );
        assert!(
            RelayAddressError::Malformed
                .to_string()
                .contains("https://")
        );
    }
}
