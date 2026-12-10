//! What Git does for an Agent held to a sandbox, or to asking first, as this
//! Server runs it (ADR-0112). Everything in such an Agent's Worktree is the
//! Agent's to write, its Repository's configuration and hooks among it, and
//! Git runs programs both name: run by this Server, they would run outside
//! whatever holds the Agent.
//!
//! So its branch is pushed from a Repository made for the push and nothing
//! else, which borrows the objects of its own and none of its configuration:
//! there is nothing the Agent wrote for Git to read, whenever it wrote it. What a hook would have refused is not passed over by it: a push one would
//! run for is refused before this is asked ([`GitSourceControl::programs_of`]).

use std::{ffi::OsStr, path::Path};

use super::{
    GitSourceControl,
    actions::{Pushed, failed, refused},
    cloning,
    pull_requests::no_option,
};
use crate::{
    protocol::{GitActionError, GitActionErrorKind},
    source_control::{HookWatch, HookedAct, MadePush, PushRoute},
};

tokio::task_local! {
    /// Whether what runs here is done for such an Agent: see [`quietly`].
    static QUIET: bool;
}

/// Has every Git command `work` runs run nothing its Repository names: no
/// hook, no filter as files are checked out, no helper as anything is fetched.
/// What a Worktree is made under for an Agent held to a sandbox, and put away
/// under where it could not be.
pub(in crate::source_control) async fn quietly<T>(work: impl Future<Output = T>) -> T {
    QUIET.scope(true, work).await
}

/// A path nothing can stand beneath, whoever writes what: where Git is sent to
/// look for hooks that are to run nowhere.
fn no_directory() -> String {
    if cfg!(windows) {
        // A file, and the Server's own.
        return std::env::current_exe().map_or_else(
            |_| "NUL".to_owned(),
            |program| program.to_string_lossy().into_owned(),
        );
    }
    "/dev/null".to_owned()
}

/// The hooks Git may run as it makes a Worktree.
const WORKTREE_EVENTS: [&str; 3] = [
    "post-checkout",
    "reference-transaction",
    "post-index-change",
];

/// The transports such a push may use: what reaches another machine, and
/// nothing that runs a program on this one.
pub(super) const GUARDED_TRANSPORTS: &str = "https:ssh";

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

/// `settings` as the environment gives them to Git: over every file, and in no
/// argument another user of the machine could read a credential from.
pub(super) fn settings_environment(settings: &[(String, String)]) -> Vec<(String, String)> {
    let mut environment = vec![("GIT_CONFIG_COUNT".to_owned(), settings.len().to_string())];
    for (at, (key, value)) in settings.iter().enumerate() {
        environment.push((format!("GIT_CONFIG_KEY_{at}"), key.clone()));
        environment.push((format!("GIT_CONFIG_VALUE_{at}"), value.clone()));
    }
    environment
}

/// Whether Git would run the hook at `path`.
fn runs(path: &Path) -> bool {
    let is_program = |path: &Path| {
        std::fs::metadata(path).is_ok_and(|found| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                found.is_file() && found.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                found.is_file()
            }
        })
    };
    is_program(path) || (cfg!(windows) && is_program(&path.with_extension("exe")))
}

/// The settings that name a program Git may run as it checks files out, and
/// as it fetches what a partial clone left out of them.
const CHECKOUT_PROGRAMS: &str = r"^(filter\..*\.(clean|smudge|process|required)|credential\..*helper|core\.(sshcommand|alternaterefscommand))$";

/// A setting as Git reads it: which of its files says it, its name, and what
/// it is.
struct Setting {
    /// Whether the Repository itself says it.
    own: bool,
    key: String,
    value: String,
}

impl GitSourceControl {
    /// What Git would run for `act` in the Worktree at `root` that its
    /// Repository names: its hooks, wherever `core.hooksPath` has Git look for
    /// them or its configuration lists them, and for a checkout the programs
    /// its own configuration names.
    pub(super) async fn programs_of(
        &self,
        root: &Path,
        act: HookedAct,
    ) -> Result<Vec<String>, String> {
        let events: &[&str] = match act {
            HookedAct::Push => &["pre-push", "reference-transaction"],
            HookedAct::NewWorktree => &WORKTREE_EVENTS,
        };
        let mut programs = Vec::new();
        for event in events {
            let hook = format!("hooks/{event}");
            let path = self
                .text(
                    root,
                    &["rev-parse", "--path-format=absolute", "--git-path", &hook],
                )
                .await?
                .ok_or("Git did not say where the repository's hooks are")?;
            if runs(&root.join(path)) {
                programs.push(format!("the {event} hook"));
            }
        }
        for setting in self.settings(root, r"^hook\..*\.event$").await? {
            if events.contains(&setting.value.as_str()) {
                programs.push(format!("the {} hook {:?}", setting.value, setting.key));
            }
        }
        if act == HookedAct::NewWorktree {
            for setting in self
                .settings(root, r"^filter\..*\.(smudge|process)$")
                .await?
            {
                if setting.own && !setting.value.is_empty() {
                    programs.push(format!("the checkout filter {:?}", setting.key));
                }
            }
        }
        Ok(programs)
    }

    /// The settings whose names match `pattern`, in the order Git reads them.
    async fn settings(&self, root: &Path, pattern: &str) -> Result<Vec<Setting>, String> {
        let output = self
            .command(
                root,
                &["config", "--null", "--show-scope", "--get-regexp", pattern],
            )
            .await?;
        if !output.status.success() {
            return match output.status.code() {
                Some(1) => Ok(Vec::new()),
                _ => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
            };
        }
        // `<scope>\0<name>\n<value>\0`, and no line break where it has none.
        let said = String::from_utf8_lossy(&output.stdout);
        let mut parts = said.split('\0');
        let mut settings = Vec::new();
        while let (Some(scope), Some(setting)) = (parts.next(), parts.next()) {
            let (key, value) = setting.split_once('\n').unwrap_or((setting, ""));
            settings.push(Setting {
                own: matches!(scope, "local" | "worktree"),
                key: key.to_owned(),
                value: value.to_owned(),
            });
        }
        Ok(settings)
    }

    /// What a Git command run in `directory` under [`quietly`] is run with, so
    /// that nothing the Repository there names is run: what its user's own
    /// configuration says stands instead, where that says anything. Read right
    /// before each command, since the Repository's may be written meanwhile.
    pub(super) async fn quiet_environment(
        &self,
        directory: &Path,
    ) -> Result<Vec<(String, String)>, String> {
        if !QUIET.try_with(|quiet| *quiet).unwrap_or_default() {
            return Ok(Vec::new());
        }
        let said = QUIET
            .scope(false, self.settings(directory, CHECKOUT_PROGRAMS))
            .await?;
        let users = |key: &str| {
            said.iter()
                .rfind(|setting| !setting.own && setting.key == key)
                .map(|setting| setting.value.clone())
        };
        let mut settings = vec![("core.hooksPath".to_owned(), no_directory())];
        for event in WORKTREE_EVENTS {
            settings.push((format!("hook.{event}.enabled"), "false".to_owned()));
        }
        let mut filters = Vec::new();
        for setting in said.iter().filter(|setting| setting.own) {
            let Some((filter, part)) = setting
                .key
                .strip_prefix("filter.")
                .and_then(|filter| filter.rsplit_once('.'))
            else {
                continue;
            };
            if part != "required" {
                settings.push((setting.key.clone(), users(&setting.key).unwrap_or_default()));
                filters.push(filter);
            }
        }
        // One that runs nothing can be required of no file.
        for filter in filters {
            let required = format!("filter.{filter}.required");
            let value = users(&required).unwrap_or_else(|| "false".to_owned());
            settings.push((required, value));
        }
        let of_credentials = |setting: &&Setting| setting.key.starts_with("credential.");
        if said
            .iter()
            .any(|setting| setting.own && of_credentials(&setting))
        {
            // An empty one forgets every one before it.
            settings.push(("credential.helper".to_owned(), String::new()));
            settings.extend(
                said.iter()
                    .filter(|setting| !setting.own)
                    .filter(of_credentials)
                    .map(|setting| (setting.key.clone(), setting.value.clone())),
            );
        }
        let alternates = "core.alternaterefscommand";
        if said
            .iter()
            .any(|setting| setting.own && setting.key == alternates)
        {
            settings.push((alternates.to_owned(), users(alternates).unwrap_or_default()));
        }
        let mut environment = settings_environment(&settings);
        environment.extend(
            cloning::unasking_environment(None)
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned())),
        );
        // Past every transport that runs a program here, or that one of the
        // Repository's own settings has run one.
        environment.push(("GIT_ALLOW_PROTOCOL".to_owned(), "https:http:ssh".to_owned()));
        if std::env::var_os("GIT_SSH_COMMAND").is_none() {
            environment.push((
                "GIT_SSH_COMMAND".to_owned(),
                users("core.sshcommand").unwrap_or_else(|| "ssh".to_owned()),
            ));
        }
        Ok(environment)
    }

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
        let scheme = url.split_once("://").map(|(scheme, _)| scheme);
        let reached = self.guarded_transports.split(':').any(|transport| {
            scheme.map_or_else(
                // `user@host:path` is ssh's, and a bare path this machine's.
                || match url.split_once(':') {
                    Some((host, _)) if host.contains('@') => transport == "ssh",
                    _ => transport == "file",
                },
                |scheme| scheme.eq_ignore_ascii_case(transport),
            )
        });
        if !reached {
            return Err(unreachable(url));
        }
        let sha = self.commit_to_push(root, branch).await?;
        let place = std::fs::create_dir_all(apart)
            .and_then(|()| tempfile::Builder::new().prefix("push-").tempdir_in(apart))
            .map_err(|error| failed(format!("the push could not be set up: {error}")))?;
        let repository = self.borrowing(root, place.path()).await.map_err(failed)?;
        let only = OnlyTo::new(url);
        let mut settings = only.settings;
        // Whoever's Git this is may have hooks of their own for every
        // Repository; what they would refuse was asked of them already.
        settings.push((
            "core.hooksPath".to_owned(),
            place.path().join("none").to_string_lossy().into_owned(),
        ));
        settings.push(("push.recurseSubmodules".to_owned(), "no".to_owned()));
        // Whoever's Git this is says how it signs in, and this Repository's
        // own configuration says nothing.
        let ssh = self.unasking_ssh(&repository).await;
        let mut environment = cloning::unasking_environment(ssh.as_deref())
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect::<Vec<_>>();
        environment.push((
            "GIT_ALLOW_PROTOCOL".to_owned(),
            self.guarded_transports.clone(),
        ));
        environment.extend(settings_environment(&settings));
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
            .await?;
        if let Err(why) = self
            .track(root, place.path(), branch, route, &made.sha)
            .await
        {
            tracing::info!("a pushed branch was not set to track where it went: {why}");
        }
        Ok(made)
    }

    /// A Repository in `place` with no refs, no hooks and no configuration but
    /// Git's own, holding every object the one at `root` does.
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
        if objects.contains(['\n', '\r', '"']) || objects.starts_with('#') {
            return Err("the repository's path cannot be borrowed from".to_owned());
        }
        let made = self
            .command(
                place,
                &[
                    "init",
                    "--quiet",
                    "--bare",
                    "--template=",
                    &format!("--object-format={format}"),
                    "push.git",
                ],
            )
            .await?;
        if !made.status.success() {
            return Err(String::from_utf8_lossy(&made.stderr).trim().to_owned());
        }
        let repository = place.join("push.git");
        let information = repository.join("objects").join("info");
        std::fs::create_dir_all(&information)
            .and_then(|()| std::fs::write(information.join("alternates"), format!("{objects}\n")))
            .map_err(|error| error.to_string())?;
        Ok(repository)
    }

    /// Has `branch` track where it was just pushed at `sha`, as a push from
    /// its own Repository would have: running none of its hooks, `place`
    /// holding none to run.
    async fn track(
        &self,
        root: &Path,
        place: &Path,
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
        let settings = settings_environment(&[
            (
                "core.hooksPath".to_owned(),
                place.join("none").to_string_lossy().into_owned(),
            ),
            (
                "hook.reference-transaction.enabled".to_owned(),
                "false".to_owned(),
            ),
        ]);
        let environment = settings
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect::<Vec<_>>();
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
                .run(root, &args, self.mutation_timeout, None, &environment)
                .await
                .map_err(String::from)?;
            if !output.status.success() {
                return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
            }
        }
        Ok(())
    }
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
