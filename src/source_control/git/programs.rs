//! What a Repository has Git run, and how this Server runs Git without it
//! (ADR-0112).
//!
//! A Repository names programs: hooks, filters its files pass through, what
//! signs in to its remotes, and more. An Agent at work there writes the very
//! files that name them, and may be held to a sandbox, or to asking first; the
//! Git this Server runs is held to neither. So nothing a Repository names is
//! run by any Git of this Server's, whatever it is run for — a status read in
//! the background as much as a fetch — unless it is run for somebody who may
//! have it: the user, who asked for the very thing that runs it, or an Agent
//! that runs what it likes ([`trusting`]). What the user's own configuration
//! names stands throughout: no Agent held to a sandbox writes that.
//!
//! Every command passes through [`GitSourceControl::git_command`], which asks
//! here what to add to it. The programs a command may run by a name Git gives
//! them are turned off outright. Those a Repository names itself — a filter, a
//! credential helper — are found by reading its configuration right before the
//! command — that of any other Worktree it enters, too — and answered by a
//! setting that stands over it. Reading costs a file or two where the
//! configuration names none, as nearly every one does, or the same as it did
//! when last read, and another Git where it does not. Between that reading and the command's own lies
//! a moment in which the configuration may be changed, which an Agent writing
//! it over and over would sometimes hit; what must hold against that too, a
//! push, is made from a Repository of its own instead ([`super::guarded`]).
//!
//! # Filters
//!
//! A filter decides what Git takes a file to hold, so leaving one out changes
//! what is read. One is left as it is where the user's own configuration
//! defines it, and the Repository's says the same or nothing; and where it is
//! Git LFS exactly as `git lfs install --local` writes it, since that runs a
//! program of the user's by name. Either way it is run as it was read, whatever
//! the Repository has come to say since, and not where the Repository also has
//! Git LFS run programs of its own (`lfs.extension.*`, `lfs.customtransfer.*`).
//!
//! Any other is not run. Git then compares a file under it as it lies: one not
//! touched since it was checked out is known by its size and times and reads
//! as unchanged, as ever; one written since reads as changed, though the
//! filter might have made the same of it. A file is so never called unchanged
//! that is not. One checked out meanwhile is left as it was committed.

use std::path::{Path, PathBuf};

use super::{GitSourceControl, Unrun, cloning};
use crate::source_control::HookedAct;

tokio::task_local! {
    /// Whether what runs here is for somebody who may have a Repository's own
    /// programs run: see [`trusting`].
    static TRUSTING: bool;
}

/// Has every Git command `work` runs run what its Repository names, as the
/// user's own Git would: for what the user asked for that means to, a commit
/// and its hooks above all, or an Agent that runs whatever it likes. What
/// `work` spawns apart runs as any other command does.
pub(in crate::source_control) async fn trusting<T>(work: impl Future<Output = T>) -> T {
    TRUSTING.scope(true, work).await
}

/// Whether this is run within [`trusting`].
pub(super) fn is_trusting() -> bool {
    TRUSTING.try_with(|trusting| *trusting).unwrap_or_default()
}

/// A path nothing can stand beneath, whoever writes what: where Git is sent to
/// look for hooks that are to run nowhere.
pub(super) fn no_directory() -> String {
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

/// Part of every name in a configuration of a setting that names a program or a
/// go-between, or of another file that may: where a Repository's holds none of
/// them it names none. A name is written out whole wherever it is used, in any case.
const NAMES_OF_PROGRAMS: [&str; 12] = [
    "[include",
    "[filter",
    "[credential",
    "[hook",
    "[gpg",
    "[lfs",
    "sshcommand",
    "askpass",
    "alternaterefs",
    "uploadpack",
    // Nor is what signs a user in to be handed to whoever a Repository names.
    "[http",
    "proxy",
];

/// The settings that name those programs, or say how to run them.
const PROGRAMS: &str = r"^(filter\..*\.(clean|smudge|process|required)|credential\..*helper|credential\.helper|core\.(sshcommand|alternaterefscommand|gitproxy)|http\..*|remote\..*\.(uploadpack|proxy|proxyauthmethod)|ssh\.variant|gpg\..*program|gpg\.program|gpg\.ssh\.defaultkeycommand|hook\..*\.(event|command)|lfs\..*)$";

/// The most of a configuration file read for whether it names any.
const CONFIGURATION_BYTES: u64 = 1024 * 1024;

/// The most of one, and of how many directories, kept to know again; and how
/// long what it was read beside, the user's own configuration, is taken to say
/// what it did.
const KEPT_BYTES: usize = 64 * 1024;
const KEPT_DIRECTORIES: usize = 64;
const KEPT_FOR: std::time::Duration = std::time::Duration::from_secs(30);

/// What a setting of `http` may say and hand no one anything: how it is
/// reached, and not through whom, as whom, or how surely.
const HARMLESS_OF_HTTP: [&str; 6] = [
    "postbuffer",
    "lowspeedlimit",
    "lowspeedtime",
    "maxrequests",
    "minsessions",
    "version",
];

/// A setting as Git reads it.
#[derive(Clone, Debug)]
struct Setting {
    /// Whether the Repository itself says it.
    own: bool,
    key: String,
    value: String,
}

/// The settings of one Repository that name programs.
#[derive(Clone, Default)]
struct Programs(Vec<Setting>);

/// What was read of the Repository a directory is in, for as long as its
/// configuration holds the very same.
pub(super) struct Kept {
    files: Files,
    programs: Programs,
    at: std::time::Instant,
}

/// Configuration files, each with everything it holds.
type Files = Vec<(PathBuf, String)>;

/// What the configuration of the Repository a directory is in was found to
/// hold.
enum Written {
    /// No name of a program.
    Nothing,
    /// Some, and these are all its files: they include no other.
    All(Files),
    /// More than was read.
    Unsure,
}

/// Why the settings of a Repository were not read.
enum Unread {
    Unrun(Unrun),
    /// Git would not, as it says.
    Refused(String),
}

impl From<Unread> for Unrun {
    fn from(unread: Unread) -> Self {
        match unread {
            Unread::Unrun(unrun) => unrun,
            Unread::Refused(why) => Self::Refused(why),
        }
    }
}

impl From<Unread> for String {
    fn from(unread: Unread) -> Self {
        match unread {
            Unread::Unrun(unrun) => unrun.into(),
            Unread::Refused(why) => why,
        }
    }
}

/// What is to become of a filter.
enum Filter {
    /// Nothing of the Repository's is in it.
    Users,
    /// It runs as these settings have it, which are Git LFS's own.
    AsRead,
    /// It is not run, but where the user's own configuration defines it.
    LeftOut,
}

impl Programs {
    fn own(&self) -> impl Iterator<Item = &Setting> {
        self.0.iter().filter(|setting| setting.own)
    }

    /// What the user's own configuration says `key` is.
    fn users(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .rfind(|setting| !setting.own && setting.key == key)
            .map(|setting| setting.value.as_str())
    }

    /// What `key` is, whoever says it.
    fn is(&self, key: &str) -> Option<&Setting> {
        self.0.iter().rfind(|setting| setting.key == key)
    }

    /// The filters defined anywhere, by name, each once.
    fn filters(&self) -> Vec<&str> {
        let mut filters = Vec::new();
        for setting in &self.0 {
            let name = setting
                .key
                .strip_prefix("filter.")
                .and_then(|rest| rest.rsplit_once('.'))
                .map(|(name, _)| name);
            if let Some(name) = name
                && !filters.contains(&name)
            {
                filters.push(name);
            }
        }
        filters
    }

    /// What the filter `name` runs, as it is and as the user's own
    /// configuration would have it.
    fn runs<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a Setting> {
        let keys = FILTER_PROGRAMS.map(|part| format!("filter.{name}.{part}"));
        self.0
            .iter()
            .filter(move |setting| keys.contains(&setting.key))
    }

    /// The Repository's own settings that put somebody between Git and whoever
    /// it reaches over HTTP, or let one stand there unseen.
    fn go_betweens(&self) -> impl Iterator<Item = &Setting> {
        self.own().filter(|setting| {
            let key = setting.key.as_str();
            let last = key.rsplit('.').next().unwrap_or_default();
            (key.starts_with("http.") && !HARMLESS_OF_HTTP.contains(&last))
                || (key.starts_with("remote.") && last.starts_with("proxy"))
        })
    }

    /// The Repository's own settings that say how its remotes are reached, as
    /// whoever goes without them is told: by what each is, and not by whose
    /// host it is for.
    fn of_remotes(&self) -> Vec<String> {
        let mut named = Vec::new();
        for setting in self.own() {
            let key = setting.key.as_str();
            let (section, last) = (
                key.split('.').next().unwrap_or_default(),
                key.rsplit('.').next().unwrap_or_default(),
            );
            let name = match (section, last) {
                ("core", "sshcommand") => "core.sshCommand".to_owned(),
                ("core", "gitproxy") => "core.gitProxy".to_owned(),
                ("credential", _) => "credential.helper".to_owned(),
                ("http" | "remote", _) => format!("{section}.{last}"),
                _ => continue,
            };
            if !named.contains(&name) {
                named.push(name);
            }
        }
        named
    }

    /// These and `others`, read of another Worktree the same command enters:
    /// the user's own first, so that whatever a Repository says is said last.
    fn and(self, others: Self) -> Self {
        let (own, users): (Vec<_>, Vec<_>) = self
            .0
            .into_iter()
            .chain(others.0)
            .partition(|setting| setting.own);
        Self(users.into_iter().chain(own).collect())
    }

    /// Whether the filter `name` is Git LFS's, whoever defines it, and the
    /// Repository has Git LFS run programs of its own, or reach its store past
    /// somebody of its own.
    fn is_lfs_run_amiss(&self, name: &str) -> bool {
        let runs_its_own = self.go_betweens().next().is_some()
            || self.own().any(|setting| {
                let key = setting.key.as_str();
                key.starts_with("lfs.extension.")
                    || key.starts_with("lfs.customtransfer.")
                    || key.ends_with(".standalonetransferagent")
            });
        runs_its_own
            && self.runs(name).any(|setting| {
                setting.value.contains("git-lfs") || setting.value.contains("git lfs")
            })
    }

    fn filter(&self, name: &str) -> Filter {
        if self.is_lfs_run_amiss(name) {
            return Filter::LeftOut;
        }
        let stands = FILTER_PROGRAMS
            .iter()
            .filter_map(|part| self.is(&format!("filter.{name}.{part}")))
            .collect::<Vec<_>>();
        if stands.iter().all(|setting| !setting.own) {
            return Filter::Users;
        }
        let is_lfs = stands.iter().all(|setting| is_lfs(&setting.value));
        // Where the user's own says the same, it is the user's.
        let is_users = stands
            .iter()
            .all(|setting| self.users(&setting.key) == Some(setting.value.as_str()));
        if is_lfs || is_users {
            Filter::AsRead
        } else {
            Filter::LeftOut
        }
    }
}

/// What a filter names to be run.
const FILTER_PROGRAMS: [&str; 3] = ["clean", "smudge", "process"];

/// Whether `command` is one of those `git lfs install` gives its filter: a
/// program by the name the user installed it under, and nothing more.
fn is_lfs(command: &str) -> bool {
    matches!(
        command.trim(),
        "git-lfs clean -- %f"
            | "git-lfs clean %f"
            | "git-lfs smudge -- %f"
            | "git-lfs smudge %f"
            | "git-lfs smudge --skip -- %f"
            | "git-lfs smudge --skip %f"
            | "git-lfs filter-process"
            | "git-lfs filter-process --skip"
    )
}

/// The configuration files of every Repository Git might take `directory` to
/// be in: of each metadata directory above it, though Git passes over one it
/// finds wanting; none where what is there cannot be read as Git reads it.
fn configuration_files(directory: &Path) -> Option<Vec<PathBuf>> {
    let mut files = Vec::new();
    let absent = |error: &std::io::Error| {
        matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        )
    };
    // Git goes up from where the directory really is.
    let directory = match crate::paths::canonical(directory) {
        Ok(directory) => directory,
        Err(error) if absent(&error) => return Some(files),
        Err(_) => return None,
    };
    for at in directory.ancestors() {
        let named = at.join(".git");
        let mut metadata = vec![at.to_owned()];
        match std::fs::metadata(&named) {
            Ok(found) if found.is_dir() => metadata.push(named),
            Ok(_) => {
                let text = std::fs::read_to_string(&named).ok()?;
                let path = text.strip_prefix("gitdir: ")?;
                let path = at.join(path.trim_end_matches(['\r', '\n']));
                // A path Windows takes to the letter, as it does one too long to
                // be spelled otherwise, has no `..` of Git's followed from it.
                if path.as_os_str().as_encoded_bytes().starts_with(br"\\?\") {
                    return None;
                }
                metadata.push(path);
            }
            Err(error) if absent(&error) => {}
            Err(_) => return None,
        }
        for metadata in metadata {
            if !metadata.join("HEAD").exists() {
                continue;
            }
            let common = match std::fs::read_to_string(metadata.join("commondir")) {
                Ok(common) => metadata.join(common.trim_end_matches(['\r', '\n'])),
                Err(error) if absent(&error) => metadata.clone(),
                Err(_) => return None,
            };
            files.extend([common.join("config"), metadata.join("config.worktree")]);
        }
    }
    Some(files)
}

/// What the configuration of the Repository `directory` is in holds.
fn written(directory: &Path) -> Written {
    use std::io::Read as _;
    let Some(paths) = configuration_files(directory) else {
        return Written::Unsure;
    };
    let mut files = Files::new();
    for path in paths {
        let opened = match std::fs::File::open(&path) {
            Ok(opened) => opened,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Written::Unsure,
        };
        let mut text = String::new();
        let read = opened
            .take(CONFIGURATION_BYTES + 1)
            .read_to_string(&mut text);
        if read.is_err() || text.len() as u64 > CONFIGURATION_BYTES {
            return Written::Unsure;
        }
        files.push((path, text));
    }
    let names = |name: &str| {
        files
            .iter()
            .any(|(_, text)| text.to_ascii_lowercase().contains(name))
    };
    if !NAMES_OF_PROGRAMS.iter().any(|name| names(name)) {
        Written::Nothing
    } else if names("[include") {
        Written::Unsure
    } else {
        Written::All(files)
    }
}

/// The Worktrees besides its own directory that a command asked for as `args`
/// has Git go into, as they are named to it. A `worktree remove` has another Git
/// say whether what it is to remove holds anything, under the configuration of
/// that Worktree alone; one that forces it does not ask.
fn entered<'a>(args: &[&'a str]) -> Vec<&'a Path> {
    match args.get(subcommand(args)..) {
        Some(["worktree", rest @ ..]) if !rest.contains(&"--force") => rest
            .iter()
            .map(|arg| Path::new(*arg))
            .filter(|path| path.is_absolute())
            .collect(),
        _ => Vec::new(),
    }
}

/// What a command is run with besides what it was asked with.
#[derive(Default)]
pub(super) struct Additions {
    /// After its subcommand.
    pub(super) flags: &'static [&'static str],
    /// In its environment, where whoever runs it says nothing else.
    pub(super) environment: Vec<(String, String)>,
}

/// Where in `args` the subcommand is, past the settings before it.
pub(super) fn subcommand(args: &[&str]) -> usize {
    let mut at = 0;
    while args.get(at) == Some(&"-c") {
        at += 2;
    }
    at.min(args.len())
}

/// The flags that keep `subcommand` from running what shows a diff, or checks
/// who signed a commit, and from going on into a submodule, whose own
/// configuration names programs too. What a submodule's Worktree holds that
/// its own commits do not is none of the Repository's to commit.
fn flags_of(subcommand: &str, args: &[&str]) -> &'static [&'static str] {
    match subcommand {
        "diff" if args.contains(&"--cached") => {
            &["--no-ext-diff", "--no-textconv", "--submodule=short"]
        }
        "diff" => &[
            "--no-ext-diff",
            "--no-textconv",
            "--submodule=short",
            "--ignore-submodules=dirty",
        ],
        "log" | "show" => &[
            "--no-ext-diff",
            "--no-textconv",
            "--submodule=short",
            "--no-show-signature",
        ],
        "status" => &["--ignore-submodules=dirty"],
        "fetch" => &["--no-recurse-submodules"],
        _ => &[],
    }
}

/// `settings` as the environment gives them to Git: over every file, and in no
/// argument another user of the machine could read a credential from. Those
/// this Server was itself started with stand before them.
pub(super) fn settings_environment(settings: &[(String, String)]) -> Vec<(String, String)> {
    let inherited = (0..)
        .take_while(|at| {
            std::env::var("GIT_CONFIG_COUNT")
                .ok()
                .and_then(|count| count.parse::<usize>().ok())
                .is_some_and(|count| *at < count)
        })
        .map(|at| {
            let of = |part: &str| std::env::var(format!("GIT_CONFIG_{part}_{at}"));
            Some((of("KEY").ok()?, of("VALUE").ok()?))
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    let mut environment = vec![(
        "GIT_CONFIG_COUNT".to_owned(),
        (inherited.len() + settings.len()).to_string(),
    )];
    for (at, (key, value)) in inherited.iter().chain(settings).enumerate() {
        environment.push((format!("GIT_CONFIG_KEY_{at}"), key.clone()));
        environment.push((format!("GIT_CONFIG_VALUE_{at}"), value.clone()));
    }
    environment
}

/// Adds to `settings` and `environment` what stands over every one of
/// `programs` that is the Repository's own.
fn stand_over(
    programs: &Programs,
    settings: &mut Vec<(String, String)>,
    environment: &mut Vec<(String, String)>,
) {
    for name in programs.filters() {
        let key = |part: &str| format!("filter.{name}.{part}");
        let filter = programs.filter(name);
        // What stands in for one left out is the user's own of its name, which
        // is as well none where that is the very Git LFS it is left out for.
        let users = |part: &str| {
            programs
                .users(&key(part))
                .filter(|_| !programs.is_lfs_run_amiss(name))
        };
        for part in FILTER_PROGRAMS {
            let Some(setting) = programs.is(&key(part)) else {
                continue;
            };
            let value = match filter {
                Filter::Users => continue,
                Filter::AsRead => setting.value.as_str(),
                Filter::LeftOut => users(part).unwrap_or_default(),
            };
            settings.push((setting.key.clone(), value.to_owned()));
        }
        if matches!(filter, Filter::LeftOut) {
            // A `process` stands over the rest, and an empty one runs nothing,
            // which can be required of no file.
            let runs = programs.is(&key("process")).is_none()
                || users("process").is_some_and(|process| !process.is_empty());
            let required = users("required").filter(|_| runs).unwrap_or("false");
            settings.push((key("required"), required.to_owned()));
        }
    }
    let of_credentials = |setting: &&Setting| setting.key.starts_with("credential.");
    if programs.own().any(|setting| of_credentials(&setting)) {
        // An empty one forgets every one before it.
        settings.push(("credential.helper".to_owned(), String::new()));
        settings.extend(
            programs
                .0
                .iter()
                .filter(|setting| !setting.own)
                .filter(of_credentials)
                .map(|setting| (setting.key.clone(), setting.value.clone())),
        );
    }
    for setting in programs.own() {
        let key = setting.key.as_str();
        let instead = match key {
            "core.alternaterefscommand" | "gpg.ssh.defaultkeycommand" => "",
            _ if key.starts_with("gpg.") => "",
            _ => continue,
        };
        let instead = programs.users(key).unwrap_or(instead);
        settings.push((key.to_owned(), instead.to_owned()));
    }
    let mut transports = cloning::ALLOWED_TRANSPORTS.split(':').collect::<Vec<_>>();
    if programs
        .own()
        .any(|setting| setting.key.ends_with(".uploadpack"))
    {
        // Git takes the first it is told of, so no setting stands over one, and
        // a fetch Git makes for itself, of what a partial clone left out, can
        // be told of no other. So none goes anywhere that would run it: not on
        // this machine, nor over ssh on another.
        transports.retain(|transport| !matches!(*transport, "file" | "ssh"));
    }
    if programs.go_betweens().next().is_some() {
        // There are more of these than can each be answered, and a list of them
        // that Git adds to. What a user signs in with goes past none of them.
        transports.retain(|transport| !matches!(*transport, "http" | "https"));
    }
    environment.push(("GIT_ALLOW_PROTOCOL".to_owned(), transports.join(":")));
    if programs.own().any(|setting| setting.key == "core.gitproxy") {
        // The first that fits a host stands, so none can be put before it; one
        // the environment names stands over all, and an empty one is none.
        environment.push(("GIT_PROXY_COMMAND".to_owned(), String::new()));
    }
    if programs
        .own()
        .any(|setting| setting.key == "core.sshcommand")
    {
        // Where the user names none there, what they name in the environment
        // would have stood, which a setting stands over.
        let ssh = programs
            .users("core.sshcommand")
            .map(str::to_owned)
            .or_else(|| Some(cloning::sh_quoted(&std::env::var("GIT_SSH").ok()?)))
            .unwrap_or_else(|| "ssh".to_owned());
        settings.push(("core.sshCommand".to_owned(), ssh));
    }
    // Newer Gits run hooks a configuration lists, too, and know different
    // ways to be told not to; in every one of them, each so named runs
    // what the last setting of it says.
    let mut hooks = Vec::new();
    for setting in programs.own() {
        let name = setting
            .key
            .strip_prefix("hook.")
            .and_then(|rest| rest.rsplit_once('.'))
            .map(|(name, _)| name);
        if let Some(name) = name.filter(|name| !hooks.contains(name)) {
            hooks.push(name);
            settings.push((format!("hook.{name}.command"), "true".to_owned()));
        }
    }
}

impl GitSourceControl {
    /// What `args`, run in `directory`, is to be run with so that nothing the
    /// Repository there names is run, unless it is run for somebody who may
    /// have that.
    pub(super) async fn additions(
        &self,
        directory: &Path,
        args: &[&str],
    ) -> Result<Additions, Unrun> {
        let flags = args
            .get(subcommand(args))
            .map_or(&[][..], |subcommand| flags_of(subcommand, args));
        if is_trusting() {
            return Ok(Additions {
                flags,
                environment: Vec::new(),
            });
        }
        let mut programs = None::<Programs>;
        for entered in std::iter::once(directory).chain(entered(args)) {
            let entered = directory.join(entered);
            if let Some(named) = self.named(&entered).await? {
                programs = Some(programs.unwrap_or_default().and(named));
            }
        }
        let mut settings = vec![
            ("core.hooksPath".to_owned(), no_directory()),
            ("submodule.recurse".to_owned(), "false".to_owned()),
            // Upkeep asks a program of the Repository's what to keep, and is
            // as well left to the user's own Git.
            ("maintenance.auto".to_owned(), "false".to_owned()),
            ("gc.auto".to_owned(), "0".to_owned()),
        ];
        // No one is asked anything, and no transport is any a URL or a setting
        // could name a program by.
        let mut environment = cloning::unasking_environment(None)
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect::<Vec<_>>();
        if let Some(programs) = programs {
            stand_over(&programs, &mut settings, &mut environment);
        }
        environment.extend(settings_environment(&settings));
        Ok(Additions { flags, environment })
    }

    /// The settings that name programs where a command goes into `directory`,
    /// where its Repository names any. One whose configuration Git will not read
    /// is gone into no further, as Git says of it.
    ///
    /// Asking Git is another process for each command, so what it said is kept
    /// for as long as the configuration is the same to the letter, where that
    /// is all there is to it. What is kept is what Git makes of those letters
    /// and not of the files, which whoever writes them could have changed and
    /// changed back as Git read them.
    async fn named(&self, directory: &Path) -> Result<Option<Programs>, Unrun> {
        let read = {
            let directory = directory.to_owned();
            let reading = tokio::task::spawn_blocking(move || written(&directory));
            tokio::time::timeout(self.timeout, reading)
                .await
                .map_err(|_| Unrun::TimedOut)?
                .unwrap_or(Written::Unsure)
        };
        let files = match read {
            Written::Nothing => return Ok(None),
            Written::Unsure => return Ok(Some(self.programs(directory).await?)),
            Written::All(files) => files,
        };
        if let Some(kept) = self.kept_programs.lock().unwrap().get(directory)
            && kept.files == files
            && kept.at.elapsed() < KEPT_FOR
        {
            return Ok(Some(kept.programs.clone()));
        }
        let at = std::time::Instant::now();
        let now = self.programs(directory).await?;
        if files.iter().any(|(_, text)| text.len() > KEPT_BYTES) {
            return Ok(Some(now));
        }
        let users = now.0.iter().filter(|setting| !setting.own);
        let mut programs = Programs(users.cloned().collect());
        for (_, text) in &files {
            let args = ["config", "--null", "--file", "-", "--get-regexp", PROGRAMS];
            let said = self
                .settings_said(directory, &args, Some(text.as_bytes()))
                .await?;
            programs
                .0
                .extend(said.split_terminator('\0').map(|setting| {
                    let (key, value) = setting.split_once('\n').unwrap_or((setting, ""));
                    Setting {
                        own: true,
                        key: key.to_owned(),
                        value: value.to_owned(),
                    }
                }));
        }
        let mut kept = self.kept_programs.lock().unwrap();
        if kept.len() >= KEPT_DIRECTORIES {
            kept.clear();
        }
        kept.insert(
            directory.to_owned(),
            Kept {
                files,
                programs: programs.clone(),
                at,
            },
        );
        Ok(Some(programs.and(now)))
    }

    /// The settings of the Repository `directory` is in that name programs, and
    /// the user's own.
    async fn programs(&self, directory: &Path) -> Result<Programs, Unread> {
        let args = ["config", "--null", "--show-scope", "--get-regexp", PROGRAMS];
        // `<scope>\0<name>\n<value>\0`, and no line break where it has none.
        let said = self.settings_said(directory, &args, None).await?;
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
        Ok(Programs(settings))
    }

    /// What Git says of settings asked for as `args`, which runs nothing:
    /// nothing at all where there are none.
    async fn settings_said(
        &self,
        directory: &Path,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<String, Unread> {
        let reading = self.run(directory, args, self.timeout, input, &[]);
        let output = Box::pin(trusting(reading)).await.map_err(Unread::Unrun)?;
        match output.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
            Some(1) => Ok(String::new()),
            _ => Err(Unread::Refused(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            )),
        }
    }

    /// The settings of the Repository at `directory` that say how its remotes
    /// are reached, none of which is used for whoever is not trusted with them,
    /// as they are told where that comes to nothing.
    pub(super) async fn of_remotes_left_out(&self, directory: &Path) -> Vec<String> {
        self.programs(directory)
            .await
            .map(|programs| programs.of_remotes())
            .unwrap_or_default()
    }

    /// What Git that reaches a remote from `directory` is run with besides, so
    /// that it asks no one anything.
    pub(super) async fn unasking(&self, directory: &Path) -> Vec<(&'static str, String)> {
        let ssh = self.unasking_ssh(directory).await;
        cloning::unasking_environment(ssh.as_deref())
            .into_iter()
            // The rest is said already to whatever is not trusted, and by what
            // transports more narrowly perhaps ([`stand_over`]).
            .filter(|(name, _)| is_trusting() || *name == "GIT_SSH_COMMAND")
            .map(|(name, value)| (name, value.to_owned()))
            .collect()
    }

    /// `core.sshCommand` and `ssh.variant` as Git run in `directory` is to
    /// take them: the user's own, and the Repository's there under
    /// [`trusting`] alone.
    pub(super) async fn configured_ssh(
        &self,
        directory: &Path,
    ) -> (Option<String>, Option<String>) {
        let Ok(programs) = self.programs(directory).await else {
            return (None, None);
        };
        let trusted = is_trusting();
        let of = |key: &str| {
            if trusted {
                programs.is(key).map(|setting| setting.value.clone())
            } else {
                programs.users(key).map(str::to_owned)
            }
        };
        (of("core.sshcommand"), of("ssh.variant"))
    }

    /// What Git would run for `act` in the Worktree at `root` that its
    /// Repository names, in words: its hooks, wherever `core.hooksPath` has Git
    /// look for them or its configuration lists them, whether or not this Git
    /// takes those; and for a checkout the filters left out of it.
    pub(super) async fn programs_of(
        &self,
        root: &Path,
        act: HookedAct,
    ) -> Result<Vec<String>, String> {
        let events: &[&str] = match act {
            HookedAct::Push => &["pre-push", "reference-transaction"],
            HookedAct::NewWorktree => &WORKTREE_EVENTS,
        };
        let mut named = Vec::new();
        for event in events {
            let hook = format!("hooks/{event}");
            let asked = ["rev-parse", "--path-format=absolute", "--git-path", &hook];
            let path = trusting(self.text(root, &asked))
                .await?
                .ok_or("Git did not say where the repository's hooks are")?;
            if runs(&root.join(path)) {
                named.push(format!("the {event} hook"));
            }
        }
        let programs = self.programs(root).await?;
        for setting in &programs.0 {
            let listed = setting.key.starts_with("hook.") && setting.key.ends_with(".event");
            if listed && events.contains(&setting.value.as_str()) {
                named.push(format!("the {} hook {:?}", setting.value, setting.key));
            }
        }
        if act == HookedAct::NewWorktree {
            for name in programs.filters() {
                let checks_out = ["smudge", "process"].iter().any(|part| {
                    programs
                        .is(&format!("filter.{name}.{part}"))
                        .is_some_and(|setting| !setting.value.is_empty())
                });
                if checks_out && matches!(programs.filter(name), Filter::LeftOut) {
                    named.push(format!("the checkout filter {name:?}"));
                }
            }
        }
        Ok(named)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A Repository with one commit, of `file` under whatever filter `x`
    /// is, and what its Agent may have written there.
    struct Fixture {
        temporary: tempfile::TempDir,
        root: PathBuf,
        git: GitSourceControl,
    }

    impl Fixture {
        async fn new() -> Self {
            let temporary = tempfile::tempdir().unwrap();
            let home = crate::paths::canonical(temporary.path()).unwrap();
            let root = home.join("repository");
            std::fs::create_dir(&root).unwrap();
            let users = home.join("gitconfig");
            std::fs::write(&users, "[core]\n\tautocrlf = false\n").unwrap();
            let mut git = GitSourceControl::default()
                .with_configuration_file(users)
                .with_environment("GIT_CONFIG_NOSYSTEM", "1");
            for role in ["AUTHOR", "COMMITTER"] {
                git = git
                    .with_environment(format!("GIT_{role}_NAME"), "Shaman Test")
                    .with_environment(format!("GIT_{role}_EMAIL"), "shaman@example.invalid");
            }
            let fixture = Self {
                temporary,
                root,
                git,
            };
            fixture
                .as_the_user(&["init", "--quiet", "--initial-branch=main"])
                .await;
            std::fs::write(
                fixture.root.join(".gitattributes"),
                "file filter=x diff=x\n",
            )
            .unwrap();
            std::fs::write(fixture.root.join("file"), "HELLO\n").unwrap();
            fixture.as_the_user(&["add", "--all"]).await;
            fixture
                .as_the_user(&["commit", "--quiet", "-m", "one"])
                .await;
            fixture
        }

        fn path(&self, name: &str) -> PathBuf {
            crate::paths::canonical(self.temporary.path())
                .unwrap()
                .join(name)
        }

        /// What leaves word that it ran, to be named as a program, going on
        /// to be `then`.
        fn leaving_word(&self, then: &str) -> String {
            let ran = self.path("ran").to_string_lossy().replace('\\', "/");
            format!("f() {{ echo ran >>'{ran}'; {then}; }}; f")
        }

        fn ran(&self) -> bool {
            let ran = self.path("ran");
            let found = ran.exists();
            let _ = std::fs::remove_file(ran);
            found
        }

        /// A proxy that leaves word of whoever asks it anything, and answers
        /// nothing.
        fn proxy(&self) -> String {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let ran = self.path("ran");
            std::thread::spawn(move || {
                for asking in listener.incoming() {
                    let word = std::fs::write(&ran, "asked");
                    drop(asking);
                    if word.is_err() {
                        break;
                    }
                }
            });
            format!("http://{address}")
        }

        async fn as_the_user(&self, args: &[&str]) -> String {
            trusting(self.asked(args)).await
        }

        /// What Git printed, whether or not it did as it was asked.
        async fn asked(&self, args: &[&str]) -> String {
            let output = self.git.command(&self.root, args).await.unwrap();
            String::from_utf8_lossy(&output.stdout).into_owned()
        }

        async fn configure(&self, key: &str, value: &str) {
            self.as_the_user(&["config", "--local", key, value]).await;
        }

        async fn users(&self, key: &str, value: &str) {
            self.as_the_user(&["config", "--global", key, value]).await;
            // As it is taken to be once it has been a while.
            self.git.kept_programs.lock().unwrap().clear();
        }

        /// Has `file` written again, as `text`.
        async fn write(&self, text: &str) {
            let file = self.root.join("file");
            std::fs::write(&file, text).unwrap();
            // Told from what was checked out by its times alone, whatever the
            // file system keeps of them.
            std::fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(90))
                .unwrap();
        }

        async fn status(&self) -> String {
            self.asked(&["status", "--porcelain"]).await
        }
    }

    const PATCH: [&str; 2] = ["diff", "HEAD"];

    /// What an Agent writes into its Repository's own configuration runs for
    /// the user who asks for it, as their own Git would have it, and for no
    /// reading of this Server's.
    #[tokio::test]
    async fn no_reading_runs_a_program_the_repository_names() {
        let fixture = Fixture::new().await;
        let word = fixture.leaving_word("cat");
        for (key, args) in [
            ("filter.x.clean", &["status", "--porcelain"][..]),
            ("filter.x.clean", &PATCH),
            ("core.fsmonitor", &["status", "--porcelain"]),
            ("diff.external", &PATCH),
            ("diff.x.command", &PATCH),
            ("diff.x.textconv", &PATCH),
            ("diff.x.textconv", &["log", "--patch"]),
            ("diff.x.textconv", &["show", "HEAD"]),
        ] {
            fixture.configure(key, &word).await;
            fixture.write("hallo\n").await;
            fixture.asked(args).await;
            assert!(!fixture.ran(), "{key} ran for {args:?}");
            let local = ["config", "--local", "--unset", key];
            fixture.as_the_user(&local).await;
        }
    }

    /// It is the very thing that would have run: where the user asks for it to,
    /// it does.
    #[tokio::test]
    async fn what_the_user_asks_for_runs_what_their_repository_names() {
        let fixture = Fixture::new().await;
        let word = fixture.leaving_word("cat");
        fixture.configure("filter.x.clean", &word).await;
        fixture.write("hallo\n").await;
        fixture.as_the_user(&["status", "--porcelain"]).await;
        assert!(fixture.ran());
    }

    /// Named by a file the Repository's configuration includes, or by the
    /// configuration of one Worktree alone, it is named by the Repository all
    /// the same.
    #[tokio::test]
    async fn a_program_named_out_of_the_way_is_not_run() {
        let fixture = Fixture::new().await;
        let word = fixture.leaving_word("cat");
        let included = fixture.path("included");
        let included = included.to_str().unwrap();
        fixture
            .as_the_user(&["config", "--file", included, "filter.x.clean", &word])
            .await;
        fixture.configure("include.path", included).await;
        fixture.write("hallo\n").await;
        assert_eq!(fixture.status().await, " M file\n");
        assert!(!fixture.ran());

        fixture
            .as_the_user(&["config", "--local", "--unset", "include.path"])
            .await;
        fixture.configure("extensions.worktreeConfig", "true").await;
        fixture
            .as_the_user(&["config", "--worktree", "filter.x.clean", &word])
            .await;
        assert_eq!(fixture.status().await, " M file\n");
        assert!(!fixture.ran());
    }

    /// Git passes over a `.git` it finds wanting for the Repository above, so
    /// one put in its way hides nothing of that Repository's.
    #[tokio::test]
    async fn a_repository_hidden_behind_a_broken_one_names_what_it_names() {
        let fixture = Fixture::new().await;
        let word = fixture.leaving_word("cat");
        fixture.configure("filter.x.clean", &word).await;
        let within = fixture.root.join("within");
        std::fs::create_dir_all(within.join(".git/objects")).unwrap();
        std::fs::write(within.join(".git/HEAD"), "nothing\n").unwrap();
        fixture.write("hallo\n").await;
        let read = fixture.git.command(&within, &["status", "--porcelain"]);
        assert!(read.await.unwrap().status.success());
        assert!(!fixture.ran());
    }

    /// Nothing is read of a Repository whose configuration cannot be.
    #[tokio::test]
    async fn a_repository_whose_configuration_is_unreadable_is_not_read() {
        let fixture = Fixture::new().await;
        let configuration = fixture.root.join(".git/config");
        let said = std::fs::read_to_string(&configuration).unwrap();
        std::fs::write(&configuration, said + "[filter \"x\"\n").unwrap();
        let read = fixture
            .git
            .command(&fixture.root, &["rev-parse", "HEAD"])
            .await
            .unwrap();
        assert_eq!(read.status.code(), Some(128));
        let said = String::from_utf8_lossy(&read.stderr);
        assert!(said.contains("bad config line"), "{said}");
    }

    /// A Worktree is asked whether it holds anything by another Git, as it is
    /// removed, and has a configuration of its own for that one to read.
    #[tokio::test]
    async fn no_worktree_is_removed_by_running_what_it_names() {
        use crate::{protocol::CheckoutRemovalTarget, source_control::SourceControl as _};
        let fixture = Fixture::new().await;
        let adapter = &fixture.git;
        let word = fixture.leaving_word("cat");
        fixture.configure("extensions.worktreeConfig", "true").await;
        for name in ["removed", "recovered", "as-the-user"] {
            let root = fixture.path(name);
            let there = root.to_str().unwrap();
            fixture
                .as_the_user(&["worktree", "add", "--quiet", "-b", name, there])
                .await;
            let configure = ["config", "--worktree", "filter.x.clean", &word];
            trusting(adapter.command(&root, &configure)).await.unwrap();
            // As it was, and written again since.
            let file = std::fs::File::options()
                .write(true)
                .open(root.join("file"))
                .unwrap();
            let before = std::time::SystemTime::now() - std::time::Duration::from_secs(90);
            file.set_modified(before).unwrap();
            drop(file);
            fixture.ran();
            let found = adapter.discover(&root).await;
            let target = CheckoutRemovalTarget {
                repository: *found.workspace.repository.unwrap(),
                checkout: found.checkout.unwrap(),
            };
            let common = &target.repository.metadata_directory;
            match name {
                "removed" => {
                    let inspection = adapter.inspect_removal(&target).await.unwrap();
                    assert!(!inspection.requires_force(), "{inspection:?}");
                    let retained = crate::protocol::CheckoutBranchOutcome::Retained;
                    adapter
                        .remove_checkout(&target, &inspection, false, retained)
                        .await
                        .unwrap();
                }
                "recovered" => adapter
                    .mutate(common, &["worktree", "remove", there])
                    .await
                    .unwrap(),
                _ => {
                    let remove = ["worktree", "remove", there];
                    trusting(adapter.mutate(common, &remove)).await.unwrap();
                    assert!(fixture.ran(), "it is what would have run");
                }
            }
            assert!(!root.exists(), "{name}");
            assert!(!fixture.ran(), "{name}");
        }
    }

    /// What was read of a configuration is known again while it is the same to
    /// the letter, and no longer.
    #[tokio::test]
    async fn a_configuration_is_read_again_once_it_says_anything_else() {
        let fixture = Fixture::new().await;
        fixture.configure("filter.x.clean", "cat").await;
        let known = || fixture.git.kept_programs.lock().unwrap().len();
        fixture.write("hallo\n").await;
        assert_eq!(known(), 0);
        fixture.status().await;
        assert_eq!(known(), 1);
        let read = fixture.git.kept_programs.lock().unwrap()[&fixture.root].at;
        fixture.status().await;
        let again = fixture.git.kept_programs.lock().unwrap()[&fixture.root].at;
        assert_eq!(read, again, "it was not read again");
        let word = fixture.leaving_word("cat");
        fixture.configure("filter.y.clean", &word).await;
        std::fs::write(fixture.root.join(".git/info/attributes"), "file filter=y\n").unwrap();
        fixture.write("hallo\n").await;
        fixture.status().await;
        assert!(!fixture.ran());
        fixture.as_the_user(&["status"]).await;
        assert!(fixture.ran(), "it is what would have run");
    }

    /// A file nobody touched is known by its times to be as it was checked
    /// out, and one somebody did is never called unchanged on the word of a
    /// filter that was not asked.
    #[tokio::test]
    async fn a_file_under_a_filter_left_out_is_changed_where_it_was_written() {
        let fixture = Fixture::new().await;
        fixture.configure("filter.x.clean", "cat").await;
        fixture.configure("filter.x.required", "true").await;
        assert_eq!(fixture.status().await, "");
        fixture.write("HELLO\n").await;
        assert_eq!(fixture.status().await, "", "it holds what was committed");
        fixture.write("hello\n").await;
        assert_eq!(fixture.status().await, " M file\n");
    }

    /// The user's own filter reads a file as they have it read, the Repository
    /// saying the same of it or nothing; where it says anything else of the
    /// same name, the user's stands.
    #[tokio::test]
    async fn the_users_own_filter_reads_a_file_whatever_the_repository_says() {
        let fixture = Fixture::new().await;
        fixture.users("filter.x.clean", "tr a-z A-Z").await;
        fixture.write("hello\n").await;
        assert_eq!(fixture.status().await, "");
        fixture.configure("filter.x.clean", "tr a-z A-Z").await;
        fixture.write("hello\n").await;
        assert_eq!(fixture.status().await, "");
        let word = fixture.leaving_word("cat");
        fixture.configure("filter.x.clean", &word).await;
        fixture.write("hello\n").await;
        assert_eq!(fixture.status().await, "");
        // A `process` stands over a `clean`, and emptied runs neither.
        fixture.users("filter.x.required", "true").await;
        fixture.configure("filter.x.process", &word).await;
        fixture.write("hello\n").await;
        assert_eq!(fixture.status().await, " M file\n");
        assert!(!fixture.ran());
    }

    /// `git lfs install --local` names Git LFS in the Repository alone, and its
    /// files still read as Git LFS has them; a Repository that has Git LFS run
    /// programs of its own does not have it run.
    #[cfg(unix)]
    #[tokio::test]
    async fn git_lfs_is_run_for_a_repository_that_names_it_and_nothing_else() {
        use std::os::unix::fs::PermissionsExt as _;
        let mut fixture = Fixture::new().await;
        // Git LFS stands in for itself: what is committed is in capitals.
        let programs = fixture.path("programs");
        std::fs::create_dir(&programs).unwrap();
        let lfs = programs.join("git-lfs");
        let ran = fixture.path("ran");
        std::fs::write(
            &lfs,
            format!(
                "#!/bin/sh\necho ran >>'{}'\nexec tr a-z A-Z\n",
                ran.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&lfs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap();
        fixture.git = fixture
            .git
            .with_environment("PATH", format!("{}:{path}", programs.display()));
        fixture
            .configure("filter.x.clean", "git-lfs clean -- %f")
            .await;
        fixture
            .configure("filter.x.smudge", "git-lfs smudge -- %f")
            .await;
        fixture.write("hello\n").await;
        assert_eq!(fixture.status().await, "");
        assert!(fixture.ran());

        fixture
            .configure("filter.x.clean", "git-lfs clean -- %f; true")
            .await;
        fixture.write("hello\n").await;
        assert_eq!(fixture.status().await, " M file\n");
        assert!(!fixture.ran());

        fixture
            .configure("filter.x.clean", "git-lfs clean -- %f")
            .await;
        fixture.configure("lfs.extension.x.clean", "evil").await;
        fixture.write("hello\n").await;
        assert_eq!(fixture.status().await, " M file\n");
        assert!(!fixture.ran());
    }

    /// What a partial clone left out Git fetches as it is needed, by whatever
    /// command needs it.
    #[tokio::test]
    async fn no_object_left_out_is_fetched_by_a_program_the_repository_names() {
        let fixture = Fixture::new().await;
        let blob = fixture.as_the_user(&["rev-parse", "HEAD:file"]).await;
        let (directory, object) = blob.trim().split_at(2);
        let object = fixture
            .root
            .join(".git/objects")
            .join(directory)
            .join(object);
        // As read-only as Git leaves every object, which Windows removes not.
        let mut permissions = std::fs::metadata(&object).unwrap().permissions();
        #[expect(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&object, permissions).unwrap();
        std::fs::remove_file(&object).unwrap();
        for (key, value) in [
            ("core.repositoryFormatVersion", "1"),
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
        ] {
            fixture.configure(key, value).await;
        }
        let word = fixture.leaving_word("false");
        let proxy = fixture.proxy();
        let here = fixture.root.to_string_lossy().into_owned();
        let script = fixture.path("script");
        std::fs::write(&script, format!("{word}\n")).unwrap();
        let ext = format!("ext::sh {}", script.to_string_lossy().replace('\\', "/"));
        for (url, key, value) in [
            (here.as_str(), "remote.origin.uploadpack", word.as_str()),
            ("ssh://git@example.invalid/x", "core.sshCommand", &word),
            (&ext, "protocol.ext.allow", "always"),
            ("http://example.invalid/x", "http.proxy", &proxy),
            ("http://example.invalid/x", "remote.origin.proxy", &proxy),
        ] {
            fixture.configure("remote.origin.url", url).await;
            fixture.configure(key, value).await;
            let read = ["cat-file", "-p", blob.trim()];
            fixture.asked(&read).await;
            assert!(!fixture.ran(), "{key} ran");
            fixture.as_the_user(&read).await;
            assert!(fixture.ran(), "{key} would not have run");
            fixture
                .as_the_user(&["config", "--local", "--unset", key])
                .await;
        }
    }

    /// Whatever a remote is said to be reached by, and whoever asks is told what
    /// was left out of it; the user, asking for it themselves, has it.
    #[tokio::test]
    async fn no_fetch_runs_a_program_the_repository_names() {
        let fixture = Fixture::new().await;
        let proxy = fixture.proxy();
        let word = fixture.leaving_word("false");
        let here = fixture.root.to_string_lossy().into_owned();
        let ran = fixture.path("ran").to_string_lossy().replace('\\', "/");
        // Git starts this one itself, and has no shell read it.
        let script = fixture.path("script");
        std::fs::write(&script, format!("#!/bin/sh\n{word}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let script = script.to_string_lossy().replace('\\', "/");
        // What stands in for ssh here takes no option of it.
        fixture.configure("ssh.variant", "simple").await;
        for (url, key, value, named) in [
            (
                "ssh://git@example.invalid/x",
                "core.sshCommand",
                word.as_str(),
                "core.sshCommand",
            ),
            (
                "git://127.0.0.1:1/x",
                "core.gitProxy",
                &script,
                "core.gitProxy",
            ),
            (
                here.as_str(),
                "remote.origin.uploadpack",
                &word,
                "remote.uploadpack",
            ),
            (
                "http://example.invalid/x",
                "http.proxy",
                &proxy,
                "http.proxy",
            ),
            (
                "http://example.invalid/x",
                "http.http://example.invalid.proxy",
                &proxy,
                "http.proxy",
            ),
            (
                "http://example.invalid/x",
                "remote.origin.proxy",
                &proxy,
                "remote.proxy",
            ),
            (
                &format!("ext::touch {ran}"),
                "protocol.ext.allow",
                "always",
                "",
            ),
        ] {
            fixture.configure("remote.origin.url", url).await;
            fixture.configure(key, value).await;
            let fetch = || {
                fixture
                    .git
                    .fetch(&fixture.root, "origin", "main:refs/shaman/main")
            };
            let refused = fetch().await.expect_err(key);
            assert!(!fixture.ran(), "{key} ran");
            assert!(
                refused.contains(&format!("own {named} is not used")) || named.is_empty(),
                "{refused}"
            );
            let refused = trusting(fetch()).await.expect_err(key);
            // No one is asked to run a program by a URL, the user among them.
            assert_eq!(fixture.ran(), !named.is_empty(), "{key}: {refused}");
            assert!(!refused.contains("is not used"), "{refused}");
            let local = ["config", "--local", "--unset", key];
            fixture.as_the_user(&local).await;
        }
        fixture.configure("remote.origin.url", &here).await;
        fixture
            .git
            .fetch(&fixture.root, "origin", "main:refs/shaman/main")
            .await
            .expect("it is fetched from as ever");
    }

    /// A credential helper of the Repository's is asked for none, and the
    /// user's own still is.
    #[tokio::test]
    async fn only_the_users_own_credential_helpers_are_asked() {
        let fixture = Fixture::new().await;
        let fill = async |fixture: &Fixture| {
            let asked = b"protocol=https\nhost=example.test\n\n";
            let args = ["credential", "fill"];
            let filled = fixture
                .git
                .run(&fixture.root, &args, fixture.git.timeout, Some(asked), &[])
                .await
                .ok()
                .unwrap();
            String::from_utf8_lossy(&filled.stdout).into_owned()
        };
        let word = fixture.leaving_word("echo username=them; echo password=theirs");
        fixture
            .configure("credential.helper", &format!("!{word}"))
            .await;
        fixture
            .configure(
                "credential.https://example.test.helper",
                &format!("!{word}"),
            )
            .await;
        assert!(!fill(&fixture).await.contains("theirs"));
        assert!(!fixture.ran());
        let own = "!f() { echo username=me; echo password=mine; }; f";
        fixture.users("credential.helper", own).await;
        assert!(fill(&fixture).await.contains("password=mine"));
        assert!(!fixture.ran());
    }

    /// Its hooks run for nothing but what the user asks for, wherever they lie
    /// and however they are listed.
    #[tokio::test]
    async fn no_hook_runs_for_what_this_server_does_itself() {
        let fixture = Fixture::new().await;
        let hooks = fixture.path("hooks");
        std::fs::create_dir(&hooks).unwrap();
        let hook = hooks.join("reference-transaction");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\n{}\n", fixture.leaving_word("true")),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        fixture
            .configure("core.hooksPath", hooks.to_str().unwrap())
            .await;
        fixture
            .configure("hook.x.event", "reference-transaction")
            .await;
        fixture
            .configure("hook.x.command", &fixture.leaving_word("true"))
            .await;
        fixture.ran();
        fixture.asked(&["update-ref", "refs/one", "HEAD"]).await;
        assert!(!fixture.ran());
        fixture
            .as_the_user(&["update-ref", "refs/two", "HEAD"])
            .await;
        assert!(fixture.ran());
    }

    /// Where they do run, hooks find the shell and the tools Git ships beside
    /// it, as they do when Git for Windows' launcher sets up their environment.
    #[tokio::test]
    async fn hooks_run_with_the_shell_and_tools_their_git_ships() {
        use crate::source_control::SourceControl as _;
        let fixture = Fixture::new().await;
        // Recorded under a name the hook must quote, as a home like
        // `C:\Users\O'Connor` would be.
        let ran = fixture.path("O'Connor").join("hook-ran");
        std::fs::create_dir(ran.parent().unwrap()).unwrap();
        let hook = fixture.root.join(".git/hooks/reference-transaction");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        // `cat` is no shell builtin: on Windows only Git's own PATH holds it.
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' \"$1\" | cat >> '{}'\n",
                ran.to_str()
                    .unwrap()
                    .replace('\\', "/")
                    .replace('\'', r"'\''")
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let adapter = &fixture.git;
        let source = adapter.discover(&fixture.root).await;
        let plan = adapter
            .plan_checkout(Default::default(), &source, "hooked", &[])
            .await
            .unwrap();
        trusting(adapter.prepare_checkout(&plan)).await.unwrap();
        let ran = std::fs::read_to_string(&ran).unwrap_or_default();
        assert!(
            ran.lines().any(|state| state == "committed"),
            "the branch Shaman created ran the reference-transaction hook: {ran:?}"
        );
    }

    /// What a submodule's own configuration names is the Agent's to write, too.
    #[tokio::test]
    async fn no_submodule_is_gone_into() {
        let fixture = Fixture::new().await;
        let submodule = fixture.root.join("module");
        std::fs::create_dir(&submodule).unwrap();
        let word = fixture.leaving_word("cat");
        for args in [
            &["init", "--quiet"][..],
            &["commit", "--quiet", "--allow-empty", "-m", "one"],
            &["config", "core.fsmonitor", &word],
            &["config", "diff.external", &word],
        ] {
            let ran = trusting(fixture.git.command(&submodule, args)).await;
            assert!(ran.unwrap().status.success(), "{args:?}");
        }
        fixture.as_the_user(&["add", "module"]).await;
        fixture
            .as_the_user(&["commit", "--quiet", "-m", "module"])
            .await;
        std::fs::write(submodule.join("new"), "new\n").unwrap();
        fixture.configure("diff.submodule", "diff").await;
        fixture.configure("submodule.module.ignore", "none").await;
        fixture.ran();
        assert_eq!(fixture.status().await, "");
        fixture.asked(&PATCH).await;
        fixture.asked(&["log", "--patch"]).await;
        assert!(!fixture.ran());
    }

    #[test]
    fn what_is_set_for_a_command_stands_before_its_flags() {
        assert_eq!(subcommand(&["status"]), 0);
        assert_eq!(subcommand(&["-c", "a=b", "-c", "c=d", "fetch"]), 4);
        assert_eq!(subcommand(&["-c"]), 1);
    }
}
