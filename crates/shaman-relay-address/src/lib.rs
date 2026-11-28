//! What a Relay's address is: the one way it is written, by which a Server
//! names the Relay it proves its key to, a Relay knows its own, and a Config
//! Document's Relays are held. It sits beneath both the Relay protocol, which
//! re-exports it and is held to compatibility with it (ADR-0047), and the
//! protocol every Client shares with the Server, and so depends on `url` alone.

/// The one way a Relay's address is written, by which a Server names the
/// Relay it proves its key to and a Relay knows its own: an `http` or `https`
/// URL naming a host — `https` where no scheme is given — with no credentials,
/// query or fragment, its host in lowercase, its scheme's default port left
/// out, and no trailing slash. `None` for anything no Relay is reached at.
pub fn canonical_address(address: &str) -> Option<String> {
    let address = address.trim();
    if address.is_empty() || address.chars().any(char::is_whitespace) {
        return None;
    }
    let address = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    let url = url::Url::parse(&address).ok()?;
    let usable = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    usable.then(|| url.as_str().trim_end_matches('/').to_owned())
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
}
