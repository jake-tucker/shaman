//! Fixtures over `shaman-test-stub` (`tests/stub/main.rs`): a fake `gh` a
//! test can name or put on a `PATH`, and Git hooks a test installs through a
//! `core.hooksPath` trampoline, each answering from a scenario directory the
//! test writes and reads back — alike on Windows, macOS and Linux.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub use shared::{GH_SCENARIO, HOOK_SCENARIO};
use shared::{count_running, from_one_line};

// What the stub and these fixtures agree on.
#[allow(dead_code)]
#[path = "../stub/shared.rs"]
mod shared;

/// The stub, as Cargo built it for this test binary.
pub const TEST_STUB: &str = env!("CARGO_BIN_EXE_shaman-test-stub");

/// The variables a `gh` subprocess must not carry: one would print its
/// traffic, and the others would answer for a host they were never meant
/// for.
pub const GH_CLEARED_ENV: &[&str] = &["GH_DEBUG", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"];

/// A fake `gh`: a copy of the stub named `gh` in a directory of its own,
/// which is also its scenario.
pub struct FakeGh {
    directory: tempfile::TempDir,
    program: PathBuf,
}

impl Default for FakeGh {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeGh {
    /// A `gh` logged in to nothing, of the version the stub defaults to.
    pub fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let program = directory
            .path()
            .join(format!("gh{}", std::env::consts::EXE_SUFFIX));
        if fs::hard_link(TEST_STUB, &program).is_err() {
            fs::copy(TEST_STUB, &program).unwrap();
        }
        Self { directory, program }
    }

    /// The program, to run as `gh`.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The directory the program is in, to put on a `PATH`.
    pub fn directory(&self) -> &Path {
        self.directory.path()
    }

    /// Says it is `gh` of `version`: below 2.81.0, it refuses `--json`.
    pub fn with_version(self, version: &str) -> Self {
        fs::write(self.directory().join("version"), version).unwrap();
        self
    }

    /// Logs it in to `host` as `login`, answering `token` for it.
    pub fn with_account(self, host: &str, login: &str, token: &str) -> Self {
        let accounts = self.directory().join("accounts").join(host);
        fs::create_dir_all(&accounts).unwrap();
        fs::write(accounts.join(login), token).unwrap();
        self
    }

    /// Makes `login` the active account on `host`.
    pub fn with_active(self, host: &str, login: &str) -> Self {
        let accounts = self.directory().join("accounts").join(host);
        fs::create_dir_all(&accounts).unwrap();
        fs::write(accounts.join(".active"), login).unwrap();
        self
    }

    /// Answers `gh auth status --json hosts` with `status`.
    pub fn with_status_json(self, status: &str) -> Self {
        fs::write(self.directory().join("status.json"), status).unwrap();
        self
    }

    /// Waits `delay` before answering anything.
    pub fn with_delay(self, delay: Duration) -> Self {
        fs::write(
            self.directory().join("delay-ms"),
            delay.as_millis().to_string(),
        )
        .unwrap();
        self
    }

    /// Answers nothing until what this answers is dropped, as a `gh`
    /// waiting on a keyring does.
    pub fn hold(&self) -> GhHold {
        let gate = self.directory().join("hold");
        fs::write(&gate, "").unwrap();
        GhHold(gate)
    }

    /// How many calls are under way now: none a call killed left behind.
    pub fn running(&self) -> usize {
        count_running(&self.directory().join("running"))
    }

    /// Every call it has recorded, in the order they started.
    pub fn calls(&self) -> Vec<GhCall> {
        let Ok(entries) = fs::read_dir(self.directory().join("calls")) else {
            return Vec::new();
        };
        let mut records = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "call")
            })
            .collect::<Vec<_>>();
        records.sort();
        records
            .iter()
            .map(|record| GhCall::parse(&fs::read_to_string(record).unwrap()))
            .collect()
    }

    /// The most calls that were ever under way at once.
    pub fn peak_concurrency(&self) -> usize {
        self.calls()
            .iter()
            .map(|call| call.concurrent)
            .max()
            .unwrap_or(0)
    }
}

/// A [`FakeGh`] answering nothing, until this is dropped.
pub struct GhHold(PathBuf);

impl Drop for GhHold {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// A call a [`FakeGh`] recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhCall {
    pub args: Vec<String>,
    /// Each variable a `gh` subprocess's environment is checked for, and its
    /// value, where it was set.
    pub env: BTreeMap<String, Option<String>>,
    /// How many calls were under way as it started, itself included.
    pub concurrent: usize,
}

impl GhCall {
    fn parse(record: &str) -> Self {
        let mut call = Self {
            args: Vec::new(),
            env: BTreeMap::new(),
            concurrent: 0,
        };
        for line in record.lines() {
            if let Some(arg) = line.strip_prefix("arg ") {
                call.args.push(from_one_line(arg));
            } else if let Some(variable) = line.strip_prefix("env ") {
                match variable.split_once('=') {
                    Some((name, value)) => {
                        call.env.insert(name.to_owned(), Some(from_one_line(value)))
                    }
                    None => call.env.insert(variable.to_owned(), None),
                };
            } else if let Some(concurrent) = line.strip_prefix("concurrent ") {
                call.concurrent = concurrent.parse().unwrap();
            }
        }
        call
    }

    /// The value of `name` in the call's environment, where it was set.
    pub fn env(&self, name: &str) -> Option<&str> {
        self.env.get(name).and_then(Option::as_deref)
    }

    /// How the call's environment differs from the one Shaman runs `gh` in
    /// (ADR-0109): prompts disabled, the variables of [`GH_CLEARED_ENV`]
    /// unset, and on Linux, where `bus` says the session has no bus of its
    /// own, the D-Bus session bus disabled so `gh` cannot reach a keyring
    /// through a leaked address.
    pub fn sandbox_violations(&self, bus: SessionBus) -> Vec<String> {
        let mut violations = Vec::new();
        if self.env("GH_PROMPT_DISABLED") != Some("1") {
            violations.push(format!(
                "GH_PROMPT_DISABLED is {:?}, not \"1\"",
                self.env("GH_PROMPT_DISABLED")
            ));
        }
        for name in GH_CLEARED_ENV {
            if let Some(value) = self.env(name) {
                violations.push(format!("{name} is set, to {value:?}"));
            }
        }
        if cfg!(target_os = "linux")
            && bus == SessionBus::Guarded
            && self.env("DBUS_SESSION_BUS_ADDRESS") != Some("disabled:")
        {
            violations.push(format!(
                "DBUS_SESSION_BUS_ADDRESS is {:?}, not \"disabled:\"",
                self.env("DBUS_SESSION_BUS_ADDRESS")
            ));
        }
        violations
    }
}

/// Whether Shaman's `gh` subprocess is to have the D-Bus session bus
/// guarded, as [`GhCall::sandbox_violations`] checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionBus {
    /// The session has no valid bus of its own, so `gh` must be given
    /// `DBUS_SESSION_BUS_ADDRESS=disabled:`.
    Guarded,
    /// The session has a bus of its own, which `gh` may reach.
    Own,
}

/// `command`, with the environment Shaman runs `gh` in (ADR-0109): prompts
/// disabled, the variables of [`GH_CLEARED_ENV`] unset, and the D-Bus
/// session bus disabled.
pub fn sandboxed(command: &mut Command) -> &mut Command {
    command
        .env("GH_PROMPT_DISABLED", "1")
        .env("DBUS_SESSION_BUS_ADDRESS", "disabled:");
    for name in GH_CLEARED_ENV {
        command.env_remove(name);
    }
    command
}

/// Git hooks run by the stub: a `core.hooksPath` directory of two-line
/// trampolines into it, and the scenario their steps are read from.
pub struct HookScenario {
    directory: tempfile::TempDir,
}

/// The hooks a [`HookScenario`] installs.
pub const HOOKS: &[&str] = &["pre-commit", "pre-push"];

impl Default for HookScenario {
    fn default() -> Self {
        Self::new()
    }
}

impl HookScenario {
    /// Hooks that run no steps, and so pass, until given some.
    pub fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let hooks = directory.path().join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        let scenario = directory.path().join("scenario");
        fs::create_dir_all(&scenario).unwrap();
        for hook in HOOKS {
            let trampoline = hooks.join(hook);
            fs::write(&trampoline, trampoline_for(hook, &scenario)).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;

                fs::set_permissions(&trampoline, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        Self { directory }
    }

    /// The directory to name as `core.hooksPath`.
    pub fn hooks_path(&self) -> PathBuf {
        self.directory.path().join("hooks")
    }

    /// The directory the hooks' steps are read from and their files made in.
    pub fn scenario(&self) -> PathBuf {
        self.directory.path().join("scenario")
    }

    /// Has `hook` run `steps`, one a line, as `tests/stub/main.rs` lists them.
    pub fn steps(&self, hook: &str, steps: &[&str]) -> &Self {
        let mut written = steps.join("\n");
        written.push('\n');
        fs::write(self.scenario().join(format!("{hook}.steps")), written).unwrap();
        self
    }

    /// Makes `file` in the scenario, which a step may wait on.
    pub fn touch(&self, file: &str) {
        fs::write(self.scenario().join(file), "").unwrap();
    }

    /// Whether the scenario holds `file`.
    pub fn holds(&self, file: &str) -> bool {
        self.scenario().join(file).exists()
    }

    /// What the scenario's `file` holds.
    pub fn read(&self, file: &str) -> String {
        fs::read_to_string(self.scenario().join(file)).unwrap()
    }

    /// The arguments of each run of `hook`, in order.
    pub fn runs(&self, hook: &str) -> Vec<String> {
        fs::read_to_string(self.scenario().join(format!("{hook}.ran")))
            .map(|ran| ran.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// Ends every hook still waiting, as its test ending does: each exits
    /// with status 1 within a poll.
    pub fn abandon(&self) {
        fs::remove_dir_all(self.scenario()).unwrap();
    }
}

/// The two-line `#!/bin/sh` trampoline that runs `hook` in the stub, reading
/// its steps from `scenario`: what Git runs, with its own `sh` on Windows.
pub fn trampoline_for(hook: &str, scenario: &Path) -> String {
    format!(
        "#!/bin/sh\n{HOOK_SCENARIO}={} exec {} hook {hook} \"$@\"\n",
        sh_quoted(scenario),
        sh_quoted(Path::new(TEST_STUB)),
    )
}

/// `path` quoted for `sh`, with forward slashes, which the `sh` Git for
/// Windows runs hooks with takes, as Windows does.
fn sh_quoted(path: &Path) -> String {
    let path = path.to_string_lossy();
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into_owned()
    };
    format!("'{}'", path.replace('\'', "'\\''"))
}
