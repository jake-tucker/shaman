//! What Git does for an Agent held to a sandbox, or to asking first, as this
//! Server runs it (ADR-0112). Everything in such an Agent's Worktree is the
//! Agent's to write, its Repository's configuration and hooks among it, and
//! Git runs programs both name: run by this Server, they would run outside
//! whatever holds the Agent.
//!
//! So its branch is pushed from a Repository made for the push and nothing
//! else, which borrows the objects of its own and none of its configuration:
//! there is nothing the Agent wrote for Git to read, whenever it wrote it.
//! What a hook would have refused is not passed over by it: a push one would
//! run for is refused before this is asked ([`GitSourceControl::programs_of`]).

use std::{ffi::OsStr, path::Path};

use super::{
    GitSourceControl,
    actions::{Pushed, failed, refused},
    cloning,
    programs::{no_directory, settings_environment},
    pull_requests::no_option,
};
use crate::{
    protocol::{GitActionError, GitActionErrorKind},
    source_control::{HookWatch, MadePush, PushRoute, RemoteBranch},
};

/// The transports such a push may use: what reaches another machine, and
/// nothing that runs a program on this one.
pub(super) const GUARDED_TRANSPORTS: &str = "https:ssh";

/// The most of a `shallow` file read.
const SHALLOW_BYTES: u64 = 16 * 1024 * 1024;

/// What Git reads as one URL whatever its configuration says, however it was
/// come by: a name of this command's own, rewritten to `url` by the one
/// rewrite that can match all of it, so none an Agent wrote is longer.
pub(super) struct OnlyTo {
    pub(super) name: String,
    pub(super) settings: Vec<(String, String)>,
}

impl OnlyTo {
    pub(super) fn new(url: &str) -> Self {
        let name = format!("shaman-{}:", uuid::Uuid::new_v4().simple());
        Self {
            settings: ["insteadOf", "pushInsteadOf"]
                .map(|rewrite| (format!("url.{url}.{rewrite}"), name.clone()))
                .into(),
            name,
        }
    }
}

impl GitSourceControl {
    /// Pushes `branch` of the Worktree at `root` along `route` to `url` and
    /// nowhere else, from a Repository of the push's own: no hook runs, and
    /// nothing the Worktree's Repository names.
    ///
    /// That Repository is made in `apart`, which must be somewhere no Agent
    /// may write: the system's own temporary directory is open to a sandbox.
    pub(super) async fn pushed_guarded(
        &self,
        root: &Path,
        branch: &str,
        route: &PushRoute,
        url: &str,
        apart: &Path,
        watch: &HookWatch<'_>,
    ) -> Result<MadePush, GitActionError> {
        if !self.reaches(url) {
            return Err(unreachable(url));
        }
        let sha = self.commit_to_push(root, branch).await?;
        let place = somewhere(apart)?;
        let repository = self.borrowing(root, place.path()).await.map_err(failed)?;
        let only = OnlyTo::new(url);
        let mut settings = only.settings;
        settings.push(("push.recurseSubmodules".to_owned(), "no".to_owned()));
        let partial = self.is_partial(root).await.map_err(failed)?;
        if partial {
            // What a partial clone left out may have to be looked at to push
            // what it has. It is asked for where the branch is pushed to: any
            // other place would be the Repository's to name, and would be asked
            // as the user.
            for (setting, value) in [
                ("url", only.name.as_str()),
                ("promisor", "true"),
                ("partialCloneFilter", "blob:none"),
            ] {
                settings.push((format!("remote.promised.{setting}"), value.to_owned()));
            }
        }
        let environment = self.apart_environment(&repository, settings).await;
        let environment = environment
            .iter()
            .map(|(name, value)| (name.as_str(), OsStr::new(value)))
            .collect::<Vec<_>>();
        let made = self
            .pushed(
                Pushed {
                    directory: &repository,
                    settled_in: root,
                    remote: &only.name,
                    from: &sha,
                    sha: &sha,
                    set_upstream: false,
                    environment: &environment,
                },
                route,
                watch,
            )
            .await;
        let made = match made {
            Ok(made) => made,
            // A remote says no more of a pack that never came than that it did
            // not unpack.
            Err(error)
                if error.kind == GitActionErrorKind::GitFailed
                    || (partial && error.message.contains("unpack")) =>
            {
                return Err(self.unmade(root, partial, error).await);
            }
            Err(error) => return Err(error),
        };
        if let Err(why) = self.track(root, branch, route, &made.sha).await {
            tracing::info!("a pushed branch was not set to track where it went: {why}");
        }
        Ok(made)
    }

    /// Whether the Repository at `url` has the branch `branch`, asked from one
    /// made in `apart` with nothing in it; nothing where it did not answer, or
    /// is nowhere a guarded push reaches.
    pub(super) async fn branch_at(
        &self,
        url: &str,
        branch: &str,
        apart: &Path,
    ) -> Result<Option<RemoteBranch>, GitActionError> {
        if !self.reaches(url) {
            return Ok(None);
        }
        let place = somewhere(apart)?;
        let repository = self.bare(place.path(), "sha1").await.map_err(failed)?;
        let only = OnlyTo::new(url);
        let environment = self.apart_environment(&repository, only.settings).await;
        Ok(self
            .asked_for_branch(&repository, &only.name, branch, &environment)
            .await)
    }

    /// Whether `url` is reached by a transport such a push may use.
    fn reaches(&self, url: &str) -> bool {
        let scheme = url.split_once("://").map(|(scheme, _)| scheme);
        self.guarded_transports.split(':').any(|transport| {
            scheme.map_or_else(
                // `user@host:path` is ssh's, and a bare path this machine's.
                || match url.split_once(':') {
                    Some((host, _)) if host.contains('@') => transport == "ssh",
                    _ => transport == "file",
                },
                |scheme| scheme.eq_ignore_ascii_case(transport),
            )
        })
    }

    /// What Git is run with in `repository`, one made apart, under `settings`.
    async fn apart_environment(
        &self,
        repository: &Path,
        mut settings: Vec<(String, String)>,
    ) -> Vec<(String, String)> {
        // Whoever's Git this is may have hooks of their own for every
        // Repository; what they would refuse was asked of them already.
        settings.push(("core.hooksPath".to_owned(), no_directory()));
        // Whoever's Git this is says how it signs in, and this Repository's
        // own configuration says nothing.
        let ssh = self.unasking_ssh(repository).await;
        let mut environment = cloning::unasking_environment(ssh.as_deref())
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect::<Vec<_>>();
        environment.push((
            "GIT_ALLOW_PROTOCOL".to_owned(),
            self.guarded_transports.clone(),
        ));
        environment.extend(settings_environment(&settings));
        environment
    }

    /// Whether the Repository at `root` left objects out of what it fetched.
    async fn is_partial(&self, root: &Path) -> Result<bool, String> {
        let partial = r"^(extensions\.partialclone|remote\..*\.(promisor|partialclonefilter))$";
        let output = self
            .command(root, &["config", "--get-regexp", partial])
            .await?;
        Ok(output.status.success())
    }

    /// `error`, which a guarded push of the Repository at `root` ended in, with
    /// what may have brought it about and whoever asked cannot tell.
    async fn unmade(&self, root: &Path, partial: bool, error: GitActionError) -> GitActionError {
        let left_out = self.of_remotes_left_out(root).await;
        let mut why = Vec::new();
        if !left_out.is_empty() {
            why.push(format!(
                "the repository's own {} is not used for you",
                left_out.join(", ")
            ));
        }
        if partial {
            why.push("it is a partial clone, and some of what it left out was needed".to_owned());
        }
        if why.is_empty() {
            return error;
        }
        failed(format!(
            "the push was not made, perhaps since {}: push the branch yourself, with git push, \
             and call this again. Git said: {}",
            why.join(", or since "),
            error.message
        ))
    }

    /// A bare Repository of `format` in `place`, with nothing in it and no
    /// configuration but Git's own.
    async fn bare(&self, place: &Path, format: &str) -> Result<std::path::PathBuf, String> {
        let made = self
            .command(
                place,
                &[
                    "init",
                    "--quiet",
                    "--bare",
                    "--template=",
                    &format!("--object-format={format}"),
                    "apart.git",
                ],
            )
            .await?;
        if !made.status.success() {
            return Err(String::from_utf8_lossy(&made.stderr).trim().to_owned());
        }
        Ok(place.join("apart.git"))
    }

    /// A Repository in `place` with no refs, no hooks and no configuration but
    /// Git's own, holding every object the one at `root` does, and known to end
    /// where its history does.
    async fn borrowing(&self, root: &Path, place: &Path) -> Result<std::path::PathBuf, String> {
        let asked = async |args: &[&str]| {
            self.text(root, args)
                .await?
                .ok_or_else(|| "Git did not say where the repository's objects are".to_owned())
        };
        let objects = asked(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ])
        .await?;
        let format = asked(&["rev-parse", "--show-object-format"]).await?;
        let shallow = asked(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "shallow",
        ])
        .await?;
        if objects.contains(['\n', '\r', '"']) || objects.starts_with('#') {
            return Err("the repository's path cannot be borrowed from".to_owned());
        }
        let repository = self.bare(place, &format).await?;
        let information = repository.join("objects").join("info");
        std::fs::create_dir_all(&information)
            .and_then(|()| std::fs::write(information.join("alternates"), format!("{objects}\n")))
            .map_err(|error| error.to_string())?;
        // Where its history was cut short is no object of it: without this,
        // Git would look for commits a shallow clone never had.
        if let Some(commits) = shallow_commits(Path::new(&shallow))? {
            std::fs::write(repository.join("shallow"), commits)
                .map_err(|error| error.to_string())?;
        }
        Ok(repository)
    }

    /// Has `branch` track where it was just pushed at `sha`, as a push from
    /// its own Repository would have, but for its hooks.
    async fn track(
        &self,
        root: &Path,
        branch: &str,
        route: &PushRoute,
        sha: &str,
    ) -> Result<(), String> {
        let (remote, onto) = (&route.remote, &route.branch);
        let usual = format!("+refs/heads/*:refs/remotes/{remote}/*");
        let fetches = self
            .text(
                root,
                &["config", "--get-all", &format!("remote.{remote}.fetch")],
            )
            .await?
            .unwrap_or_default();
        if !no_option(remote) || !fetches.lines().any(|fetched| fetched == usual) {
            return Err(format!("{remote:?} is fetched in some way of its own"));
        }
        let reference = format!("refs/remotes/{remote}/{onto}");
        let mut commands: Vec<Vec<String>> =
            vec![vec!["update-ref".into(), reference, sha.to_owned()]];
        if route.set_upstream {
            for (setting, value) in [
                ("remote", remote.clone()),
                ("merge", format!("refs/heads/{onto}")),
            ] {
                commands.push(vec![
                    "config".into(),
                    format!("branch.{branch}.{setting}"),
                    value,
                ]);
            }
        }
        for args in commands {
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            let output = self
                .command_with_timeout(root, &args, self.mutation_timeout)
                .await?;
            if !output.status.success() {
                return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
            }
        }
        Ok(())
    }
}

/// A directory of its own in `apart`, gone once let go.
fn somewhere(apart: &Path) -> Result<tempfile::TempDir, GitActionError> {
    std::fs::create_dir_all(apart)
        .and_then(|()| tempfile::Builder::new().prefix("push-").tempdir_in(apart))
        .map_err(|error| {
            failed(format!(
                "somewhere to run Git apart could not be made: {error}"
            ))
        })
}

/// The commits the file `shallow` says a Repository's history ends at; none
/// where there is no such file. It is the Agent's to write, and Git repeats a
/// line it cannot read, so one leading to anything else is not passed on.
fn shallow_commits(shallow: &Path) -> Result<Option<String>, String> {
    let unread =
        |why: &dyn std::fmt::Display| format!("how shallow it is could not be read: {why}");
    match std::fs::metadata(shallow) {
        Ok(found) if found.is_file() && found.len() <= SHALLOW_BYTES => {}
        Ok(_) => return Err(unread(&"it is not as Git writes it")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unread(&error)),
    }
    let commits = std::fs::read_to_string(shallow).map_err(|error| unread(&error))?;
    let is_commit = |line: &str| line.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !commits.lines().all(is_commit) {
        return Err(unread(&"it is not as Git writes it"));
    }
    Ok(Some(commits))
}

/// What is said of a push to a URL no guarded push reaches.
fn unreachable(url: &str) -> GitActionError {
    refused(
        GitActionErrorKind::NotPushable,
        format!(
            "{:?} is nowhere this server pushes to for you; push the branch yourself",
            crate::source_control::without_credentials(url)
        ),
    )
}
