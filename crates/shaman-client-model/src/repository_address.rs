//! Whether two Repositories, on whichever machines, are Clones of one: their
//! `origin` remotes' URLs name the same place, however each spells it.

use shaman_protocol::{RemoteUrl, Workspace};

/// Where a remote's URL says a Repository is: its host, without case, a port
/// other than its protocol's own, and its path, by case, without one trailing
/// `/` and one trailing `.git`. The protocol and the user are not part of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepositoryAddress {
    host: String,
    port: Option<String>,
    path: String,
}

impl RepositoryAddress {
    /// Where `url` names. `None` for a local path, which names a place on one
    /// machine alone, and for a URL that names a host but no Repository.
    pub fn parse(url: &str) -> Option<Self> {
        let url = RemoteUrl::parse(url)?;
        let path = url.path.strip_suffix('/').unwrap_or(url.path);
        let path = path.strip_suffix(".git").unwrap_or(path);
        (!path.is_empty()).then(|| Self {
            host: url.host.to_ascii_lowercase(),
            port: url.unusual_port().map(str::to_owned),
            path: path.to_owned(),
        })
    }

    /// Where the Repository `workspace` is of is Cloned from, where it says.
    pub fn of(workspace: &Workspace) -> Option<Self> {
        Self::parse(workspace.repository.as_ref()?.origin_url.as_deref()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_is_one_place_however_its_url_spells_it() {
        let address = RepositoryAddress::parse("https://host/a/b");
        assert!(address.is_some());
        for same in [
            "git@host:a/b.git",
            "ssh://git@host/a/b",
            "ssh://git@host:22/a/b.git",
            "https://someone:secret@host:443/a/b/",
            "https://HOST/a/b.git",
            "https://host/a/b.git/",
            "http://host:80/a/b",
            "host:/a/b",
        ] {
            assert_eq!(RepositoryAddress::parse(same), address, "{same}");
        }
        for other in [
            "https://host/a/B",
            "https://host/a/b/c",
            "https://host/b",
            "https://host/a/b.git.git",
            "https://host/a/b//",
            "https://elsewhere/a/b",
            "https://host:8443/a/b",
            "ssh://git@host:2222/a/b",
        ] {
            assert_ne!(RepositoryAddress::parse(other), address, "{other}");
        }
    }

    #[test]
    fn a_url_naming_no_repository_elsewhere_is_no_address() {
        for none in [
            "",
            "https://host",
            "https://host/",
            "/srv/a/b.git",
            "../b",
            "file:///srv/a/b.git",
            "C:\\work\\b",
            "C:/work/b",
        ] {
            assert_eq!(RepositoryAddress::parse(none), None, "{none}");
        }
    }
}
