//! A Repository's Git remotes, read from its own configuration file in
//! pure Rust: no `git` is run, so learning which Forge a Workspace belongs to
//! costs no subprocess.
//!
//! Only what a remote's URL needs is read: each `[remote "<name>"]` section's
//! first `url`, as Git itself takes it. Section and key names compare without
//! case, as Git's do; a remote's name keeps its case. What this reader does
//! not follow — `include` directives, `insteadOf` rewrites — leaves a remote
//! as its own file spells it.

use std::path::Path;

/// One remote: its name, and the URL it fetches from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub url: String,
}

/// The remotes of the Repository whose Git metadata lies in
/// `metadata_directory`, in the order its configuration names them: none
/// where its configuration cannot be read.
pub fn remotes(metadata_directory: &Path) -> Vec<Remote> {
    std::fs::read_to_string(metadata_directory.join("config"))
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// The remotes a Git configuration file's `text` names.
pub fn parse(text: &str) -> Vec<Remote> {
    let mut remotes: Vec<Remote> = Vec::new();
    // The remote whose section the line stands in, where it stands in one.
    let mut section: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            section = remote_section(header);
            continue;
        }
        let Some(name) = &section else {
            continue;
        };
        let (key, value) = match line.split_once('=') {
            Some((key, value)) => (key.trim(), value.trim()),
            None => (line, ""),
        };
        if !key.eq_ignore_ascii_case("url") {
            continue;
        }
        let url = value_of(value);
        if url.is_empty() || remotes.iter().any(|remote| &remote.name == name) {
            continue;
        }
        remotes.push(Remote {
            name: name.clone(),
            url,
        });
    }
    remotes
}

/// The remote a section header — what follows its `[` — opens, where it
/// opens one: `remote "origin"]`.
fn remote_section(header: &str) -> Option<String> {
    let header = header.split(']').next()?.trim();
    let (kind, rest) = header.split_once(char::is_whitespace)?;
    if !kind.eq_ignore_ascii_case("remote") {
        return None;
    }
    let name = rest.trim().strip_prefix('"')?.strip_suffix('"')?;
    let name = name.replace("\\\"", "\"").replace("\\\\", "\\");
    (!name.is_empty()).then_some(name)
}

/// A value as Git reads it: quotes joined away, escapes read, and a comment
/// outside quotes dropped.
fn value_of(raw: &str) -> String {
    let mut value = String::with_capacity(raw.len());
    let mut quoted = false;
    let mut characters = raw.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => quoted = !quoted,
            '\\' => match characters.next() {
                Some('n') => value.push('\n'),
                Some('t') => value.push('\t'),
                Some(other) => value.push(other),
                None => {}
            },
            '#' | ';' if !quoted => break,
            other => value.push(other),
        }
    }
    value.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_remotes_first_url_is_read_whatever_the_case_of_its_section() {
        let text = r#"
[core]
	repositoryformatversion = 0
[remote "origin"]
	url = git@github.com:me/widgets.git
	fetch = +refs/heads/*:refs/remotes/origin/*
	url = https://example.com/second.git
[Remote "upstream"]
	URL = "https://github.com/acme/widgets.git" ; the real one
[branch "main"]
	remote = origin
	url = https://not-a-remote.example
[remote "Fork-Name"]
	url = "ssh://git@github.com/\"odd\"/x" # comment
"#;
        assert_eq!(
            parse(text),
            vec![
                Remote {
                    name: "origin".into(),
                    url: "git@github.com:me/widgets.git".into(),
                },
                Remote {
                    name: "upstream".into(),
                    url: "https://github.com/acme/widgets.git".into(),
                },
                Remote {
                    name: "Fork-Name".into(),
                    url: "ssh://git@github.com/\"odd\"/x".into(),
                },
            ]
        );
    }

    #[test]
    fn a_repository_whose_configuration_cannot_be_read_has_no_remotes() {
        let directory = tempfile::tempdir().unwrap();
        assert!(remotes(&directory.path().join("missing")).is_empty());
        // As Git writes a path on Windows, with CRLF line ends.
        std::fs::write(
            directory.path().join("config"),
            "[remote \"origin\"]\r\n\turl = C:\\\\repos\\\\widgets\r\n",
        )
        .unwrap();
        assert_eq!(
            remotes(directory.path()),
            vec![Remote {
                name: "origin".into(),
                url: "C:\\repos\\widgets".into(),
            }]
        );
    }
}
