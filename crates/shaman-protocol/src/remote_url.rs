//! The parts of a Git remote's URL, read one way by everything that asks
//! which host or which repository a remote names.

/// A Git remote's URL that names a host: one spelled with a scheme, or
/// scp-like, `[user@]host:path`. Whoever it is reached as is left out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemoteUrl<'a> {
    /// Whether the host is reached over SSH, which every scp-like URL is.
    pub ssh: bool,
    /// The host's name, as it is spelled.
    pub host: &'a str,
    /// The port the URL spells, its protocol's own included.
    pub port: Option<&'a str>,
    /// The port its protocol is reached at where a URL spells none.
    protocol_port: &'a str,
    /// What follows the host, without the separator before it or any query or
    /// fragment.
    pub path: &'a str,
}

impl<'a> RemoteUrl<'a> {
    /// `url`'s parts. `None` for a local path, a Windows one such as `C:\r`
    /// included, and for a scheme that reaches no Git host.
    pub fn parse(url: &'a str) -> Option<Self> {
        let url = url.trim();
        let (ssh, protocol_port, authority, path) = match url.split_once("://") {
            Some((scheme, rest)) => {
                let (ssh, protocol_port) = match scheme.to_ascii_lowercase().as_str() {
                    "ssh" | "git+ssh" | "ssh+git" => (true, "22"),
                    "https" => (false, "443"),
                    "http" => (false, "80"),
                    "git" => (false, "9418"),
                    _ => return None,
                };
                let authority = rest.split(['/', '?', '#']).next()?;
                let path = &rest[authority.len()..];
                (ssh, protocol_port, authority, path)
            }
            None => {
                let (authority, path) = url.split_once(':')?;
                // A Windows drive is a path, as Git reads it.
                let drive = authority.len() == 1 && authority.as_bytes()[0].is_ascii_alphabetic();
                if drive || authority.contains(['/', '\\']) {
                    return None;
                }
                // It spells no port: what follows the colon is the path.
                return Self::at(true, bare_host(authority), None, "22", path);
            }
        };
        let host_port = bare_host(authority);
        // An IPv6 address holds colons of its own, within brackets.
        let named = host_port.rfind(']').map_or(0, |end| end + 1);
        let (host, port) = match host_port[named..].split_once(':') {
            Some((rest, port)) => (&host_port[..named + rest.len()], Some(port)),
            None => (host_port, None),
        };
        let port = port.filter(|port| !port.is_empty());
        Self::at(ssh, host, port, protocol_port, path)
    }

    /// The port, where the URL spells one other than its protocol's own.
    pub fn unusual_port(&self) -> Option<&'a str> {
        self.port.filter(|port| *port != self.protocol_port)
    }

    fn at(
        ssh: bool,
        host: &'a str,
        port: Option<&'a str>,
        protocol_port: &'a str,
        path: &'a str,
    ) -> Option<Self> {
        let path = path.split(['?', '#']).next()?;
        (!host.is_empty()).then_some(Self {
            ssh,
            host,
            port,
            protocol_port,
            path: path.strip_prefix('/').unwrap_or(path),
        })
    }
}

/// `authority` without the user it names, or any password.
fn bare_host(authority: &str) -> &str {
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_spelling_of_a_remote_gives_its_host_port_and_path() {
        for (url, ssh, host, port, path) in [
            ("git@host:a/b.git", true, "host", None, "a/b.git"),
            ("host:/a/b", true, "host", None, "a/b"),
            ("ssh://git@host:22/a/b", true, "host", None, "a/b"),
            ("ssh://host:2222/a/b", true, "host", Some("2222"), "a/b"),
            ("https://u:p@Host/a/b?x#y", false, "Host", None, "a/b"),
            ("HTTPS://host:443/a", false, "host", None, "a"),
            ("http://host:443/a", false, "host", Some("443"), "a"),
            ("git://host:9418/a", false, "host", None, "a"),
            ("ssh://[::1]:22/a", true, "[::1]", None, "a"),
            ("https://host", false, "host", None, ""),
        ] {
            let read = RemoteUrl::parse(url).expect(url);
            assert_eq!(
                (read.ssh, read.host, read.unusual_port(), read.path),
                (ssh, host, port, path),
                "{url}"
            );
        }
        for local in [
            "",
            "/srv/a.git",
            "./a:b",
            "file:///srv/a.git",
            "C:\\repos\\a",
            "C:/repos/a",
            "a/b",
            "https:///a/b",
        ] {
            assert_eq!(RemoteUrl::parse(local), None, "{local}");
        }
    }
}
