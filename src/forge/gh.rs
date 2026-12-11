//! The GitHub CLI, asked only for what it alone knows: the token it keeps
//! for a host, its version, and which hosts and accounts it is logged in to
//! (ADR-0109). It is run only once something needs it, never as a Server
//! starts, at most [`GH_PROCESS_CONCURRENCY`] at once, each with prompts off,
//! its debug output and enterprise tokens taken away, and — on Linux, where
//! the session has no bus of its own — the D-Bus session bus disabled, so
//! its keyring lookup cannot leak a `dbus-launch` daemon each time.

use std::{path::PathBuf, process::Stdio, sync::Mutex, time::Duration};

use tokio::sync::Semaphore;
use zeroize::Zeroizing;

use super::{
    ForgeEnvironment, ForgeHost,
    held::{Expiring, after, lock},
};
use crate::{clock::ServerClock, redaction::Secret};

/// The most `gh` processes a Server runs at once.
pub const GH_PROCESS_CONCURRENCY: usize = 4;

/// The first version of `gh` that lists its accounts as JSON.
const JSON_SINCE: (u32, u32, u32) = (2, 81, 0);

/// What a `gh` subprocess is given of the Server's environment, where the
/// Server's environment is one a test fixed: the variables `gh` reads the
/// accounts it answers for from.
const PASSED: &[&str] = &["GH_TOKEN", "GITHUB_TOKEN", "GH_HOST", "GH_CONFIG_DIR"];
/// What a `gh` subprocess is never given: one prints its traffic, tokens
/// and all, and the others would answer for a host they were not meant for.
const CLEARED: &[&str] = &["GH_DEBUG", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"];

/// Why `gh` gave no token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GhFailure {
    /// It is not installed, or cannot be run.
    Missing,
    /// It is not logged in to the host, or as that account.
    NotSignedIn,
    /// It took longer than it may.
    TimedOut,
    /// It failed otherwise.
    Failed(String),
}

impl GhFailure {
    /// How long a lookup failing so is remembered before `gh` is asked
    /// again: a while for `gh` missing or signed out, which a person fixes,
    /// and not at all for a failure that may pass.
    fn remembered_for(&self, missing: Duration) -> Duration {
        match self {
            Self::Missing | Self::NotSignedIn => missing,
            Self::TimedOut | Self::Failed(_) => Duration::ZERO,
        }
    }
}

/// The accounts `gh` reports itself logged in to, by host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GhAccounts {
    pub(crate) hosts: Vec<(ForgeHost, Vec<String>)>,
}

/// What a Server has learnt of `gh` so far.
#[derive(Clone, Debug, Default)]
pub(crate) struct GhStanding {
    /// Whether it ran; `None` until it was first run.
    pub(crate) installed: Option<bool>,
    pub(crate) version: Option<String>,
    /// Whether it refused `--json`, being older than 2.81.0.
    pub(crate) lacks_json: bool,
}

impl GhStanding {
    /// Whether its user would do well to update it: it is older than the
    /// first version that lists its accounts as JSON.
    pub(crate) fn upgrade_suggested(&self) -> bool {
        self.lacks_json
            || self
                .version
                .as_deref()
                .and_then(parse_version)
                .is_some_and(|version| version < JSON_SINCE)
    }
}

type TokenAnswer = Result<Secret, GhFailure>;

/// How many hosts and accounts' tokens are remembered.
const TOKENS_KEPT: usize = 32;

/// The tokens `gh` gave, or why not, per host and account asked for.
type Tokens = Expiring<(ForgeHost, Option<String>), TokenAnswer>;

/// The GitHub CLI, as a Server runs it.
pub(crate) struct GhCli {
    program: PathBuf,
    environment: ForgeEnvironment,
    /// Where the session's own D-Bus is looked for, where not the user's
    /// `/run/user/<uid>`: on Linux alone, where `gh` reaches a keyring over
    /// it.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    user_runtime_dir: Option<PathBuf>,
    timeout: Duration,
    token_ttl: Duration,
    missing_ttl: Duration,
    clock: ServerClock,
    running: Semaphore,
    tokens: Mutex<Tokens>,
    accounts: Mutex<Expiring<(), Result<GhAccounts, GhFailure>>>,
    /// The hosts it listed whenever it last did, however long ago.
    listed: Mutex<Vec<ForgeHost>>,
    standing: Mutex<GhStanding>,
}

pub(crate) struct GhSettings {
    pub(crate) program: PathBuf,
    pub(crate) environment: ForgeEnvironment,
    pub(crate) user_runtime_dir: Option<PathBuf>,
    pub(crate) timeout: Duration,
    pub(crate) token_ttl: Duration,
    pub(crate) missing_ttl: Duration,
    pub(crate) clock: ServerClock,
}

/// What one run of `gh` gave back.
struct Ran {
    success: bool,
    stdout: Zeroizing<Vec<u8>>,
    stderr: String,
}

impl GhCli {
    pub(crate) fn new(settings: GhSettings) -> Self {
        Self {
            program: settings.program,
            environment: settings.environment,
            user_runtime_dir: settings.user_runtime_dir,
            timeout: settings.timeout,
            token_ttl: settings.token_ttl,
            missing_ttl: settings.missing_ttl,
            clock: settings.clock,
            running: Semaphore::new(GH_PROCESS_CONCURRENCY),
            tokens: Mutex::new(Expiring::new(TOKENS_KEPT)),
            accounts: Mutex::new(Expiring::new(1)),
            listed: Mutex::default(),
            standing: Mutex::default(),
        }
    }

    /// What has been learnt of `gh` so far, asking its version first where
    /// it has not been asked yet.
    pub(crate) async fn standing(&self) -> GhStanding {
        let asked = lock(&self.standing).version.is_some();
        if !asked && lock(&self.standing).installed != Some(false) {
            self.ask_version().await;
        }
        lock(&self.standing).clone()
    }

    async fn ask_version(&self) {
        match self.run(&["--version"]).await {
            Ok(ran) if ran.success => {
                let text = String::from_utf8_lossy(&ran.stdout).into_owned();
                let version = text
                    .split_whitespace()
                    .skip_while(|word| *word != "version")
                    .nth(1)
                    .map(str::to_owned);
                let mut standing = lock(&self.standing);
                standing.installed = Some(true);
                standing.version = version;
            }
            Ok(_) => {}
            Err(GhFailure::Missing) => lock(&self.standing).installed = Some(false),
            Err(_) => {}
        }
    }

    /// The token `gh` keeps for `host`, for the account `user` where one is
    /// named: remembered five minutes once given, ten seconds where `gh` is
    /// missing or logged out, and not at all where it failed otherwise.
    pub(crate) async fn token(&self, host: &ForgeHost, user: Option<&str>) -> TokenAnswer {
        let key = (host.clone(), user.map(str::to_owned));
        let now = self.clock.now();
        if let Some(remembered) = lock(&self.tokens).get(&key, now) {
            return remembered;
        }
        let mut args = vec!["auth", "token", "--hostname", host.as_str()];
        if let Some(user) = user {
            args.extend(["--user", user]);
        }
        let answer = match self.run(&args).await {
            Ok(ran) if ran.success => {
                let token = String::from_utf8_lossy(&ran.stdout).trim().to_owned();
                if token.is_empty() {
                    Err(GhFailure::NotSignedIn)
                } else {
                    Ok(Secret::new(token))
                }
            }
            Ok(_) => Err(GhFailure::NotSignedIn),
            Err(failure) => Err(failure),
        };
        let ttl = match &answer {
            Ok(_) => self.token_ttl,
            Err(failure) => failure.remembered_for(self.missing_ttl),
        };
        // Remembered from when `gh` answered, or was given up on: never from
        // when it was asked, which a slow `gh` may leave behind already.
        let answered = self.clock.now();
        lock(&self.tokens).insert(key, answer.clone(), after(answered, ttl), answered);
        answer
    }

    /// Forgets every token `gh` gave for `host`: the host refused one.
    pub(crate) fn forget(&self, host: &ForgeHost) {
        lock(&self.tokens).retain(|(held, _)| held != host);
    }

    /// Forgets everything `gh` said, so the next lookup asks it again.
    pub(crate) fn forget_all(&self) {
        lock(&self.tokens).clear();
        lock(&self.accounts).clear();
    }

    /// The hosts and accounts `gh` is logged in to, as `gh auth status
    /// --json hosts` lists them; none where `gh` is too old to list them so,
    /// which is remembered for Settings to suggest updating it. Remembered
    /// five minutes once listed, and ten seconds however the listing failed.
    pub(crate) async fn accounts(&self) -> Result<GhAccounts, GhFailure> {
        let now = self.clock.now();
        if let Some(remembered) = lock(&self.accounts).get(&(), now) {
            return remembered;
        }
        let answer = match self.run(&["auth", "status", "--json", "hosts"]).await {
            Ok(ran) if ran.success => Ok(parse_accounts(&ran.stdout)),
            Ok(ran) if ran.stderr.contains("unknown flag: --json") => {
                lock(&self.standing).lacks_json = true;
                if lock(&self.standing).version.is_none() {
                    self.ask_version().await;
                }
                Ok(GhAccounts::default())
            }
            Ok(_) => Err(GhFailure::NotSignedIn),
            Err(failure) => Err(failure),
        };
        // Unlike a token, which is asked again at once after a failure that
        // may pass, a failed listing of hosts is believed as long as `gh`
        // missing or logged out is: every resolve of a host nothing else
        // recognises asks for it, so a `gh` that hangs or fails is not run
        // again for each.
        let ttl = match &answer {
            Ok(_) => self.token_ttl,
            Err(_) => self.missing_ttl,
        };
        if let Ok(accounts) = &answer {
            *lock(&self.listed) = accounts
                .hosts
                .iter()
                .map(|(host, _)| host.clone())
                .collect();
        }
        let answered = self.clock.now();
        lock(&self.accounts).insert((), answer.clone(), after(answered, ttl), answered);
        answer
    }

    /// The hosts `gh` listed whenever it last did: what is known of it
    /// without running it.
    pub(crate) fn hosts_last_listed(&self) -> Vec<ForgeHost> {
        lock(&self.listed).clone()
    }

    /// Runs `gh` with `args` in its sandbox, once fewer than
    /// [`GH_PROCESS_CONCURRENCY`] others run, killing it once it takes
    /// longer than it may.
    async fn run(&self, args: &[&str]) -> Result<Ran, GhFailure> {
        let _running = self
            .running
            .acquire()
            .await
            .map_err(|_| GhFailure::Failed("closed".to_owned()))?;
        let mut command = tokio::process::Command::new(&self.program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        self.sandbox(&mut command);
        #[cfg(windows)]
        {
            // Keeps a console program from opening a console of its own.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let child = command.spawn().map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                lock(&self.standing).installed = Some(false);
                GhFailure::Missing
            }
            _ => GhFailure::Failed(error.to_string()),
        })?;
        lock(&self.standing).installed = Some(true);
        match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Err(_) => Err(GhFailure::TimedOut),
            Ok(Err(error)) => Err(GhFailure::Failed(error.to_string())),
            Ok(Ok(output)) => Ok(Ran {
                success: output.status.success(),
                stdout: Zeroizing::new(output.stdout),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            }),
        }
    }

    /// The environment `gh` runs in: prompts off, its debug output and the
    /// enterprise tokens cleared, and on Linux the session bus disabled where
    /// the session has none of its own.
    fn sandbox(&self, command: &mut tokio::process::Command) {
        if let ForgeEnvironment::Fixed(fixed) = &self.environment {
            for name in PASSED.iter().chain(["DBUS_SESSION_BUS_ADDRESS"].iter()) {
                match fixed.get(*name) {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                };
            }
        }
        command.env("GH_PROMPT_DISABLED", "1");
        for name in CLEARED {
            command.env_remove(name);
        }
        #[cfg(target_os = "linux")]
        if self.session_bus_missing() {
            command.env("DBUS_SESSION_BUS_ADDRESS", "disabled:");
        }
    }

    /// Whether the session has no D-Bus of its own for `gh` to reach: no
    /// address is set, or only `autolaunch:`, and the user's runtime
    /// directory holds no bus, nor names one.
    #[cfg(target_os = "linux")]
    fn session_bus_missing(&self) -> bool {
        let set = self
            .environment
            .var("DBUS_SESSION_BUS_ADDRESS")
            .map(|address| address.trim().to_owned())
            .filter(|address| !address.is_empty() && address != "autolaunch:");
        if set.is_some() {
            return false;
        }
        let directory = self.user_runtime_dir.clone().or_else(|| {
            use std::os::unix::fs::MetadataExt;
            let uid = std::fs::metadata("/proc/self").ok()?.uid();
            Some(PathBuf::from(format!("/run/user/{uid}")))
        });
        let Some(directory) = directory else {
            return true;
        };
        if directory.join("bus").exists() {
            return false;
        }
        let named = std::fs::read_to_string(directory.join("dbus-session"))
            .ok()
            .is_some_and(|text| {
                text.lines().any(|line| {
                    line.trim()
                        .strip_prefix("DBUS_SESSION_BUS_ADDRESS=")
                        .is_some_and(|address| !address.trim().is_empty())
                })
            });
        !named
    }
}

/// `major.minor.patch` of a version `gh` says it is.
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text
        .trim()
        .trim_start_matches('v')
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u32>().ok());
    Some((
        parts.next()??,
        parts.next()??,
        parts.next().flatten().unwrap_or(0),
    ))
}

/// The hosts and logins of what `gh auth status --json hosts` printed.
fn parse_accounts(printed: &[u8]) -> GhAccounts {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(printed) else {
        return GhAccounts::default();
    };
    let Some(hosts) = value.get("hosts").and_then(|hosts| hosts.as_object()) else {
        return GhAccounts::default();
    };
    let mut accounts = GhAccounts::default();
    for (name, entries) in hosts {
        let Some(host) = ForgeHost::parse(name) else {
            continue;
        };
        let logins = entries
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| {
                entry
                    .get("state")
                    .and_then(|state| state.as_str())
                    .is_none_or(|state| state == "success")
            })
            .filter_map(|entry| entry.get("login").and_then(|login| login.as_str()))
            .map(str::to_owned)
            .collect();
        accounts.hosts.push((host, logins));
    }
    accounts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_older_than_2_81_suggests_an_upgrade() {
        assert_eq!(parse_version("2.81.0"), Some((2, 81, 0)));
        assert_eq!(parse_version("2.80.1"), Some((2, 80, 1)));
        assert_eq!(parse_version("v2.9"), Some((2, 9, 0)));
        let standing = |version: &str| GhStanding {
            installed: Some(true),
            version: Some(version.to_owned()),
            lacks_json: false,
        };
        assert!(standing("2.80.9").upgrade_suggested());
        assert!(!standing("2.81.0").upgrade_suggested());
        assert!(!standing("3.0.0").upgrade_suggested());
    }

    #[test]
    fn accounts_are_read_from_what_gh_lists() {
        let printed = br#"{"hosts":{"github.com":[{"state":"success","active":true,"host":"github.com","login":"octocat"},{"state":"error","login":"gone"}],"GHE.corp":[{"state":"success","login":"me"}],"bad host":[]}}"#;
        let accounts = parse_accounts(printed);
        assert_eq!(
            accounts.hosts,
            vec![
                (ForgeHost::github(), vec!["octocat".to_owned()]),
                (ForgeHost::parse("ghe.corp").unwrap(), vec!["me".to_owned()]),
            ]
        );
    }
}
