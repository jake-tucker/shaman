//! What a Repository's own configuration signs in to its remotes with: the
//! credential within a URL, or a header sent with every request. A remote may
//! say it back, and Git repeats all a remote says, so it is held as a
//! [`Secret`] while any of that is taken in, and known there for what it is.
use super::*;
use crate::{
    paths::percent_decoded,
    redaction::{self, Secret},
};

/// The settings a credential for a remote stands in.
const SIGN_INS: &str =
    r"^(remote\..*\.(push)?url|url\..*\.(push)?insteadof|http\.(.*\.)?extraheader)$";
/// The fewest characters of a URL's user taken for a token rather than for a
/// name, where it has a digit in it too.
const TOKEN_CHARS: usize = 20;

/// What of `text`, a URL or a setting, its remote is signed in to with.
fn credentials(text: &str) -> Vec<String> {
    let Some((_, rest)) = text.split_once("://") else {
        return Vec::new();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let Some((user, _)) = authority.rsplit_once('@') else {
        return Vec::new();
    };
    let (name, password) = user.split_once(':').unwrap_or((user, ""));
    let token = name.len() >= TOKEN_CHARS && name.bytes().any(|byte| byte.is_ascii_digit());
    [Some(password), token.then_some(name)]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(&percent_decoded(part)).into_owned())
        .collect()
}

/// The credential `header`, one sent with every request, carries, where it is
/// one that does: the last word of it, and the password where that says one.
fn sent_in(header: &str) -> Vec<String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let Some((name, value)) = header.split_once(':') else {
        return Vec::new();
    };
    if !redaction::signs_in(name) {
        return Vec::new();
    }
    let Some(word) = value.split_whitespace().next_back() else {
        return Vec::new();
    };
    let password = STANDARD
        .decode(word)
        .ok()
        .and_then(|said| String::from_utf8(said).ok())
        .and_then(|said| Some(said.split_once(':')?.1.to_owned()));
    std::iter::once(word.to_owned()).chain(password).collect()
}

/// What `listed`, as `git config --null` lists settings, signs in with.
fn listed_credentials(listed: &str) -> Vec<String> {
    listed
        .split('\0')
        .filter_map(|setting| setting.split_once('\n'))
        .flat_map(|(key, value)| {
            if key.to_ascii_lowercase().ends_with("extraheader") {
                sent_in(value)
            } else {
                // `url.<base>.insteadOf` says the URL in its name.
                [credentials(key), credentials(value)].concat()
            }
        })
        .collect()
}

impl GitSourceControl {
    /// What a command run in `directory` with `args` may have signed in to a
    /// remote with, each known for a secret for as long as it is held.
    pub(super) async fn signed_in_with(&self, directory: &Path, args: &[&str]) -> Vec<Secret> {
        let mut found = args
            .iter()
            .copied()
            .flat_map(credentials)
            .collect::<Vec<_>>();
        let listing = ["config", "--null", "--get-regexp", SIGN_INS];
        if let Ok(mut command) = self.git_command(directory, &listing, None).await
            && let Ok(Ok(listed)) =
                tokio::time::timeout(self.timeout, crate::process_tree::output(&mut command)).await
        {
            found.extend(listed_credentials(&String::from_utf8_lossy(&listed.stdout)));
        }
        found.into_iter().map(Secret::new).collect()
    }

    /// What Git `said` of a command run in `directory` with `args` that
    /// failed, as anybody may be told it: whatever a remote said is in it.
    pub(super) async fn told(&self, directory: &Path, args: &[&str], said: &[u8]) -> String {
        let said = String::from_utf8_lossy(said);
        let _held = if said.contains("remote:") || said.contains("://") {
            self.signed_in_with(directory, args).await
        } else {
            Vec::new()
        };
        crate::redaction::shown(&said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever Git is run for, and whoever of those it ran said it.
    #[tokio::test]
    async fn what_any_command_that_fails_says_is_fit_to_be_told() {
        const TOKEN: &str = "5d2c8fa07be1463d9f2c8ea07be1463d";
        let directory = tempfile::tempdir().unwrap();
        let git = GitSourceControl::default().with_timeout(Duration::from_secs(60));
        let said =
            format!("alias.say=!echo 'remote: no {TOKEN}, ghp_0123456789abcdefghij' >&2; exit 3 #");
        let url = format!("https://me:{TOKEN}@example.test/a.git");
        let output = git
            .command(directory.path(), &["-c", &said, "say", &url])
            .await
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            "remote: no ***, ***"
        );
        // A Clone tells what is said on either.
        let output = Output {
            stdout: b"remote: no ghp_0123456789abcdefghij".to_vec(),
            stderr: Vec::new(),
            ..output
        };
        assert_eq!(cloning::said(&output), "remote: no ***");
    }

    #[test]
    fn a_remotes_credential_is_read_wherever_git_is_told_it() {
        let listed = [
            "remote.origin.url\nhttps://me:s3cret%2Fs3cret@example.test/a.git",
            "url.https://x-access-token:0f9a3c7e51b8@example.test/.insteadof\nhttps://github.com/",
            "remote.up.url\nhttps://0f9a3c7e51b8d2460f9a3c7e@example.test/b.git",
            "remote.named.url\nhttps://octocat@example.test/b.git",
            "remote.ssh.url\ngit@example.test:me/a.git",
            "http.https://example.test/.extraheader\nAUTHORIZATION: basic bWU6aHVudGVyMmh1bnRlcjI=",
            "http.extraheader\nPrivate-Token: 5d2c8fa07be1463d",
            "http.extraheader\nX-Forwarded-For: build-machine-of-ours",
            "http.extraheader\nUser-Agent: git/2.50.1 (our build)",
        ]
        .join("\0");
        assert_eq!(
            listed_credentials(&listed),
            [
                "s3cret/s3cret",
                "0f9a3c7e51b8",
                "0f9a3c7e51b8d2460f9a3c7e",
                "bWU6aHVudGVyMmh1bnRlcjI=",
                "hunter2hunter2",
                "5d2c8fa07be1463d",
            ]
        );
    }
}
